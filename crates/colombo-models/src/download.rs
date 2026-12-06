//! Resumable, segmented downloads for networks with heavy packet loss.
//!
//! How a file is fetched:
//! 1. The file is split into chunks (`chunk_mib`, default 16 MiB). Several connections
//!    (`connections`, default 4) each take a chunk and ask for exactly the bytes still
//!    missing with an HTTP `Range` request.
//! 2. Received bytes are written at their offset, flushed to disk (`fsync`) every
//!    `checkpoint_mib`, and only then recorded as done in `<file>.part.json`. So the
//!    state file never claims bytes that aren't safely on disk, even after a power cut.
//! 3. A connection that delivers nothing for `stall_timeout_secs` is dropped and retried.
//!    Failures back off exponentially with jitter (capped at `max_backoff_secs`, honouring
//!    `Retry-After`); any progress resets the backoff. By default it never gives up: it
//!    waits out outages until cancelled. Mirrors are rotated after repeated failures.
//! 4. Cancelling (or closing the app, or a crash) keeps everything received so far.
//!    Running the download again continues from the recorded offsets.
//! 5. When all chunks are in, the whole file is checked against the catalog SHA-256.
//!    On mismatch it starts over once; a second mismatch is an error.
//! 6. When every file of a model is verified, files are moved into `<model-id>/` and the
//!    model is registered as installed.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use rand::Rng;
use reqwest::{StatusCode, header};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::catalog::{FileSpec, ModelSpec};
use crate::config::DownloadSettings;
use crate::store::{InstalledFile, InstalledModel, Store, now_rfc3339};
use crate::{Error, fsutil, io_err};

const WRITE_BUF: usize = 1 << 20;
const STATE_VERSION: u32 = 1;

/// Progress reports for a UI or CLI.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    FileStarted { model: String, file: String, total: u64, resumed_from: u64 },
    Progress { model: String, file: String, done: u64, total: u64, bytes_per_sec: u64 },
    /// The network failed; waiting `wait` before trying again.
    Retrying { model: String, file: String, failures_in_row: u32, wait: Duration, reason: String },
    Verifying { model: String, file: String, done: u64, total: u64 },
    Restarting { model: String, file: String, reason: String },
    FileDone { model: String, file: String },
    ModelDone { model: String },
}

/// Persisted resume state, `<file>.part.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
struct PartState {
    version: u32,
    size: u64,
    sha256: String,
    chunk_size: u64,
    /// Bytes safely on disk for each chunk, from the chunk start.
    chunks: Vec<u64>,
    verified: bool,
    #[serde(default)]
    restarts: u32,
}

impl PartState {
    fn new(size: u64, sha256: &str, chunk_size: u64) -> Self {
        Self {
            version: STATE_VERSION,
            size,
            sha256: sha256.to_owned(),
            chunk_size,
            chunks: vec![0; size.div_ceil(chunk_size) as usize],
            verified: false,
            restarts: 0,
        }
    }

    fn reset(&mut self) {
        self.chunks.iter_mut().for_each(|c| *c = 0);
        self.verified = false;
    }

    fn bounds(&self, i: usize) -> (u64, u64) {
        let start = i as u64 * self.chunk_size;
        (start, (start + self.chunk_size).min(self.size))
    }

    fn done(&self) -> u64 {
        self.chunks.iter().sum()
    }

    fn incomplete(&self) -> VecDeque<usize> {
        (0..self.chunks.len())
            .filter(|&i| {
                let (s, e) = self.bounds(i);
                self.chunks[i] < e - s
            })
            .collect()
    }

    fn load(path: &Path) -> Option<Self> {
        let s: Self = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
        let valid = s.version == STATE_VERSION
            && s.chunk_size > 0
            && s.chunks.len() == s.size.div_ceil(s.chunk_size) as usize
            && (0..s.chunks.len()).all(|i| {
                let (a, b) = s.bounds(i);
                s.chunks[i] <= b - a
            });
        valid.then_some(s)
    }

    fn save(&self, path: &Path) -> Result<(), Error> {
        let bytes = serde_json::to_vec(self).map_err(|e| Error::Invalid(e.to_string()))?;
        fsutil::atomic_write(path, &bytes).map_err(io_err(format!("saving {}", path.display())))
    }
}

