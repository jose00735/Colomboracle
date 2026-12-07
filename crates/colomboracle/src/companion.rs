//! The local server the Chrome extension talks to (127.0.0.1 only), the dub jobs it
//! starts, and their step-by-step state for the Estado screen.
//!
//! Every request must carry `Authorization: Bearer <pairing code>`; requests from a
//! browser page (any `Origin` other than this extension) are refused.
//!
//! Pipeline:
//! 1. Spanish script straight from MyLearn's Spanish captions when they exist and the user
//!    prefers that (setting), otherwise:
//! 2. English transcript from MyLearn's English captions, or Whisper on the video's audio
//!    when there are none (`asr.rs`);
//! 3. translation with the local model in llama-server (`translate.rs`), in the queue;
//! 4. voice: not wired yet; the job stops (or waits, if prepared in advance) with the
//!    Spanish script saved.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use colombo_audio::{Library, VideoMeta};
use serde::{Deserialize, Serialize};

use crate::activity::{Activity, Source};
use crate::extension::EXTENSION_ID;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepState {
    Pending,
    Running,
    Done,
    /// The engine for this step isn't available yet.
    Unavailable,
    Failed,
}

pub const STEPS: [&str; 5] = ["Pedido recibido", "Transcripción", "Traducción", "Voz", "Sincronía"];

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: String,
    #[serde(rename = "mediaId")]
    pub media_id: String,
    pub title: String,
    /// queued | working | waiting | script | ready | error (what the extension expects).
    /// `script`: the Spanish script is ready (usable as subtitles) and the voice isn't.
    pub state: String,
    pub stage: String,
    pub progress: f32,
    pub error: Option<String>,
    pub track: Option<String>,
    /// Prepared in advance (look-ahead) rather than asked for while watching.
    pub prefetch: bool,
    #[serde(skip)]
    pub steps: [StepState; 5],
}

/// A job whose transcript is ready and that waits for the heavy steps (translation,
/// voice, MP3). One runs at a time (one GPU); what you're watching goes first.
/// Saved in `cache/queue.json` so the queue survives restarts.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Queued {
    pub id: String,
    pub media_id: String,
    pub title: String,
    pub prefetch: bool,
    /// Not saved: looked at already in this session and waiting for an engine.
    #[serde(skip)]
    pub parked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerStatus {
    Starting,
    Listening(u16),
    Failed(String),
}

#[derive(Debug, Default, Clone)]
pub struct ExtStatus {
    pub last_seen: Option<Instant>,
    pub version: Option<String>,
    pub rejected: u32,
}

