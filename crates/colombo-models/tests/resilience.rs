//! End-to-end tests against a local HTTP server that behaves like a terrible network:
//! connections cut mid-transfer, stalls, 503s, servers that ignore Range.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::Response;
use colombo_models::archive;
use colombo_models::download::{self, Downloader, Event};
use colombo_models::{DownloadSettings, Error, FileSpec, ModelSpec, Store};
use futures_util::stream;
use rand::Rng;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

#[derive(Clone, Copy, Default)]
struct Mode {
    /// Randomly cut, stall and 503.
    chaos: bool,
    /// Ignore Range headers (always 200 with the whole file).
    no_ranges: bool,
    /// Sleep this long per 16 KiB piece.
    throttle_ms: u64,
    /// Always answer with this status.
    status: Option<u16>,
}

struct Srv {
    data: Vec<u8>,
    mode: Mode,
    served: AtomicU64,
    requests: AtomicU64,
}

async fn serve(State(s): State<Arc<Srv>>, headers: HeaderMap) -> Response {
    s.requests.fetch_add(1, Ordering::Relaxed);
    if let Some(code) = s.mode.status {
        return Response::builder().status(code).body(Body::empty()).unwrap();
    }
    let len = s.data.len() as u64;
    let (mut start, mut end) = (0u64, len - 1);
    let mut partial = false;
    if !s.mode.no_ranges {
        if let Some(r) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("bytes=")) {
            let (a, b) = r.split_once('-').unwrap();
            start = a.parse().unwrap();
            end = if b.is_empty() { len - 1 } else { b.parse::<u64>().unwrap().min(len - 1) };
            partial = true;
        }
    }
    // Chaos decisions for this request.
    let (fail_503, cut_after, stall_after) = if s.mode.chaos {
        let mut rng = rand::rng();
        let roll: f64 = rng.random();
        (
            roll < 0.15,
            (roll < 0.70).then(|| rng.random_range(8 * 1024..300 * 1024u64)),
            (rng.random::<f64>() < 0.10).then(|| rng.random_range(0..64 * 1024u64)),
        )
    } else {
        (false, None, None)
    };
    if fail_503 {
        return Response::builder().status(503).header(header::RETRY_AFTER, "0").body(Body::empty()).unwrap();
    }

    let body_bytes = s.data[start as usize..=end as usize].to_vec();
    let srv = s.clone();
    let throttle = s.mode.throttle_ms;
    let pieces = stream::unfold((0usize, body_bytes), move |(off, data)| {
        let srv = srv.clone();
        async move {
            if off >= data.len() {
                return None;
            }
            if let Some(c) = cut_after {
                if off as u64 >= c {
                    // Abort the connection: the client sees a broken body.
                    return Some((Err(std::io::Error::other("cut")), (data.len(), data)));
                }
            }
            if let Some(st) = stall_after {
                if off as u64 >= st {
                    tokio::time::sleep(Duration::from_secs(4)).await; // longer than the stall timeout
                }
            }
            if throttle > 0 {
                tokio::time::sleep(Duration::from_millis(throttle)).await;
            }
            let n = (16 * 1024).min(data.len() - off);
            srv.served.fetch_add(n as u64, Ordering::Relaxed);
            let piece = bytes::Bytes::copy_from_slice(&data[off..off + n]);
            Some((Ok::<_, std::io::Error>(piece), (off + n, data)))
        }
    });
    let mut b = Response::builder()
        .header(header::ACCEPT_RANGES, if s.mode.no_ranges { "none" } else { "bytes" })
        .header(header::CONTENT_LENGTH, end - start + 1);
    if partial {
        b = b.status(StatusCode::PARTIAL_CONTENT).header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{len}"));
    }
    b.body(Body::from_stream(pieces)).unwrap()
}

async fn spawn(data: Vec<u8>, mode: Mode) -> (String, Arc<Srv>) {
    let srv = Arc::new(Srv { data, mode, served: AtomicU64::new(0), requests: AtomicU64::new(0) });
    let app = axum::Router::new().route("/file.bin", axum::routing::get(serve)).with_state(srv.clone());
    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}/file.bin"), srv)
}

fn random_data(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    rand::rng().fill(&mut v[..]);
    v
}

fn sha(d: &[u8]) -> String {
    hex::encode(Sha256::digest(d))
}

fn spec(url: &str, data: &[u8]) -> ModelSpec {
    ModelSpec {
        id: "test-model".into(),
        name: "Test".into(),
        role: "test".into(),
        license: "MIT".into(),
        files: vec![FileSpec { name: "file.bin".into(), url: url.into(), mirrors: vec![], size: data.len() as u64, sha256: sha(data) }],
    }
}

fn fast_settings() -> DownloadSettings {
    DownloadSettings {
        connections: 4,
        chunk_mib: 1,
        stall_timeout_secs: 1,
        connect_timeout_secs: 2,
        checkpoint_mib: 1,
        max_backoff_secs: 1,
        give_up_after: None,
    }
}