/// How far along a model's download is, from the state files alone (no network).
pub fn partial_progress(store: &Store, spec: &ModelSpec) -> (u64, u64) {
    let total = spec.files.iter().map(|f| f.size).sum();
    let done = spec
        .files
        .iter()
        .map(|f| match PartState::load(&store.state_path(&spec.id, &f.name)) {
            Some(s) if s.size == f.size && s.sha256 == f.sha256 => s.done(),
            _ => 0,
        })
        .sum();
    (done, total)
}

pub struct Downloader {
    store: Store,
    settings: DownloadSettings,
    client: reqwest::Client,
    events: Option<UnboundedSender<Event>>,
    cancel: CancellationToken,
}

impl Downloader {
    pub fn new(store: Store, settings: DownloadSettings) -> Result<Self, Error> {
        let client = reqwest::Client::builder()
            .connect_timeout(settings.connect_timeout())
            .tcp_keepalive(Duration::from_secs(15))
            .pool_idle_timeout(Duration::from_secs(20))
            .user_agent(concat!("colomboracle/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| Error::Invalid(format!("http client: {e}")))?;
        Ok(Self { store, settings, client, events: None, cancel: CancellationToken::new() })
    }

    pub fn with_events(mut self, tx: UnboundedSender<Event>) -> Self {
        self.events = Some(tx);
        self
    }

    /// Cancel this token to pause: progress is kept and the next run resumes.
    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    fn emit(&self, e: Event) {
        if let Some(tx) = &self.events {
            let _ = tx.send(e);
        }
    }

    /// Download (or resume) every file of `spec`, verify, and install it.
    pub async fn download_model(&self, spec: &ModelSpec) -> Result<(), Error> {
        let _guard = self.store.lock_model(&spec.id)?;
        if let Some(inst) = self.store.get_installed(&spec.id)? {
            let same = inst.files.len() == spec.files.len()
                && spec.files.iter().all(|f| inst.files.iter().any(|i| i.name == f.name && i.sha256 == f.sha256));
            if same && spec.files.iter().all(|f| self.store.final_path(&spec.id, &f.name).is_file()) {
                self.emit(Event::ModelDone { model: spec.id.clone() });
                return Ok(());
            }
        }
        for f in &spec.files {
            self.download_file(&spec.id, f).await?;
        }
        // Everything verified: move into place and register.
        let dir = self.store.model_dir(&spec.id);
        std::fs::create_dir_all(&dir).map_err(io_err(format!("creating {}", dir.display())))?;
        for f in &spec.files {
            let dst = self.store.final_path(&spec.id, &f.name);
            if dst.exists() {
                std::fs::remove_file(&dst).map_err(io_err(format!("replacing {}", dst.display())))?;
            }
            let part = self.store.part_path(&spec.id, &f.name);
            std::fs::rename(&part, &dst).map_err(io_err(format!("installing {}", dst.display())))?;
            let _ = std::fs::remove_file(self.store.state_path(&spec.id, &f.name));
        }
        self.store.register(InstalledModel {
            id: spec.id.clone(),
            name: spec.name.clone(),
            role: spec.role.clone(),
            license: spec.license.clone(),
            files: spec
                .files
                .iter()
                .map(|f| InstalledFile { name: f.name.clone(), size: f.size, sha256: f.sha256.clone() })
                .collect(),
            source: "download".into(),
            installed_at: now_rfc3339(),
        })?;
        let _ = std::fs::remove_dir(self.store.partial_dir(&spec.id));
        self.emit(Event::ModelDone { model: spec.id.clone() });
        Ok(())
    }

    async fn download_file(&self, model: &str, f: &FileSpec) -> Result<(), Error> {
        let pdir = self.store.partial_dir(model);
        std::fs::create_dir_all(&pdir).map_err(io_err(format!("creating {}", pdir.display())))?;
        let part = self.store.part_path(model, &f.name);
        let state_path = self.store.state_path(model, &f.name);

        let part_len = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        let mut state = PartState::load(&state_path)
            .filter(|s| s.size == f.size && s.sha256 == f.sha256)
            .unwrap_or_else(|| PartState::new(f.size, &f.sha256, self.settings.chunk_size()));
        if state.done() > 0 && part_len != f.size {
            // The data file is gone or truncated: the state can't be trusted.
            state = PartState::new(f.size, &f.sha256, self.settings.chunk_size());
        }
        if state.verified && part_len == f.size {
            self.emit(Event::FileDone { model: model.into(), file: f.name.clone() });
            return Ok(());
        }

        loop {
            let need = f.size.saturating_sub(std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0));
            let free = fsutil::free_space(&pdir).map_err(io_err("checking free space"))?;
            if need > 0 && free < need + 64 * 1024 * 1024 {
                return Err(Error::NoSpace { dir: pdir.display().to_string(), need, free });
            }
            {
                let file = OpenOptions::new()
                    .create(true)
                    .truncate(false)
                    .write(true)
                    .open(&part)
                    .map_err(io_err(format!("opening {}", part.display())))?;
                file.set_len(f.size).map_err(io_err(format!("allocating {}", part.display())))?;
            }
            state.save(&state_path)?;
            self.emit(Event::FileStarted {
                model: model.into(),
                file: f.name.clone(),
                total: f.size,
                resumed_from: state.done(),
            });

            state = self.fetch_all(model, f, &part, &state_path, state).await?;

            let sha = self.verify(model, f, &part).await?;
            if sha == f.sha256 {
                state.verified = true;
                state.save(&state_path)?;
                self.emit(Event::FileDone { model: model.into(), file: f.name.clone() });
                return Ok(());
            }
            state.restarts += 1;
            if state.restarts >= 2 {
                state.reset();
                state.save(&state_path)?;
                return Err(Error::Checksum { file: f.name.clone(), expected: f.sha256.clone(), actual: sha });
            }
            self.emit(Event::Restarting {
                model: model.into(),
                file: f.name.clone(),
                reason: format!("checksum mismatch (got {sha}); downloading again"),
            });
            state.reset();
            state.save(&state_path)?;
        }
    }

    async fn verify(&self, model: &str, f: &FileSpec, part: &Path) -> Result<String, Error> {
        let (part, tx, total) = (part.to_path_buf(), self.events.clone(), f.size);
        let (model, file) = (model.to_owned(), f.name.clone());
        tokio::task::spawn_blocking(move || {
            let mut next = 0u64;
            fsutil::sha256_file(&part, |done| {
                if done >= next || done == total {
                    next = done + 64 * 1024 * 1024;
                    if let Some(tx) = &tx {
                        let _ = tx.send(Event::Verifying { model: model.clone(), file: file.clone(), done, total });
                    }
                }
            })
            .map_err(io_err(format!("verifying {}", part.display())))
        })
        .await
        .map_err(|e| Error::Fatal { file: f.name.clone(), reason: format!("verify task: {e}") })?
    }

    async fn fetch_all(
        &self,
        model: &str,
        f: &FileSpec,
        part: &Path,
        state_path: &Path,
        state: PartState,
    ) -> Result<PartState, Error> {
        let queue = state.incomplete();
        if queue.is_empty() {
            return Ok(state);
        }
        let workers = self.settings.connections.clamp(1, 16).min(queue.len());
        let stop = self.cancel.child_token();
        let ctx = Arc::new(Ctx {
            client: self.client.clone(),
            settings: self.settings.clone(),
            urls: f.urls(),
            part: part.to_path_buf(),
            model: model.to_owned(),
            file: f.name.clone(),
            size: f.size,
            events: self.events.clone(),
            cancel: stop.clone(),
            state: Mutex::new(state),
            queue: Mutex::new(queue),
            dirty: AtomicBool::new(false),
            session_bytes: AtomicU64::new(0),
            fail_streak: AtomicU32::new(0),
            hard_streak: AtomicU32::new(0),
            url_idx: AtomicUsize::new(0),
        });

        let ticker_stop = CancellationToken::new();
        let ticker = tokio::spawn(ticker(ctx.clone(), state_path.to_path_buf(), ticker_stop.clone()));

        let mut set = JoinSet::new();
        for _ in 0..workers {
            let ctx = ctx.clone();
            set.spawn(async move { ctx.worker().await });
        }
        let mut first_err: Option<Error> = None;
        while let Some(res) = set.join_next().await {
            let err = match res {
                Ok(Ok(())) => continue,
                Ok(Err(e)) => e,
                Err(e) => Error::Fatal { file: f.name.clone(), reason: format!("worker crashed: {e}") },
            };
            // Keep the most meaningful error: a real failure beats the Cancelled it causes in siblings.
            if first_err.is_none() || matches!(first_err, Some(Error::Cancelled)) {
                first_err = Some(err);
            }
            stop.cancel();
        }
        ticker_stop.cancel();
        let _ = ticker.await;

        let st = ctx.state.lock().unwrap().clone();
        st.save(state_path)?;
        if let Some(e) = first_err {
            return Err(e);
        }
        if !st.incomplete().is_empty() {
            return Err(Error::Fatal { file: f.name.clone(), reason: "workers stopped with chunks missing".into() });
        }
        Ok(st)
    }
}

/// Shared by the connections downloading one file.
struct Ctx {
    client: reqwest::Client,
    settings: DownloadSettings,
    urls: Vec<String>,
    part: PathBuf,
    model: String,
    file: String,
    size: u64,
    events: Option<UnboundedSender<Event>>,
    cancel: CancellationToken,
    state: Mutex<PartState>,
    queue: Mutex<VecDeque<usize>>,
    dirty: AtomicBool,
    session_bytes: AtomicU64,
    /// Failed attempts in a row across all connections (reset by any progress).
    fail_streak: AtomicU32,
    /// Failures in a row that look permanent (404, wrong size...).
    hard_streak: AtomicU32,
    url_idx: AtomicUsize,
}

enum Fail {
    /// Network trouble: retry.
    Soft { reason: String, retry_after: Option<Duration>, progressed: bool },
    /// Looks permanent for this URL (404, size mismatch): retry a few times / other mirror.
    Hard { reason: String, progressed: bool },
    Cancelled,
    Disk(Error),
}

fn backoff(attempt: u32, max: Duration) -> Duration {
    let base = Duration::from_millis(500).saturating_mul(1u32 << attempt.saturating_sub(1).min(16));
    let cap = base.min(max);
    let ms = cap.as_millis() as u64;
    Duration::from_millis(rand::rng().random_range(ms / 2..=ms.max(1)))
}

fn retry_after(resp: &reqwest::Response) -> Option<Duration> {
    let v = resp.headers().get(header::RETRY_AFTER)?.to_str().ok()?;
    v.trim().parse::<u64>().ok().map(Duration::from_secs)
}

/// `bytes a-b/total` → (a, total)
fn parse_content_range(v: &str) -> Option<(u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes ")?;
    let (range, total) = rest.split_once('/')?;
    let (a, _) = range.split_once('-')?;
    Some((a.trim().parse().ok()?, total.trim().parse().ok()))
}

impl Ctx {
    fn emit(&self, e: Event) {
        if let Some(tx) = &self.events {
            let _ = tx.send(e);
        }
    }