pub struct Inner {
    pub log: Activity,
    pub token: Mutex<String>,
    pub jobs: Mutex<Vec<Job>>,
    pub ext: Mutex<ExtStatus>,
    pub server: Mutex<ServerStatus>,
    http: reqwest::Client,
    cache: PathBuf,
    pub library: Library,
    /// Videos the extension has reported (most recent last), for naming audios and for
    /// the "assign an MP3" list in the extension options.
    pub videos: Mutex<Vec<SeenVideo>>,
    /// Folder of the model store (for the downloaded ffmpeg).
    pub models_root: Mutex<PathBuf>,
    pub queue: Mutex<Vec<Queued>>,
    wake_worker: tokio::sync::Notify,
    /// Use MyLearn's Spanish captions as the script when a video has them (setting).
    pub prefer_mylearn_es: std::sync::atomic::AtomicBool,
    /// One Whisper at a time (it takes every CPU core).
    asr_turn: tokio::sync::Mutex<()>,
    /// The translation model, loaded on the GPU while there is work.
    llama: tokio::sync::Mutex<Option<crate::translate::LlamaServer>>,
    /// Which translation model is loaded (for the Estado screen).
    pub loaded_model: Mutex<Option<&'static str>>,
    /// The XTTS voice, loaded (CPU) while there is work.
    voz: tokio::sync::Mutex<Option<crate::voz::Voz>>,
    /// Other AI programs holding the GPU (asked about in the UI; translation waits for them).
    pub rivals: Arc<crate::rivals::Rivals>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenVideo {
    #[serde(flatten)]
    pub meta: VideoMeta,
    pub last_seen: String,
}

#[derive(Clone)]
pub struct Companion(pub Arc<Inner>);

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Caption {
    lang: Option<String>,
    label: Option<String>,
    src: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Media {
    media_id: String,
    /// Sent by the extension's look-ahead: prepare it, but after what you're watching.
    #[serde(default)]
    prefetch: bool,
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    captions: Vec<Caption>,
    /// HLS master (has a separate English audio rendition) and progressive MP4, for Whisper.
    #[serde(default)]
    hls: Option<String>,
    #[serde(default)]
    mp4: Option<String>,
    /// What the player listed (format · server), to explain a missing address in the log.
    #[serde(default)]
    source_types: Vec<String>,
    #[serde(default)]
    course: String,
    #[serde(default)]
    module: String,
    #[serde(default)]
    video: String,
    #[serde(default)]
    page_url: String,
}

impl Media {
    fn meta(&self) -> VideoMeta {
        VideoMeta {
            media_id: self.media_id.clone(),
            course: self.course.clone(),
            module: self.module.clone(),
            video: if self.video.is_empty() { self.title.clone() } else { self.video.clone() },
            page_url: self.page_url.clone(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlaybackEvent {
    state: String,
    #[serde(default)]
    media_id: String,
    #[serde(default)]
    drift_ms: Option<f64>,
    #[serde(default)]
    detail: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ByMedia {
    #[serde(rename = "mediaId")]
    media_id: String,
}

pub fn cache_dir() -> PathBuf {
    if let Some(p) = std::env::var_os("COLOMBORACLE_CACHE") {
        return PathBuf::from(p);
    }
    directories::ProjectDirs::from("", "", "Colomboracle")
        .map(|d| d.data_local_dir().join("cache"))
        .unwrap_or_else(|| PathBuf::from("cache"))
}

fn safe(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

fn videos_path() -> PathBuf {
    cache_dir().join("videos.json")
}

fn queue_path() -> PathBuf {
    cache_dir().join("queue.json")
}

impl Companion {
    pub fn new(log: Activity, token: String, library: Library, models_root: PathBuf) -> Self {
        let videos: Vec<SeenVideo> = std::fs::read(videos_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .build()
            .expect("http client");
        Self(Arc::new(Inner {
            log,
            token: Mutex::new(token),
            jobs: Mutex::new(Vec::new()),
            ext: Mutex::new(ExtStatus::default()),
            server: Mutex::new(ServerStatus::Starting),
            http,
            cache: cache_dir(),
            library,
            videos: Mutex::new(videos),
            models_root: Mutex::new(models_root),
            queue: Mutex::new(Vec::new()),
            wake_worker: tokio::sync::Notify::new(),
            prefer_mylearn_es: std::sync::atomic::AtomicBool::new(true),
            asr_turn: tokio::sync::Mutex::new(()),
            llama: tokio::sync::Mutex::new(None),
            loaded_model: Mutex::new(None),
            voz: tokio::sync::Mutex::new(None),
            rivals: crate::rivals::Rivals::new(),
        }))
        .restore_queue()
    }

    /// Re-create the jobs that were waiting in the queue when the app closed.
    fn restore_queue(self) -> Self {
        let saved: Vec<Queued> = std::fs::read(queue_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let mut kept = Vec::new();
        for q in saved {
            // only if its transcript (or Spanish script) is still in the cache
            let dir = self.0.cache.join(safe(&q.media_id));
            let has = ["segments_en.json", "segments_es_mylearn.json", "segments_es_ia.json"].iter().any(|f| dir.join(f).is_file());
            if !has {
                continue;
            }
            self.0.jobs.lock().unwrap().push(Job {
                id: q.id.clone(),
                media_id: q.media_id.clone(),
                title: q.title.clone(),
                state: "queued".into(),
                stage: "En cola".into(),
                progress: 0.25,
                error: None,
                track: None,
                prefetch: q.prefetch,
                steps: [StepState::Done, StepState::Done, StepState::Pending, StepState::Pending, StepState::Pending],
            });
            kept.push(q);
        }
        if !kept.is_empty() {
            self.0.log.info(Source::App, format!("Cola recuperada: {} videos esperando.", kept.len()));
        }
        *self.0.queue.lock().unwrap() = kept;
        self
    }

    fn save_queue(&self) {
        let snapshot = serde_json::to_vec_pretty(&*self.0.queue.lock().unwrap()).unwrap_or_default();
        let _ = std::fs::create_dir_all(cache_dir()).and_then(|()| std::fs::write(queue_path(), snapshot));
    }

    fn enqueue(&self, id: &str, media_id: &str, title: &str, prefetch: bool) {
        let mut q = self.0.queue.lock().unwrap();
        if !q.iter().any(|x| x.id == id) {
            q.push(Queued { id: id.into(), media_id: media_id.into(), title: title.into(), prefetch, parked: false });
        }
        drop(q);
        self.save_queue();
        self.0.wake_worker.notify_one();
    }

    /// (waiting to run, waiting for an engine)
    pub fn queue_counts(&self) -> (usize, usize) {
        let q = self.0.queue.lock().unwrap();
        (q.iter().filter(|x| !x.parked).count(), q.iter().filter(|x| x.parked).count())
    }

    /// Remove a job (and its queue entry). Used by the Estado screen.
    pub fn cancel(&self, id: &str) {
        self.0.queue.lock().unwrap().retain(|q| q.id != id);
        self.save_queue();
        let mut jobs = self.0.jobs.lock().unwrap();
        if let Some(j) = jobs.iter().find(|j| j.id == id) {
            self.0.log.info(Source::App, format!("Quitado de la cola: «{}».", j.title));
        }
        jobs.retain(|j| j.id != id);
        drop(jobs);
        self.0.log.wake();
    }

    /// Remove finished/stopped jobs from the list (the queue is untouched).
    pub fn clear_finished(&self) {
        self.0.jobs.lock().unwrap().retain(|j| !matches!(j.state.as_str(), "ready" | "error" | "script"));
        self.0.log.wake();
    }

    /// The single worker: heavy steps, one job at a time, foreground before look-ahead.
    async fn worker(self) {
        loop {
            let next = {
                let q = self.0.queue.lock().unwrap();
                q.iter().find(|x| !x.parked && !x.prefetch).or_else(|| q.iter().find(|x| !x.parked)).cloned()
            };
            match next {
                Some(item) => self.heavy(item).await,
                None => {
                    // Nothing left to translate: give the GPU memory back.
                    if let Some(s) = self.0.llama.lock().await.take() {
                        s.stop().await;
                        *self.0.loaded_model.lock().unwrap() = None;
                        self.0.log.info(Source::Translation, "Cola vacía: el modelo de traducción se descargó de la GPU.");
                    }
                    if let Some(v) = self.0.voz.lock().await.take() {
                        v.stop().await;
                        self.0.log.info(Source::Voice, "Cola vacía: la voz se descargó de la memoria.");
                    }
                    self.0.wake_worker.notified().await
                }
            }
        }
    }

    async fn heavy(&self, item: Queued) {
        let log = &self.0.log;
        let dir = self.0.cache.join(safe(&item.media_id));
        let prefer = self.0.prefer_mylearn_es.load(std::sync::atomic::Ordering::SeqCst);
        let mylearn = crate::translate::script_path(&dir, true);
        let ia = crate::translate::script_path(&dir, false);
        let have_script = (prefer && mylearn.is_file()) || ia.is_file();

        if !have_script {
            self.update(&item.id, |j| {
                j.steps[2] = StepState::Running;
                j.state = "working".into();
                j.stage = "Traduciendo".into();
            });
            match self.translate(&item, &dir).await {
                Ok(true) => {}
                Ok(false) => return self.park(&item.id), // an engine or model is missing
                Err(e) => {
                    log.error(Source::Translation, format!("«{}»: la traducción falló: {e}", item.title));
                    self.stop_failed(&item.id, 2, &format!("La traducción falló: {e}"));
                    return self.park(&item.id);
                }
            }
        }

        self.update(&item.id, |j| {
            j.steps[2] = StepState::Done;
            j.progress = 0.75;
        });

        // 4. Voice. If it can't run, the Spanish script is still a result on its own
        // (subtitles in the extension) and the job waits for what's missing.
        match self.voice(&item, &dir).await {
            Ok(Some(())) => {
                self.0.queue.lock().unwrap().retain(|q| q.id != item.id);
                self.save_queue();
            }
            Ok(None) => {} // paused for the video being watched; continues later
            Err(e) => {
                log.warn(Source::Voice, format!("«{}»: {e}. El guion en español quedó listo.", item.title));
                self.update(&item.id, |j| {
                    j.steps[3] = StepState::Unavailable;
                    j.state = "script".into();
                    j.stage = "Guion listo · falta la voz".into();
                    j.error = Some(e.clone());
                });
                self.park(&item.id);
            }
        }
    }

    /// Speak the Spanish script with XTTS and store the MP3. Ok(None) = paused.
    async fn voice(&self, item: &Queued, dir: &std::path::Path) -> Result<Option<()>, String> {
        let log = &self.0.log;
        let root = self.0.models_root.lock().unwrap().clone();
        let missing = crate::voz::missing_for_voice(&root);
        if !missing.is_empty() {
            return Err(format!("para la voz falta instalar {} (Modelos)", crate::engines::join_es(&missing)));
        }
        let ffmpeg = crate::tools::ffmpeg(&root).ok_or("falta ffmpeg")?;
        let prefer = self.0.prefer_mylearn_es.load(std::sync::atomic::Ordering::SeqCst);
        let mylearn = crate::translate::script_path(dir, true);
        let path = if prefer && mylearn.is_file() { mylearn } else { crate::translate::script_path(dir, false) };
        let script: Vec<crate::voz::ScriptCue> = std::fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or("no encontré el guion en español en la caché")?;

        self.update(&item.id, |j| {
            j.steps[3] = StepState::Running;
            j.state = "working".into();
            j.error = None;
        });
        if !crate::voz::env_ready(&root) {
            self.update(&item.id, |j| j.stage = "Preparando la voz (una sola vez)…".into());
            let l = log.clone();
            crate::voz::setup_env(&root, move |m| l.info(Source::Voice, m)).await?;
        }
        let mut guard = self.0.voz.lock().await;
        if !guard.as_mut().is_some_and(|v| v.alive()) {
            self.update(&item.id, |j| j.stage = "Cargando la voz…".into());
            log.info(Source::Voice, "Cargando la voz XTTS-v2 (narradora colombiana) en el procesador…");
            let t0 = Instant::now();
            *guard = Some(crate::voz::Voz::start(&root).await?);
            log.ok(Source::Voice, format!("Voz lista en {:.0} s.", t0.elapsed().as_secs_f64()));
        }
        let voz = guard.as_mut().unwrap();
        log.info(Source::Voice, format!("Poniendo voz a «{}»…", item.title));
        let t0 = Instant::now();
        let out = dir.join("dub_es.wav");
        let id = item.id.clone();
        let me = self.clone();
        let done = crate::voz::dub(
            voz,
            &ffmpeg,
            &script,
            &dir.join("voz"),
            &out,
            // A look-ahead video steps aside when you ask for the one you're watching.
            || !item.prefetch || !me.0.queue.lock().unwrap().iter().any(|q| q.id != id && !q.prefetch && !q.parked),
            |d, t| {
                self.update(&item.id, |j| {
                    j.stage = format!("Voz {d}/{t}");
                    j.progress = 0.75 + 0.2 * d as f32 / t.max(1) as f32;
                })
            },
        )
        .await;
        drop(guard);
        match done? {
            None => {
                log.info(Source::Voice, format!("«{}»: voz en pausa; primero el video que estás viendo.", item.title));
                self.update(&item.id, |j| j.stage = "En pausa: primero el video que estás viendo".into());
                Ok(None)
            }
            Some(()) => {
                log.ok(Source::Voice, format!("Voz lista para «{}» en {:.0} s.", item.title, t0.elapsed().as_secs_f64()));
                let meta = self.known_video(&item.media_id).unwrap_or_else(|| VideoMeta {
                    media_id: item.media_id.clone(),
                    video: item.title.clone(),
                    ..Default::default()
                });
                self.finish_with_wav(&item.id, &meta, &out)?;
                let _ = std::fs::remove_file(&out);
                Ok(Some(()))
            }
        }
    }

    /// The Spanish script of a video as WebVTT (from MyLearn or translated).
    pub fn script_vtt(&self, media_id: &str) -> PathBuf {
        self.0.cache.join(safe(media_id)).join("captions_es.vtt")
    }

    fn park(&self, id: &str) {
        if let Some(q) = self.0.queue.lock().unwrap().iter_mut().find(|q| q.id == id) {
            q.parked = true;
        }
    }

    /// Translate the English transcript with the local model. Ok(false) = engine/model missing.
    async fn translate(&self, item: &Queued, dir: &std::path::Path) -> Result<bool, String> {
        let log = &self.0.log;
        let root = self.0.models_root.lock().unwrap().clone();
        let missing = crate::engines::missing_for_translation(&root);
        if !missing.is_empty() {
            let what = crate::engines::join_es(&missing);
            if item.prefetch {
                log.info(Source::Translation, format!("«{}»: transcripción lista; para traducir falta {what} (Modelos).", item.title));
                self.update(&item.id, |j| {
                    j.steps[2] = StepState::Unavailable;
                    j.state = "waiting".into();
                    j.stage = "Falta el motor de traducción".into();
                });
            } else {
                log.warn(Source::Translation, format!("Para traducir falta instalar {what} en Modelos. La transcripción quedó guardada."));
                self.stop(&item.id, 2, &format!("Falta instalar {what} (Modelos). La transcripción quedó guardada."));
            }
            return Ok(false);
        }
        let cues: Vec<Cue> = std::fs::read(dir.join("segments_en.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .ok_or("no encontré la transcripción en inglés en la caché")?;
        let exe = crate::engines::llama_server(&root).ok_or("llama-server no está")?;
        let (model_id, model) = crate::engines::translate_model(&root).ok_or("no hay modelo de traducción")?;

        let mut guard = self.0.llama.lock().await;
        let ready = guard.as_mut().is_some_and(|s| s.alive() && s.model_id == model_id);
        if !ready {
            if let Some(old) = guard.take() {
                old.stop().await;
            }
            self.wait_for_gpu(item).await;
            self.update(&item.id, |j| j.stage = "Cargando el modelo de traducción en la GPU…".into());
            log.info(Source::Translation, format!("Cargando {model_id} en la GPU con llama.cpp (Vulkan)…"));
            let t0 = Instant::now();
            let s = crate::translate::LlamaServer::start(&exe, model_id, &model, &self.0.http).await?;
            log.ok(Source::Translation, format!("Modelo de traducción listo en {:.0} s.", t0.elapsed().as_secs_f64()));
            *self.0.loaded_model.lock().unwrap() = Some(model_id);
            *guard = Some(s);
        }
        log.info(Source::Translation, format!("Traduciendo «{}» ({} segmentos)…", item.title, cues.len()));
        let t0 = Instant::now();
        let base = format!("http://127.0.0.1:{}", crate::translate::PORT);
        let id = item.id.clone();
        let es = crate::translate::translate_cues(&self.0.http, &base, &cues, |d, t| {
            self.update(&id, |j| {
                j.stage = format!("Traduciendo {d}/{t}");
                j.progress = 0.3 + 0.4 * d as f32 / t.max(1) as f32;
            });
        })
        .await?;
        drop(guard);
        std::fs::write(crate::translate::script_path(dir, false), serde_json::to_vec_pretty(&es).unwrap_or_default())
            .and_then(|()| std::fs::write(dir.join("captions_es.vtt"), crate::translate::to_vtt(&es)))
            .map_err(|e| format!("no pude guardar el guion: {e}"))?;
        log.ok(
            Source::Translation,
            format!("Traducción lista: «{}», {} segmentos en {:.0} s ({model_id}).", item.title, es.len(), t0.elapsed().as_secs_f64()),
        );
        Ok(true)
    }

    /// With another AI on the GPU our model wouldn't fit and would crawl in system RAM, so
    /// wait until the user closes it or chooses to leave it open (asked in the UI).
    async fn wait_for_gpu(&self, item: &Queued) {
        let rivals = &self.0.rivals;
        rivals.rescan();
        // Give that first scan a moment, so a rival already there is seen before loading.
        let _ = tokio::time::timeout(Duration::from_secs(5), rivals.changed.notified()).await;
        let mut waited = false;
        loop {
            let pending = rivals.pending();
            if pending.is_empty() {
                if waited {
                    self.0.log.info(Source::Translation, format!("Ya no hay otra IA pendiente en la GPU; sigo con «{}».", item.title));
                }
                return;
            }
            if !waited {
                let names: Vec<&str> = pending.iter().map(|r| r.name.as_str()).collect();
                self.0.log.warn(
                    Source::Translation,
                    format!(
                        "«{}» espera: {} está usando la GPU. Decide en Colomboracle si la cierras o la dejas abierta (la traducción irá más lenta).",
                        item.title,
                        crate::engines::join_es(&names)
                    ),
                );
                self.update(&item.id, |j| j.stage = "En espera: otra IA ocupa la GPU (decide en Colomboracle)".into());
                waited = true;
            }
            let _ = tokio::time::timeout(Duration::from_secs(5), rivals.changed.notified()).await;
        }
    }

    pub fn start(&self, rt: &tokio::runtime::Handle, port: u16) {
        self.0.rivals.start(self.0.log.clone());
        let me = self.clone();
        rt.spawn(async move {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => {
                    *me.0.server.lock().unwrap() = ServerStatus::Listening(port);
                    me.0.log.ok(Source::App, format!("Servidor local escuchando en 127.0.0.1:{port}; esperando a la extensión."));
                    tokio::spawn(me.clone().worker());
                    let app = me.router();
                    if let Err(e) = axum::serve(l, app).await {
                        *me.0.server.lock().unwrap() = ServerStatus::Failed(e.to_string());
                        me.0.log.error(Source::App, format!("El servidor local se detuvo: {e}"));
                    }
                }
                Err(e) => {
                    let msg = format!("No se pudo abrir el puerto {port}: {e}. ¿Hay otra copia de Colomboracle abierta?");
                    *me.0.server.lock().unwrap() = ServerStatus::Failed(msg.clone());
                    me.0.log.error(Source::App, msg);
                }
            }
        });
    }

    pub fn set_token(&self, t: String) {
        *self.0.token.lock().unwrap() = t;
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.0.jobs.lock().unwrap().clone()
    }

    fn router(&self) -> Router {
        Router::new()
            .route("/health", get(health))
            .route("/jobs", post(create_job).get(job_by_media))
            .route("/jobs/{id}", get(job_by_id))
            .route("/events", post(event))
            .route("/videos", post(video_seen).get(videos_list))
            .route("/library", get(library_list))
            .route(
                "/library/{media_id}/audio",
                put(upload_audio).get(get_audio).layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
            )
            .route("/sample.wav", get(sample))
            .route("/subtitles/{media_id}", get(subtitles))
            .with_state(self.clone())
    }

    /// Check origin + pairing code; record that the extension is alive.
    fn auth(&self, headers: &HeaderMap) -> Result<(), Response> {
        let expected_origin = format!("chrome-extension://{EXTENSION_ID}");
        if let Some(o) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            if o != expected_origin {
                return Err((StatusCode::FORBIDDEN, "origin not allowed").into_response());
            }
        }
        let given = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .unwrap_or("");
        let ok = {
            let t = self.0.token.lock().unwrap();
            given.len() == t.len() && given.bytes().zip(t.bytes()).fold(0u8, |a, (x, y)| a | (x ^ y)) == 0
        };
        let version = headers.get("x-colomboracle-ext").and_then(|v| v.to_str().ok()).map(str::to_owned);
        let mut ext = self.0.ext.lock().unwrap();
        if !ok {
            ext.rejected += 1;
            if ext.rejected == 1 || ext.rejected % 20 == 0 {
                self.0.log.warn(
                    Source::Extension,
                    "La extensión se conectó con un código de emparejamiento incorrecto. Cópialo desde Estado → Emparejamiento a las opciones de la extensión.",
                );
            }
            return Err((StatusCode::UNAUTHORIZED, "bad pairing code").into_response());
        }
        let fresh = ext.last_seen.is_none_or(|t| t.elapsed() > Duration::from_secs(120));
        ext.last_seen = Some(Instant::now());
        let changed = version.is_some() && ext.version != version;
        if version.is_some() {
            ext.version = version.clone();
        }
        drop(ext);
        if fresh {
            self.0.log.ok(Source::Extension, format!("Extensión conectada (v{}).", version.as_deref().unwrap_or("?")));
        }
        // Chrome keeps running the old extension code until it is reloaded.
        let bundled = crate::extension::bundled_version();
        if (fresh || changed) && version.as_deref().is_some_and(|v| v != bundled) {
            self.0.log.warn(
                Source::Extension,
                format!(
                    "La extensión que corre en Chrome es v{} y la de esta app es v{bundled}. En chrome://extensions pulsa ⟳ en Colomboracle y recarga la página de MyLearn.",
                    version.as_deref().unwrap_or("?")
                ),
            );
        }
        Ok(())
    }

    fn update(&self, id: &str, f: impl FnOnce(&mut Job)) {
        if let Some(j) = self.0.jobs.lock().unwrap().iter_mut().find(|j| j.id == id) {
            f(j);
        }
        self.0.log.wake();
    }

    async fn run(self, id: String, media: Media) {
        let log = &self.0.log;
        let title = media.meta().display_name();
        self.update(&id, |j| {
            j.steps[0] = StepState::Done;
            j.steps[1] = StepState::Running;
            j.state = "working".into();
            j.stage = "Transcribiendo".into();
            j.progress = 0.05;
        });

        let dir = self.0.cache.join(safe(&media.media_id));
        let lang_is = |c: &&Caption, p: &str| {
            c.lang.as_deref().is_some_and(|l| l.to_ascii_lowercase().starts_with(p))
                || c.label.as_deref().is_some_and(|l| l.to_ascii_lowercase().starts_with(if p == "en" { "english" } else { "espa" }))
        };

        // 0. MyLearn already has Spanish captions and the user prefers them: that's the script.
        if self.0.prefer_mylearn_es.load(std::sync::atomic::Ordering::SeqCst) {
            if let Some(es) = media.captions.iter().find(|c| lang_is(c, "es")) {
                match self.fetch_vtt(&es.src).await {
                    Ok((vtt, cues)) => {
                        let script: Vec<crate::translate::EsCue> = cues
                            .iter()
                            .map(|c| crate::translate::EsCue { start: c.start, end: c.end, text: c.text.clone(), en: String::new() })
                            .collect();
                        let saved = std::fs::create_dir_all(&dir)
                            .and_then(|()| std::fs::write(dir.join("captions_es.vtt"), &vtt))
                            .and_then(|()| std::fs::write(crate::translate::script_path(&dir, true), serde_json::to_vec_pretty(&script).unwrap_or_default()));
                        if let Err(e) = saved {
                            log.warn(Source::App, format!("No pude guardar el guion en caché: {e}"));
                        }
                        log.ok(
                            Source::Translation,
                            format!("«{title}»: guion en español tomado de los subtítulos en español de MyLearn ({} segmentos); no hace falta traducir.", script.len()),
                        );
                        let mut prefetch = media.prefetch;
                        self.update(&id, |j| {
                            j.steps[1] = StepState::Done;
                            j.steps[2] = StepState::Done;
                            j.state = "queued".into();
                            j.stage = "En cola".into();
                            j.progress = 0.7;
                            prefetch = j.prefetch;
                        });
                        return self.enqueue(&id, &media.media_id, &title, prefetch);
                    }
                    Err(e) => log.warn(Source::Translation, format!("Los subtítulos en español no sirvieron ({e}); se traduce con la IA.")),
                }
            }
        }

        // 1. English transcript: MyLearn's English captions, or Whisper on the audio.
        let (cues, how) = if let Some(en) = media.captions.iter().find(|c| lang_is(c, "en")) {
            log.info(Source::Transcription, format!("Descargando subtítulos en inglés ({}) de «{title}»…", en.label.as_deref().unwrap_or("English")));
            match self.fetch_vtt(&en.src).await {
                Ok((vtt, cues)) => {
                    let _ = std::fs::create_dir_all(&dir).and_then(|()| std::fs::write(dir.join("captions_en.vtt"), &vtt));
                    (cues, "subtítulos humanos de MyLearn")
                }
                Err(e) => {
                    log.error(Source::Transcription, format!("No pude usar los subtítulos en inglés: {e}"));
                    return self.stop_failed(&id, 1, &e);
                }
            }
        } else {
            match self.whisper(&id, &media, &title, &dir).await {
                Some(c) => (c, "Whisper"),
                None => return,
            }
        };
        let words: usize = cues.iter().map(|c| c.text.split_whitespace().count()).sum();
        let dir = self.0.cache.join(safe(&media.media_id));
        let saved = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join("segments_en.json"), serde_json::to_vec_pretty(&cues).unwrap_or_default()));
        if let Err(e) = saved {
            log.warn(Source::App, format!("No pude guardar la transcripción en caché: {e}"));
        }
        let mins = media.duration / 60.0;
        log.ok(
            Source::Transcription,
            format!("Transcripción lista: {} segmentos, {words} palabras, {mins:.1} min ({how}).", cues.len()),
        );
        // The heavy steps wait their turn in the queue (prefetch may have changed meanwhile).
        let mut prefetch = media.prefetch;
        self.update(&id, |j| {
            j.steps[1] = StepState::Done;
            j.state = "queued".into();
            j.stage = "En cola".into();
            j.progress = 0.25;
            prefetch = j.prefetch;
        });
        self.enqueue(&id, &media.media_id, &title, prefetch);
    }

    /// Download and check a WebVTT caption file. Err is a message for the user.
    async fn fetch_vtt(&self, url: &str) -> Result<(String, Vec<Cue>), String> {
        let vtt = self.fetch_text(url).await.map_err(|e| format!("No se pudieron descargar los subtítulos: {e}"))?;
        if !vtt.trim_start_matches('\u{feff}').trim_start().starts_with("WEBVTT") {
            let peek: String = vtt.chars().take(80).collect();
            self.0.log.warn(Source::Transcription, format!("Lo que llegó no son subtítulos WebVTT: {peek}"));
            return Err("El servidor de subtítulos no devolvió un archivo válido (¿enlace vencido?). Recarga la página e inténtalo otra vez.".into());
        }
        let cues = parse_vtt(&vtt);
        if cues.is_empty() {
            return Err("Los subtítulos están vacíos.".into());
        }
        Ok((vtt, cues))
    }

    /// English transcript with Whisper from the video's audio. None = the job was stopped.
    async fn whisper(&self, id: &str, media: &Media, title: &str, dir: &std::path::Path) -> Option<Vec<Cue>> {
        let log = &self.0.log;
        // Transcribed before (with Whisper): reuse it.
        if let Some(c) = std::fs::read(dir.join("segments_en.json")).ok().and_then(|b| serde_json::from_slice::<Vec<Cue>>(&b).ok()) {
            if !c.is_empty() {
                log.info(Source::Transcription, format!("«{title}»: se reutiliza la transcripción guardada."));
                return Some(c);
            }
        }
        let root = self.0.models_root.lock().unwrap().clone();
        let missing = crate::engines::missing_for_asr(&root);
        if !missing.is_empty() {
            let what = crate::engines::join_es(&missing);
            log.warn(Source::Transcription, format!("«{title}» no trae subtítulos en inglés; para usar Whisper falta instalar {what} en Modelos."));
            self.stop(id, 1, &format!("Este video no trae subtítulos en inglés. Para transcribirlo con Whisper falta instalar {what} (Modelos)."));
            return None;
        }
        let Some(src) = media.hls.clone().or_else(|| media.mp4.clone()) else {
            let seen = if media.source_types.is_empty() {
                "ninguna fuente (si la extensión es anterior a 0.6.0, recárgala en chrome://extensions)".to_string()
            } else {
                media.source_types.join(" | ")
            };
            log.error(Source::Transcription, format!("«{title}»: no llegó una dirección de video que ffmpeg pueda leer. El reproductor mostró: {seen}"));
            self.stop_failed(id, 1, "No llegó una dirección del video para bajar su audio (ver el registro). Recarga la página e inténtalo otra vez.");
            return None;
        };
        let ff = crate::tools::ffmpeg(&root)?;
        let cli = crate::engines::whisper_cli(&root)?;
        let model = crate::engines::whisper_model(&root)?;
        let _ = std::fs::create_dir_all(dir);
        let wav = dir.join("audio_en.wav");
        if !wav.is_file() {
            self.update(id, |j| j.stage = "Bajando el audio del video…".into());
            log.info(Source::Transcription, format!("«{title}» no trae subtítulos en inglés: bajando solo su audio para Whisper…"));
            // The signed link expires: this happens right away, not in the queue.
            if let Err(e) = crate::asr::extract_audio(&ff, &src, &wav).await {
                log.error(Source::Transcription, format!("«{title}»: {e}"));
                self.stop_failed(id, 1, &e);
                return None;
            }
        }
        self.update(id, |j| j.stage = "Espera su turno para Whisper".into());
        let _turn = self.0.asr_turn.lock().await;
        self.update(id, |j| {
            j.stage = "Transcribiendo con Whisper…".into();
            j.progress = 0.1;
        });
        log.info(Source::Transcription, format!("Transcribiendo «{title}» con Whisper (CPU)…"));
        let t0 = Instant::now();
        match crate::asr::transcribe(&cli, &model, &wav, dir).await {
            Ok(c) => {
                log.ok(Source::Transcription, format!("Whisper terminó «{title}» en {:.0} s.", t0.elapsed().as_secs_f64()));
                let _ = std::fs::remove_file(&wav);
                Some(c)
            }
            Err(e) => {
                log.error(Source::Transcription, format!("«{title}»: {e}"));
                self.stop_failed(id, 1, &e);
                None
            }
        }
    }

    async fn fetch_text(&self, url: &str) -> Result<String, String> {
        // MyLearn sometimes lists caption links as http://; always fetch them over https
        // (a local test server on 127.0.0.1 is the only exception).
        let url = if url.starts_with("http://127.0.0.1") { url.to_owned() } else { url.replacen("http://", "https://", 1) };
        let mut last = String::new();
        for attempt in 0..5u32 {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(800 * 2u64.pow(attempt - 1))).await;
            }
            match self.0.http.get(&url).send().await {
                Ok(r) if r.status().is_success() => match r.text().await {
                    Ok(t) => return Ok(t),
                    Err(e) => last = e.to_string(),
                },
                Ok(r) => last = format!("HTTP {}", r.status()),
                Err(e) => last = e.to_string(),
            }
        }
        Err(last)
    }

    /// Record (or refresh) a video the extension saw, keeping the 200 most recent.
    pub fn remember_video(&self, meta: &VideoMeta) {
        if meta.media_id.is_empty() {
            return;
        }
        let mut v = self.0.videos.lock().unwrap();
        let was_known = v.iter().any(|x| x.meta.media_id == meta.media_id);
        v.retain(|x| x.meta.media_id != meta.media_id);
        v.push(SeenVideo { meta: meta.clone(), last_seen: colombo_audio::now_rfc3339() });
        let excess = v.len().saturating_sub(200);
        v.drain(..excess);
        let snapshot = serde_json::to_vec_pretty(&*v).unwrap_or_default();
        drop(v);
        let _ = std::fs::create_dir_all(cache_dir()).and_then(|()| std::fs::write(videos_path(), snapshot));
        if !was_known {
            self.0.log.info(Source::Extension, format!("Video abierto: {}", meta.display_name()));
        }
        // An audio saved before the names were known gets its proper name and tags now.
        if !meta.course.trim().is_empty() {
            match self.0.library.relabel(meta) {
                Ok(Some(e)) => self.0.log.ok(Source::App, format!("Audio renombrado con el nombre del video: {}", e.file)),
                Ok(None) => {}
                Err(e) => self.0.log.warn(Source::App, format!("No se pudo renombrar el audio: {e}")),
            }
        }
    }

    fn known_video(&self, media_id: &str) -> Option<VideoMeta> {
        self.0.videos.lock().unwrap().iter().rev().find(|v| v.meta.media_id == media_id).map(|v| v.meta.clone())
    }

    /// A finished job pointing at the library audio.
    fn ready_job(&self, media_id: &str, title: &str) -> Job {
        let mut jobs = self.0.jobs.lock().unwrap();
        jobs.retain(|j| j.media_id != media_id);
        let job = Job {
            id: format!("job-{}", rand::random::<u32>()),
            media_id: media_id.into(),
            title: title.into(),
            state: "ready".into(),
            stage: "Listo".into(),
            progress: 1.0,
            error: None,
            track: Some(format!("/library/{}/audio", urlencode(media_id))),
            prefetch: false,
            steps: [StepState::Done, StepState::Done, StepState::Done, StepState::Done, StepState::Pending],
        };
        jobs.push(job.clone());
        drop(jobs);
        self.0.log.wake();
        job
    }

    /// The end of the dubbing pipeline (M2): WAV → MP3 with ffmpeg, tagged and stored
    /// as `<Course>/<Course - Module - Video>.mp3`, then the job is ready.
    pub fn finish_with_wav(&self, job_id: &str, meta: &VideoMeta, wav: &std::path::Path) -> Result<(), String> {
        let root = self.0.models_root.lock().unwrap().clone();
        let Some(ff) = crate::tools::ffmpeg(&root) else {
            self.0.log.error(Source::Voice, "Todavía no hay ffmpeg (la app lo está descargando); el doblaje no se pudo guardar como MP3.");
            return Err("ffmpeg no está instalado".into());
        };
        self.0.log.info(Source::Voice, "Convirtiendo el doblaje a MP3 con ffmpeg…");
        match self.0.library.add_with_ffmpeg(&ff, meta, wav, colombo_audio::Source::Dub) {
            Ok(e) => {
                self.0.log.ok(Source::Voice, format!("Audio guardado: {}", e.file));
                self.update(job_id, |j| {
                    j.steps[3] = StepState::Done;
                    j.state = "ready".into();
                    j.stage = "Listo".into();
                    j.progress = 1.0;
                    j.track = Some(format!("/library/{}/audio", urlencode(&meta.media_id)));
                });
                Ok(())
            }
            Err(e) => {
                self.0.log.error(Source::Voice, format!("ffmpeg falló: {e}"));
                Err(e.to_string())
            }
        }
    }

    fn stop(&self, id: &str, step: usize, msg: &str) {
        self.update(id, |j| {
            j.steps[step] = StepState::Unavailable;
            j.state = "error".into();
            j.stage = "Detenido".into();
            j.error = Some(msg.into());
        });
    }

    fn stop_failed(&self, id: &str, step: usize, msg: &str) {
        self.update(id, |j| {
            j.steps[step] = StepState::Failed;
            j.state = "error".into();
            j.stage = "Error".into();
            j.error = Some(msg.into());
        });
    }
}

async fn health(State(c): State<Companion>, headers: HeaderMap) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    Json(serde_json::json!({ "app": "colomboracle", "version": env!("CARGO_PKG_VERSION") })).into_response()
}

async fn create_job(State(c): State<Companion>, headers: HeaderMap, Json(media): Json<Media>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    let meta = media.meta();
    c.remember_video(&meta);
    let title = meta.display_name();
    if media.prefetch {
        c.0.log.info(Source::Extension, format!("Preparar con anticipación: «{title}»."));
    } else {
        c.0.log.info(Source::Extension, format!("Mensaje de la extensión: doblar «{title}» ({}).", media.media_id));
    }
    // Already have an audio for this video (dubbed before, assigned by hand or imported)?
    if let Ok(Some((entry, _))) = c.0.library.get(&media.media_id) {
        c.0.log.ok(
            Source::App,
            format!("«{title}» ya tiene audio ({}): se reutiliza, no se vuelve a doblar.", entry.source.label()),
        );
        let job = c.ready_job(&media.media_id, &title);
        return Json(job).into_response();
    }
    {
        let mut jobs = c.0.jobs.lock().unwrap();
        if let Some(j) = jobs.iter_mut().rev().find(|j| j.media_id == media.media_id && j.state != "error") {
            // You're watching something that was queued in advance: it goes first now.
            if !media.prefetch && j.prefetch {
                j.prefetch = false;
                let id = j.id.clone();
                let job = j.clone();
                drop(jobs);
                if let Some(q) = c.0.queue.lock().unwrap().iter_mut().find(|q| q.id == id) {
                    q.prefetch = false;
                    q.parked = false; // run it again now, as the video you're watching
                }
                c.save_queue();
                c.0.wake_worker.notify_one();
                c.0.log.info(Source::App, format!("«{title}» estaba en la cola anticipada; pasa al frente."));
                return Json(job).into_response();
            }
            if !media.prefetch {
                c.0.log.info(Source::App, "Ese video ya tiene un doblaje en curso o listo; reutilizándolo.");
            }
            return Json(j.clone()).into_response();
        }
    }
    let id = format!("job-{}", rand::random::<u32>());
    let job = Job {
        id: id.clone(),
        media_id: media.media_id.clone(),
        title,
        state: "queued".into(),
        stage: "En cola".into(),
        progress: 0.0,
        error: None,
        track: None,
        prefetch: media.prefetch,
        steps: [StepState::Pending; 5],
    };
    c.0.jobs.lock().unwrap().push(job.clone());
    tokio::spawn(c.clone().run(id, media));
    Json(job).into_response()
}

async fn job_by_media(State(c): State<Companion>, headers: HeaderMap, Query(q): Query<ByMedia>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    let j = c.0.jobs.lock().unwrap().iter().rev().find(|j| j.media_id == q.media_id).cloned();
    // After a restart (or an import) the audio is in the library even with no job.
    let j = j.or_else(|| match c.0.library.get(&q.media_id) {
        Ok(Some((e, _))) => Some(c.ready_job(&q.media_id, &e.meta.display_name())),
        _ => None,
    });
    Json(j).into_response()
}

async fn job_by_id(State(c): State<Companion>, headers: HeaderMap, Path(id): Path<String>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    match c.0.jobs.lock().unwrap().iter().find(|j| j.id == id) {
        Some(j) => Json(j.clone()).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn event(State(c): State<Companion>, headers: HeaderMap, Json(e): Json<PlaybackEvent>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    let drift = e.drift_ms.map(|d| format!(" (desfase {d:.0} ms)")).unwrap_or_default();
    let log = &c.0.log;
    match e.state.as_str() {
        "started" if e.detail.as_deref() == Some("sample") => {
            log.info(Source::Sync, "Prueba: el audio del video se reemplazó por la muestra de ruido.")
        }
        "started" => log.info(Source::Sync, format!("Reproducción en español iniciada para {}.", e.media_id)),
        "synced" => {
            log.ok(Source::Sync, format!("Doblaje sincronizado con el video{drift}."));
            if let Some(j) = c.0.jobs.lock().unwrap().iter_mut().rev().find(|j| j.media_id == e.media_id) {
                j.steps[4] = StepState::Done;
            }
        }
        "resync" => log.info(Source::Sync, format!("Resincronizado tras un salto{drift}.")),
        "stopped" => log.info(Source::Sync, "Doblaje detenido; el audio original volvió a su volumen."),
        "subtitles" => log.info(Source::Sync, "El guion en español se muestra como subtítulos en el video."),
        "error" => log.warn(Source::Sync, format!("Problema de reproducción: {}", e.detail.unwrap_or_default())),
        other => log.info(Source::Extension, format!("Evento «{other}»{drift}")),
    }
    StatusCode::NO_CONTENT.into_response()
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

async fn video_seen(State(c): State<Companion>, headers: HeaderMap, Json(media): Json<Media>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    c.remember_video(&media.meta());
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VideoRow {
    #[serde(flatten)]
    meta: VideoMeta,
    name: String,
    last_seen: String,
    has_audio: bool,
    /// A dub is queued, running, waiting for an engine or done.
    has_job: bool,
    audio_source: Option<&'static str>,
    audio_file: Option<String>,
}

async fn videos_list(State(c): State<Companion>, headers: HeaderMap) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    let lib = c.0.library.list().unwrap_or_default();
    let with_job: Vec<String> =
        // any job counts (even a stopped one), so the look-ahead doesn't re-open it over and over
        c.0.jobs.lock().unwrap().iter().map(|j| j.media_id.clone()).collect();
    let rows: Vec<VideoRow> = c
        .0
        .videos
        .lock()
        .unwrap()
        .iter()
        .rev()
        .map(|v| {
            let a = lib.iter().find(|e| e.meta.media_id == v.meta.media_id);
            VideoRow {
                meta: v.meta.clone(),
                name: v.meta.display_name(),
                last_seen: v.last_seen.clone(),
                has_audio: a.is_some(),
                has_job: with_job.contains(&v.meta.media_id),
                audio_source: a.map(|e| e.source.label()),
                audio_file: a.map(|e| e.file.clone()),
            }
        })
        .collect();
    Json(rows).into_response()
}

async fn library_list(State(c): State<Companion>, headers: HeaderMap) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    Json(c.0.library.list().unwrap_or_default()).into_response()
}

/// The extension options upload an MP3 for a video: it's tagged and named after the video.
async fn upload_audio(State(c): State<Companion>, headers: HeaderMap, Path(media_id): Path<String>, body: Bytes) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    let Some(meta) = c.known_video(&media_id) else {
        return (StatusCode::NOT_FOUND, "Abre ese video en MyLearn primero para saber su nombre.").into_response();
    };
    let name = meta.display_name();
    c.0.log.info(Source::Extension, format!("Mensaje de la extensión: audio manual para «{name}» ({:.1} MB).", body.len() as f64 / 1_048_576.0));
    let lib = c.0.library.clone();
    let m2 = meta.clone();
    let r = tokio::task::spawn_blocking(move || lib.add_mp3_bytes(&m2, &body, colombo_audio::Source::Manual)).await;
    match r {
        Ok(Ok(e)) => {
            c.0.log.ok(Source::App, format!("Audio manual guardado y etiquetado: {}", e.file));
            c.ready_job(&media_id, &name);
            Json(e).into_response()
        }
        Ok(Err(e)) => {
            c.0.log.warn(Source::App, format!("No se pudo guardar el audio manual: {e}"));
            (StatusCode::BAD_REQUEST, e.to_string()).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn get_audio(State(c): State<Companion>, headers: HeaderMap, Path(media_id): Path<String>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    let Ok(Some((entry, path))) = c.0.library.get(&media_id) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => {
            c.0.log.info(Source::Sync, format!("Enviando audio a la extensión: {}", entry.file));
            ([(header::CONTENT_TYPE, "audio/mpeg")], bytes).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

/// The Spanish script as WebVTT (JSON-wrapped, like every answer the extension reads).
async fn subtitles(State(c): State<Companion>, headers: HeaderMap, Path(media_id): Path<String>) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    match std::fs::read_to_string(c.script_vtt(&media_id)) {
        // Cues ready to add to the player: MyLearn's page doesn't let it load blob: links.
        Ok(vtt) => Json(serde_json::json!({ "vtt": vtt, "cues": parse_vtt(&vtt) })).into_response(),
        Err(_) => (StatusCode::NOT_FOUND, "no hay guion en español para ese video").into_response(),
    }
}

async fn sample(State(c): State<Companion>, headers: HeaderMap) -> Response {
    if let Err(r) = c.auth(&headers) {
        return r;
    }
    c.0.log.info(Source::Extension, "La extensión pidió el audio de prueba (ruido y pitidos).");
    ([(header::CONTENT_TYPE, "audio/wav")], colombo_audio::sample::test_wav(20)).into_response()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub text: String,
}

fn parse_ts(s: &str) -> Option<f64> {
    let s = s.trim();
    let (hms, ms) = s.split_once('.').unwrap_or((s, "0"));
    let parts: Vec<f64> = hms.split(':').map(|p| p.parse::<f64>()).collect::<Result<_, _>>().ok()?;
    let secs = parts.iter().fold(0.0, |acc, p| acc * 60.0 + p);
    Some(secs + format!("0.{ms}").parse::<f64>().ok()?)
}

/// Minimal WebVTT reader: timings and plain text (tags stripped).
pub fn parse_vtt(vtt: &str) -> Vec<Cue> {
    let mut out = Vec::new();
    let mut lines = vtt.lines().peekable();
    while let Some(line) = lines.next() {
        let Some((a, b)) = line.split_once("-->") else { continue };
        let end_tok = b.split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (parse_ts(a), parse_ts(end_tok)) else { continue };
        let mut text = Vec::new();
        while let Some(l) = lines.peek() {
            if l.trim().is_empty() {
                break;
            }
            let mut clean = String::new();
            let mut in_tag = false;
            for ch in lines.next().unwrap().chars() {
                match ch {
                    '<' => in_tag = true,
                    '>' => in_tag = false,
                    c if !in_tag => clean.push(c),
                    _ => {}
                }
            }
            text.push(clean.trim().to_owned());
        }
        let text = text.join(" ");
        if !text.is_empty() {
            out.push(Cue { start, end, text });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vtt() {
        let v = "WEBVTT\n\n00:00:00.000 --> 00:00:03.242 align:middle line:90%\n[AUDIO LOGO]\n\n00:00:04.160 --> 00:00:09.940 align:middle\nTwo years ago, the big breakthrough was\nAI that <i>could</i> answer.\n\n01:02.5 --> 01:03.000\nshort\n";
        let c = parse_vtt(v);
        assert_eq!(c.len(), 3);
        assert_eq!(c[1].text, "Two years ago, the big breakthrough was AI that could answer.");
        assert!((c[1].start - 4.16).abs() < 1e-9);
        assert!((c[2].start - 62.5).abs() < 1e-9);
    }
}
