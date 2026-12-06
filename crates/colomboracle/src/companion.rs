//! The local server the Chrome extension talks to (127.0.0.1 only), the dub jobs it
//! starts, and their step-by-step state for the Estado screen.
//!
//! Every request must carry `Authorization: Bearer <pairing code>`; requests from a
//! browser page (any `Origin` other than this extension) are refused.
//!
//! Pipeline today: the English transcript comes from MyLearn's own captions (3Play),
//! which is real and done here. Translation and voice need the inference engines
//! (milestone M2); until then a job stops after the transcript and says so.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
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
    /// queued | working | ready | error (what the extension expects)
    pub state: String,
    pub stage: String,
    pub progress: f32,
    pub error: Option<String>,
    pub track: Option<String>,
    #[serde(skip)]
    pub steps: [StepState; 5],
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
}

#[derive(Clone)]
pub struct Companion(pub Arc<Inner>);

#[derive(Debug, Deserialize)]
struct Caption {
    lang: Option<String>,
    label: Option<String>,
    src: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Media {
    media_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    duration: f64,
    #[serde(default)]
    captions: Vec<Caption>,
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
    directories::ProjectDirs::from("", "", "Colomboracle")
        .map(|d| d.data_local_dir().join("cache"))
        .unwrap_or_else(|| PathBuf::from("cache"))
}

fn safe(id: &str) -> String {
    id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

impl Companion {
    pub fn new(log: Activity, token: String) -> Self {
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
        }))
    }

    pub fn start(&self, rt: &tokio::runtime::Handle, port: u16) {
        let me = self.clone();
        rt.spawn(async move {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            match tokio::net::TcpListener::bind(addr).await {
                Ok(l) => {
                    *me.0.server.lock().unwrap() = ServerStatus::Listening(port);
                    me.0.log.ok(Source::App, format!("Servidor local escuchando en 127.0.0.1:{port}; esperando a la extensión."));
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
        if version.is_some() {
            ext.version = version.clone();
        }
        drop(ext);
        if fresh {
            self.0.log.ok(Source::Extension, format!("Extensión conectada (v{}).", version.as_deref().unwrap_or("?")));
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
        let title = if media.title.is_empty() { media.name.clone() } else { media.title.clone() };
        self.update(&id, |j| {
            j.steps[0] = StepState::Done;
            j.steps[1] = StepState::Running;
            j.state = "working".into();
            j.stage = "Transcribiendo".into();
            j.progress = 0.05;
        });

        // 1. Transcript from MyLearn's English captions.
        let en = media.captions.iter().find(|c| c.lang.as_deref().is_some_and(|l| l.to_ascii_lowercase().starts_with("en")));
        let Some(en) = en else {
            log.warn(Source::Transcription, format!("«{title}» no trae subtítulos en inglés. Hace falta Whisper, que llega con el motor (M2)."));
            return self.stop(&id, 1, "Este video no trae subtítulos en inglés y Whisper aún no está conectado (M2).");
        };
        log.info(Source::Transcription, format!("Descargando subtítulos en inglés ({}) de «{title}»…", en.label.as_deref().unwrap_or("English")));
        let vtt = match self.fetch_text(&en.src).await {
            Ok(t) => t,
            Err(e) => {
                log.error(Source::Transcription, format!("No pude descargar los subtítulos: {e}"));
                return self.stop_failed(&id, 1, &format!("No se pudieron descargar los subtítulos: {e}"));
            }
        };
        if !vtt.trim_start_matches('\u{feff}').trim_start().starts_with("WEBVTT") {
            let peek: String = vtt.chars().take(80).collect();
            log.error(Source::Transcription, format!("Lo que llegó no son subtítulos WebVTT: {peek}"));
            return self.stop_failed(&id, 1, "El servidor de subtítulos no devolvió un archivo válido (¿enlace vencido?). Recarga la página e inténtalo otra vez.");
        }
        let cues = parse_vtt(&vtt);
        if cues.is_empty() {
            log.error(Source::Transcription, "Los subtítulos en inglés están vacíos.");
            return self.stop_failed(&id, 1, "Los subtítulos en inglés están vacíos.");
        }
        let words: usize = cues.iter().map(|c| c.text.split_whitespace().count()).sum();
        let dir = self.0.cache.join(safe(&media.media_id));
        let saved = std::fs::create_dir_all(&dir)
            .and_then(|()| std::fs::write(dir.join("captions_en.vtt"), &vtt))
            .and_then(|()| std::fs::write(dir.join("segments_en.json"), serde_json::to_vec_pretty(&cues).unwrap_or_default()));
        if let Err(e) = saved {
            log.warn(Source::App, format!("No pude guardar la transcripción en caché: {e}"));
        }
        let mins = media.duration / 60.0;
        log.ok(
            Source::Transcription,
            format!("Transcripción lista: {} segmentos, {words} palabras, {mins:.1} min (subtítulos humanos de MyLearn).", cues.len()),
        );
        self.update(&id, |j| {
            j.steps[1] = StepState::Done;
            j.steps[2] = StepState::Running;
            j.stage = "Traduciendo".into();
            j.progress = 0.25;
        });

        // 2. Translation and 3. voice: engines not wired yet (M2).
        log.warn(
            Source::Translation,
            "El motor de traducción (Qwen3 14B / Gemma 3 12B con llama.cpp Vulkan) todavía no está conectado (M2). El doblaje se detiene aquí; la transcripción quedó guardada.",
        );
        self.stop(&id, 2, "Falta el motor de traducción y voz (M2). La transcripción quedó guardada.");
    }

    async fn fetch_text(&self, url: &str) -> Result<String, String> {
        let url = url.replacen("http://", "https://", 1);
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
    let title = if media.title.is_empty() { media.name.clone() } else { media.title.clone() };
    c.0.log.info(Source::Extension, format!("Mensaje de la extensión: doblar «{title}» ({}).", media.media_id));
    {
        let jobs = c.0.jobs.lock().unwrap();
        if let Some(j) = jobs.iter().rev().find(|j| j.media_id == media.media_id && j.state != "error") {
            c.0.log.info(Source::App, "Ese video ya tiene un doblaje en curso o listo; reutilizándolo.");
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
        "started" => log.info(Source::Sync, format!("Reproducción en español iniciada para {}.", e.media_id)),
        "synced" => {
            log.ok(Source::Sync, format!("Doblaje sincronizado con el video{drift}."));
            if let Some(j) = c.0.jobs.lock().unwrap().iter_mut().rev().find(|j| j.media_id == e.media_id) {
                j.steps[4] = StepState::Done;
            }
        }
        "resync" => log.info(Source::Sync, format!("Resincronizado tras un salto{drift}.")),
        "stopped" => log.info(Source::Sync, "Doblaje detenido; el audio original volvió a su volumen."),
        "error" => log.warn(Source::Sync, format!("Problema de reproducción: {}", e.detail.unwrap_or_default())),
        other => log.info(Source::Extension, format!("Evento «{other}»{drift}")),
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Serialize, PartialEq)]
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