    async fn worker(&self) -> Result<(), Error> {
        let file = Arc::new(
            OpenOptions::new()
                .write(true)
                .open(&self.part)
                .map_err(io_err(format!("opening {}", self.part.display())))?,
        );
        loop {
            let next = self.queue.lock().unwrap().pop_front();
            let Some(i) = next else { return Ok(()) };
            self.chunk(i, &file).await?;
        }
    }

    async fn chunk(&self, i: usize, file: &Arc<File>) -> Result<(), Error> {
        let (cstart, cend) = self.state.lock().unwrap().bounds(i);
        let mut attempt = 0u32;
        loop {
            if self.cancel.is_cancelled() {
                return Err(Error::Cancelled);
            }
            let done = self.state.lock().unwrap().chunks[i];
            if cstart + done >= cend {
                return Ok(());
            }
            let url = &self.urls[self.url_idx.load(Ordering::Relaxed) % self.urls.len()];
            let (reason, wait_hint, progressed, hard) = match self.fetch(i, cstart, cstart + done, cend, url, file).await {
                Ok(()) => continue,
                Err(Fail::Cancelled) => return Err(Error::Cancelled),
                Err(Fail::Disk(e)) => return Err(e),
                Err(Fail::Soft { reason, retry_after, progressed }) => (reason, retry_after, progressed, false),
                Err(Fail::Hard { reason, progressed }) => (reason, None, progressed, true),
            };
            if progressed {
                attempt = 0;
                self.fail_streak.store(0, Ordering::Relaxed);
                self.hard_streak.store(0, Ordering::Relaxed);
            }
            attempt += 1;
            let streak = self.fail_streak.fetch_add(1, Ordering::Relaxed) + 1;
            if hard {
                let h = self.hard_streak.fetch_add(1, Ordering::Relaxed) + 1;
                if h >= 3 * self.urls.len() as u32 {
                    return Err(Error::Fatal { file: self.file.clone(), reason });
                }
            }
            if self.urls.len() > 1 && streak % 3 == 0 {
                self.url_idx.fetch_add(1, Ordering::Relaxed);
            }
            if let Some(limit) = self.settings.give_up_after {
                if streak >= limit {
                    return Err(Error::GaveUp { file: self.file.clone(), attempts: streak, last: reason });
                }
            }
            let wait = wait_hint
                .map(|w| w.min(self.settings.max_backoff() * 5))
                .unwrap_or_else(|| backoff(attempt, self.settings.max_backoff()));
            self.emit(Event::Retrying {
                model: self.model.clone(),
                file: self.file.clone(),
                failures_in_row: streak,
                wait,
                reason,
            });
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.cancel.cancelled() => return Err(Error::Cancelled),
            }
        }
    }