fn collect_events() -> (tokio::sync::mpsc::UnboundedSender<Event>, Arc<std::sync::Mutex<Vec<Event>>>) {
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let l = log.clone();
    tokio::spawn(async move {
        while let Some(e) = rx.recv().await {
            l.lock().unwrap().push(e);
        }
    });
    (tx, log)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn survives_heavy_packet_loss() {
    let data = random_data(6 * 1024 * 1024 + 12345);
    let (url, srv) = spawn(data.clone(), Mode { chaos: true, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let (tx, log) = collect_events();
    let dl = Downloader::new(store.clone(), fast_settings()).unwrap().with_events(tx);

    tokio::time::timeout(Duration::from_secs(180), dl.download_model(&spec(&url, &data))).await.expect("too slow").unwrap();

    let got = std::fs::read(store.final_path("test-model", "file.bin")).unwrap();
    assert_eq!(sha(&got), sha(&data));
    assert!(store.get_installed("test-model").unwrap().is_some());
    let retries = log.lock().unwrap().iter().filter(|e| matches!(e, Event::Retrying { .. })).count();
    assert!(retries > 5, "chaos server should have forced retries, saw {retries}");
    // Resuming means we never re-fetch much: well under 2x the file even with constant cuts.
    let served = srv.served.load(Ordering::Relaxed);
    assert!(served < data.len() as u64 * 3 / 2, "served {served} for {} bytes", data.len());
    assert!(!store.partial_dir("test-model").exists(), "partial folder should be cleaned up");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_and_resume_later_keeps_progress() {
    let data = random_data(8 * 1024 * 1024);
    let (url, srv) = spawn(data.clone(), Mode { throttle_ms: 30, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let s = spec(&url, &data);

    // First session: cancel part-way (like closing the app or losing the network for good).
    let dl = Downloader::new(store.clone(), fast_settings()).unwrap();
    let cancel = dl.cancel_token();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        cancel.cancel();
    });
    let r = dl.download_model(&s).await;
    assert!(matches!(r, Err(Error::Cancelled)), "{r:?}");
    drop(dl);
    let (done, total) = download::partial_progress(&store, &s);
    assert!(done > 0 && done < total, "progress should be saved, got {done}/{total}");
    let served_first = srv.served.load(Ordering::Relaxed);

    // Second session: a brand new downloader (like restarting the app) continues.
    let dl = Downloader::new(store.clone(), fast_settings()).unwrap();
    dl.download_model(&s).await.unwrap();
    let got = std::fs::read(store.final_path("test-model", "file.bin")).unwrap();
    assert_eq!(sha(&got), sha(&data));
    let served_total = srv.served.load(Ordering::Relaxed);
    // Only the missing part (plus a little unsynced tail) was fetched again.
    assert!(served_total - served_first <= total - done + 4 * 1024 * 1024 + 64 * 1024, "re-downloaded too much");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn server_without_range_support_still_works() {
    let data = random_data(3 * 1024 * 1024 + 7);
    let (url, _srv) = spawn(data.clone(), Mode { no_ranges: true, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    Downloader::new(store.clone(), fast_settings()).unwrap().download_model(&spec(&url, &data)).await.unwrap();
    let got = std::fs::read(store.final_path("test-model", "file.bin")).unwrap();
    assert_eq!(sha(&got), sha(&data));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wrong_checksum_is_rejected() {
    let data = random_data(512 * 1024);
    let (url, _srv) = spawn(data.clone(), Mode::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut s = spec(&url, &data);
    s.files[0].sha256 = "0".repeat(64);
    let r = Downloader::new(store.clone(), fast_settings()).unwrap().download_model(&s).await;
    assert!(matches!(r, Err(Error::Checksum { .. })), "{r:?}");
    assert!(store.get_installed("test-model").unwrap().is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gives_up_only_when_configured() {
    let data = random_data(1024);
    let (url, _srv) = spawn(data.clone(), Mode { status: Some(503), ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let settings = DownloadSettings { give_up_after: Some(3), ..fast_settings() };
    let r = Downloader::new(store, settings).unwrap().download_model(&spec(&url, &data)).await;
    assert!(matches!(r, Err(Error::GaveUp { .. })), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn missing_file_is_fatal_not_endless() {
    let data = random_data(1024);
    let (url, _srv) = spawn(data.clone(), Mode { status: Some(404), ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let r = tokio::time::timeout(
        Duration::from_secs(30),
        Downloader::new(store, fast_settings()).unwrap().download_model(&spec(&url, &data)),
    )
    .await
    .unwrap();
    assert!(matches!(r, Err(Error::Fatal { .. })), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mirror_is_used_when_main_url_fails() {
    let data = random_data(2 * 1024 * 1024);
    let (bad, _b) = spawn(data.clone(), Mode { status: Some(500), ..Default::default() }).await;
    let (good, _g) = spawn(data.clone(), Mode::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut s = spec(&bad, &data);
    s.files[0].mirrors = vec![good];
    tokio::time::timeout(Duration::from_secs(60), Downloader::new(store.clone(), fast_settings()).unwrap().download_model(&s))
        .await
        .unwrap()
        .unwrap();
    assert!(store.get_installed("test-model").unwrap().is_some());
}

async fn installed_store(data: &[u8]) -> (tempfile::TempDir, Store) {
    let (url, _srv) = spawn(data.to_vec(), Mode::default()).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("models")).unwrap();
    Downloader::new(store.clone(), fast_settings()).unwrap().download_model(&spec(&url, data)).await.unwrap();
    (dir, store)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn export_then_import_roundtrip() {
    let data = random_data(2 * 1024 * 1024 + 99);
    let (dir, store) = installed_store(&data).await;
    let zip = dir.path().join("export").join("models.zip");
    let cancel = CancellationToken::new();
    let m = archive::export(&store, &[], &zip, &cancel, |_| {}).unwrap();
    assert_eq!(m.models.len(), 1);
    assert!(zip.is_file());
    assert_eq!(archive::read_manifest(&zip).unwrap().models[0].id, "test-model");

    let other = Store::open(dir.path().join("other")).unwrap();
    let ids = archive::import(&other, &zip, None, false, &cancel, |_| {}).unwrap();
    assert_eq!(ids, vec!["test-model".to_string()]);
    other.verify("test-model", |_, _, _| {}).unwrap();
    assert_eq!(other.get_installed("test-model").unwrap().unwrap().source, "import");

    // Importing again is a no-op unless forced.
    let mut skipped = false;
    let ids = archive::import(&other, &zip, None, false, &cancel, |e| skipped |= matches!(e, archive::ArchiveEvent::Skipped { .. })).unwrap();
    assert!(ids.is_empty() && skipped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tampered_zip_is_rejected_and_leaves_nothing() {
    let data = random_data(1024 * 1024);
    let (dir, store) = installed_store(&data).await;
    let zip = dir.path().join("models.zip");
    archive::export(&store, &[], &zip, &CancellationToken::new(), |_| {}).unwrap();

    // Flip one byte inside the stored model data (find it by content).
    let mut bytes = std::fs::read(&zip).unwrap();
    let needle = &data[1000..1064];
    let at = bytes.windows(needle.len()).position(|w| w == needle).unwrap();
    bytes[at + 10] ^= 0xFF;
    std::fs::write(&zip, &bytes).unwrap();

    let other = Store::open(dir.path().join("other")).unwrap();
    let r = archive::import(&other, &zip, None, false, &CancellationToken::new(), |_| {});
    assert!(r.is_err(), "corrupt import must fail");
    assert!(other.get_installed("test-model").unwrap().is_none());
    assert!(!other.final_path("test-model", "file.bin").exists());
    let leftovers = std::fs::read_dir(other.partial_dir("test-model")).map(|d| d.count()).unwrap_or(0);
    assert_eq!(leftovers, 0, "temp files must be cleaned up");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn import_refuses_zip_that_contradicts_catalog() {
    let data = random_data(256 * 1024);
    let (dir, store) = installed_store(&data).await;
    let zip = dir.path().join("models.zip");
    archive::export(&store, &[], &zip, &CancellationToken::new(), |_| {}).unwrap();
    let mut s = spec("http://unused", &data);
    s.files[0].sha256 = "1".repeat(64);
    let cat = colombo_models::Catalog { models: vec![s] };
    let other = Store::open(dir.path().join("other")).unwrap();
    let r = archive::import(&other, &zip, Some(&cat), false, &CancellationToken::new(), |_| {});
    assert!(matches!(r, Err(Error::Invalid(_))), "{r:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn relocate_moves_models_and_partials() {
    let data = random_data(1024 * 1024);
    let (dir, store) = installed_store(&data).await;
    // Leave a paused download of a second model behind too.
    std::fs::create_dir_all(store.partial_dir("other-model")).unwrap();
    std::fs::write(store.part_path("other-model", "x.bin"), b"partial").unwrap();

    let new_root = dir.path().join("moved");
    let moved = store.relocate(&new_root).unwrap();
    assert!(moved.get_installed("test-model").unwrap().is_some());
    moved.verify("test-model", |_, _, _| {}).unwrap();
    assert!(moved.part_path("other-model", "x.bin").exists());
    assert!(store.get_installed("test-model").unwrap().is_none());
    assert!(!store.final_path("test-model", "file.bin").exists());

    // Can't relocate into itself.
    assert!(moved.relocate(&new_root.join("sub")).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_download_of_same_model_is_refused_while_busy() {
    let data = random_data(2 * 1024 * 1024);
    let (url, _srv) = spawn(data.clone(), Mode { throttle_ms: 20, ..Default::default() }).await;
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let s = spec(&url, &data);
    let dl1 = Downloader::new(store.clone(), fast_settings()).unwrap();
    let c1 = dl1.cancel_token();
    let s1 = s.clone();
    let h = tokio::spawn(async move { dl1.download_model(&s1).await });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let r = Downloader::new(store.clone(), fast_settings()).unwrap().download_model(&s).await;
    assert!(matches!(r, Err(Error::Busy(_))), "{r:?}");
    c1.cancel();
    let _ = h.await;
}
