//! The activity log shown on the Estado screen: what the app is doing, step by step.
//! Also appended to `%LOCALAPPDATA%\Colomboracle\data\logs\colomboracle.log`.

use std::collections::VecDeque;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cpui::Waker;

const KEEP: usize = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    App,
    Extension,
    Transcription,
    Translation,
    Voice,
    Sync,
    Models,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::App => "App",
            Source::Extension => "Extensión",
            Source::Transcription => "Transcripción",
            Source::Translation => "Traducción",
            Source::Voice => "Voz",
            Source::Sync => "Sincronía",
            Source::Models => "Modelos",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Ok,
    Warn,
    Error,
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub time: String,
    pub level: Level,
    pub source: Source,
    pub text: String,
}

#[derive(Clone)]
pub struct Activity {
    inner: Arc<Mutex<VecDeque<Entry>>>,
    waker: Arc<Mutex<Option<Waker>>>,
    file: Option<PathBuf>,
}

pub fn log_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Colomboracle").map(|d| d.data_local_dir().join("logs"))
}

fn now() -> String {
    let t = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    t.format(time::macros::format_description!("[hour]:[minute]:[second]")).unwrap_or_default()
}

impl Activity {
    pub fn new() -> Self {
        let file = log_dir().and_then(|d| std::fs::create_dir_all(&d).ok().map(|()| d.join("colomboracle.log")));
        Self { inner: Default::default(), waker: Default::default(), file }
    }

    pub fn set_waker(&self, w: Waker) {
        *self.waker.lock().unwrap() = Some(w);
    }

    pub fn file(&self) -> Option<PathBuf> {
        self.file.clone()
    }

    pub fn push(&self, level: Level, source: Source, text: impl Into<String>) {
        let e = Entry { time: now(), level, source, text: text.into() };
        if let Some(f) = &self.file {
            if let Ok(mut fh) = OpenOptions::new().create(true).append(true).open(f) {
                let date = time::OffsetDateTime::now_utc().date();
                let _ = writeln!(fh, "{date} {} [{:?}] {}: {}", e.time, e.level, e.source.label(), e.text);
            }
        }
        {
            let mut q = self.inner.lock().unwrap();
            q.push_back(e);
            while q.len() > KEEP {
                q.pop_front();
            }
        }
        if let Some(w) = &*self.waker.lock().unwrap() {
            w.wake();
        }
    }

    pub fn info(&self, s: Source, t: impl Into<String>) {
        self.push(Level::Info, s, t)
    }
    pub fn ok(&self, s: Source, t: impl Into<String>) {
        self.push(Level::Ok, s, t)
    }
    pub fn warn(&self, s: Source, t: impl Into<String>) {
        self.push(Level::Warn, s, t)
    }
    pub fn error(&self, s: Source, t: impl Into<String>) {
        self.push(Level::Error, s, t)
    }

    /// Redraw the UI without adding an entry (job progress changed).
    pub fn wake(&self) {
        if let Some(w) = &*self.waker.lock().unwrap() {
            w.wake();
        }
    }

    pub fn snapshot(&self) -> Vec<Entry> {
        self.inner.lock().unwrap().iter().cloned().collect()
    }

    pub fn clear(&self) {
        self.inner.lock().unwrap().clear();
    }
}