    /// One HTTP attempt for bytes `[start, end)` of chunk `i`. Whatever arrives is kept.
    async fn fetch(&self, i: usize, cstart: u64, start: u64, end: u64, url: &str, file: &Arc<File>) -> Result<(), Fail> {
        let soft = |reason: String| Fail::Soft { reason, retry_after: None, progressed: false };
        let req = self.client.get(url).header(header::RANGE, format!("bytes={}-{}", start, end - 1));
        let wait = self.settings.connect_timeout() + self.settings.stall_timeout();
        let resp = tokio::select! {
            r = tokio::time::timeout(wait, req.send()) => match r {
                Err(_) => return Err(soft(format!("no response within {}s", wait.as_secs()))),
                Ok(Err(e)) => return Err(soft(describe(&e))),
                Ok(Ok(r)) => r,
            },
            _ = self.cancel.cancelled() => return Err(Fail::Cancelled),
        };

        let status = resp.status();
        let mut skip = 0u64;
        match status {
            StatusCode::PARTIAL_CONTENT => {
                let cr = resp.headers().get(header::CONTENT_RANGE).and_then(|v| v.to_str().ok()).and_then(parse_content_range);
                match cr {
                    Some((a, total)) if a == start && total.is_none_or(|t| t == self.size) => {}
                    Some((_, Some(t))) if t != self.size => {
                        return Err(Fail::Hard {
                            reason: format!("server file is {t} bytes, expected {}", self.size),
                            progressed: false,
                        });
                    }
                    _ => return Err(Fail::Hard { reason: "server sent the wrong byte range".into(), progressed: false }),
                }
            }
            StatusCode::OK => {
                // Server ignored Range: read from the start and skip what we already have.
                if let Some(len) = resp.content_length() {
                    if len != self.size {
                        return Err(Fail::Hard {
                            reason: format!("server file is {len} bytes, expected {}", self.size),
                            progressed: false,
                        });
                    }
                }
                skip = start;
            }
            s if s == StatusCode::REQUEST_TIMEOUT || s == StatusCode::TOO_MANY_REQUESTS || s.is_server_error() => {
                return Err(Fail::Soft { reason: format!("HTTP {s}"), retry_after: retry_after(&resp), progressed: false });
            }
            s => return Err(Fail::Hard { reason: format!("HTTP {s} from {url}"), progressed: false }),
        }

        let mut stream = resp.bytes_stream();
        let mut pos = start; // next offset to write
        let mut buf: Vec<u8> = Vec::with_capacity(WRITE_BUF);
        let mut since_sync = 0u64;
        let mut received = 0u64;
        let stall = self.settings.stall_timeout();
        let result: Result<(), String> = loop {
            let next = tokio::select! {
                r = tokio::time::timeout(stall, stream.next()) => r,
                _ = self.cancel.cancelled() => break Err("cancelled".into()),
            };
            match next {
                Err(_) => break Err(format!("stalled: no data for {}s", stall.as_secs())),
                Ok(None) => {
                    break if pos + buf.len() as u64 >= end { Ok(()) } else { Err("connection closed early".into()) };
                }
                Ok(Some(Err(e))) => break Err(describe(&e)),
                Ok(Some(Ok(mut bytes))) => {
                    if skip > 0 {
                        let k = skip.min(bytes.len() as u64) as usize;
                        bytes = bytes.slice(k..);
                        skip -= k as u64;
                    }
                    let room = end - (pos + buf.len() as u64);
                    let take = (bytes.len() as u64).min(room) as usize;
                    buf.extend_from_slice(&bytes[..take]);
                    received += take as u64;
                    self.session_bytes.fetch_add(take as u64, Ordering::Relaxed);
                    if buf.len() >= WRITE_BUF {
                        let n = buf.len() as u64;
                        buf = write_at(file, buf, pos).await.map_err(Fail::Disk)?;
                        pos += n;
                        since_sync += n;
                        if since_sync >= self.settings.checkpoint_bytes() {
                            sync(file).await.map_err(Fail::Disk)?;
                            self.commit(i, cstart, pos);
                            since_sync = 0;
                        }
                    }
                    if pos + buf.len() as u64 >= end {
                        break Ok(());
                    }
                }
            }
        };
        // Keep everything that arrived, whatever happened.
        if !buf.is_empty() {
            let n = buf.len() as u64;
            write_at(file, buf, pos).await.map_err(Fail::Disk)?;
            pos += n;
        }
        if pos > start {
            sync(file).await.map_err(Fail::Disk)?;
            self.commit(i, cstart, pos);
        }
        match result {
            Ok(()) => Ok(()),
            Err(_) if self.cancel.is_cancelled() => Err(Fail::Cancelled),
            Err(reason) => Err(Fail::Soft { reason, retry_after: None, progressed: received > 0 }),
        }
    }

    /// Record bytes up to `pos` (already fsynced) as done.
    fn commit(&self, i: usize, cstart: u64, pos: u64) {
        let mut st = self.state.lock().unwrap();
        let done = pos - cstart;
        if done > st.chunks[i] {
            st.chunks[i] = done;
            self.dirty.store(true, Ordering::Relaxed);
        }
    }
}

fn describe(e: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(inner) = src {
        s.push_str(": ");
        s.push_str(&inner.to_string());
        src = inner.source();
    }
    s
}

async fn write_at(file: &Arc<File>, buf: Vec<u8>, pos: u64) -> Result<Vec<u8>, Error> {
    let f = file.clone();
    tokio::task::spawn_blocking(move || {
        fsutil::write_all_at(&f, &buf, pos).map(|()| {
            let mut buf = buf;
            buf.clear();
            buf
        })
    })
    .await
    .map_err(|e| Error::Invalid(format!("write task: {e}")))?
    .map_err(io_err("writing download data"))
}

async fn sync(file: &Arc<File>) -> Result<(), Error> {
    let f = file.clone();
    tokio::task::spawn_blocking(move || f.sync_data())
        .await
        .map_err(|e| Error::Invalid(format!("sync task: {e}")))?
        .map_err(io_err("flushing download data"))
}

/// Emits progress twice a second and saves the resume state every 2 s when it changed.
async fn ticker(ctx: Arc<Ctx>, state_path: PathBuf, stop: CancellationToken) {
    let mut last_bytes = 0u64;
    let mut last_t = Instant::now();
    let mut last_save = Instant::now();
    let mut speed = 0f64;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(500)) => {}
            _ = stop.cancelled() => break,
        }
        let bytes = ctx.session_bytes.load(Ordering::Relaxed);
        let dt = last_t.elapsed().as_secs_f64().max(1e-3);
        let inst = (bytes - last_bytes) as f64 / dt;
        speed = if speed == 0.0 { inst } else { 0.8 * speed + 0.2 * inst };
        last_bytes = bytes;
        last_t = Instant::now();
        let snapshot = ctx.state.lock().unwrap().clone();
        ctx.emit(Event::Progress {
            model: ctx.model.clone(),
            file: ctx.file.clone(),
            done: snapshot.done(),
            total: snapshot.size,
            bytes_per_sec: speed as u64,
        });
        if last_save.elapsed() >= Duration::from_secs(2) && ctx.dirty.swap(false, Ordering::Relaxed) {
            let path = state_path.clone();
            let ok = tokio::task::spawn_blocking(move || snapshot.save(&path)).await;
            if !matches!(ok, Ok(Ok(()))) {
                ctx.dirty.store(true, Ordering::Relaxed);
            }
            last_save = Instant::now();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_range() {
        assert_eq!(parse_content_range("bytes 10-19/100"), Some((10, Some(100))));
        assert_eq!(parse_content_range("bytes 0-0/*"), Some((0, None)));
        assert_eq!(parse_content_range("garbage"), None);
    }

    #[test]
    fn chunk_bounds_cover_file() {
        let s = PartState::new(10 * 1024 + 7, &"0".repeat(64), 1024);
        assert_eq!(s.chunks.len(), 11);
        assert_eq!(s.bounds(10), (10 * 1024, 10 * 1024 + 7));
        assert_eq!(s.incomplete().len(), 11);
    }

    #[test]
    fn backoff_is_capped() {
        for a in 1..40 {
            assert!(backoff(a, Duration::from_secs(60)) <= Duration::from_secs(60));
        }
    }
}
