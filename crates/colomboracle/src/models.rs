//! Background side of the Modelos screen: runs downloads, exports, imports and
//! folder moves on a tokio runtime and wakes the UI when something changes.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use colombo_models::archive::{self, ArchiveEvent};
use colombo_models::download::{self, Downloader, Event};
use colombo_models::{Catalog, Error, ModelSpec, Settings, Store, config};
use cpui::Waker;
use tokio_util::sync::CancellationToken;

pub const CATALOG_TOML: &str = include_str!("../../../models.toml");

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    NotDownloaded,
    Paused { done: u64, total: u64 },
    Starting,
    Downloading { done: u64, total: u64, bps: u64, note: Option<String> },
    Verifying { done: u64, total: u64 },
    Installed { source: String },
    Failed(String),
}

impl Status {
    pub fn is_active(&self) -> bool {
        matches!(self, Status::Starting | Status::Downloading { .. } | Status::Verifying { .. })
    }
}

pub struct Notice {
    pub text: String,
    pub ok: bool,
}

#[derive(Default)]
struct Shared {
    status: HashMap<String, Status>,
    cancels: HashMap<String, CancellationToken>,
    /// Export / import / move in progress, with a human-readable line.
    op: Option<String>,
    op_cancel: Option<CancellationToken>,
    notices: Vec<Notice>,
}

pub struct Models {
    rt: tokio::runtime::Runtime,
    waker: Option<Waker>,
    pub catalog: Catalog,
    pub settings: Settings,
    store: Store,
    shared: Arc<Mutex<Shared>>,
    pending_folder: Arc<Mutex<Option<Store>>>,
}

fn friendly(e: &Error) -> String {
    match e {
        Error::NoSpace { need, free, .. } => format!(
            "No hay espacio suficiente: faltan {} (libres {}).",
            human(need.saturating_sub(*free)),
            human(*free)
        ),
        Error::Busy(_) => "Otra operación está usando este modelo; espera a que termine.".into(),
        Error::Checksum { .. } => "El archivo llegó dañado (la verificación SHA-256 no coincide).".into(),
        Error::Fatal { reason, .. } => format!("No se puede descargar: {reason}"),
        Error::GaveUp { attempts, .. } => format!("Se detuvo tras {attempts} fallos seguidos de red."),
        Error::Cancelled => "Cancelado.".into(),
        other => other.to_string(),
    }
}

pub fn human(b: u64) -> String {
    let b = b as f64;
    if b >= 1024f64.powi(3) {
        format!("{:.2} GB", b / 1024f64.powi(3))
    } else if b >= 1024f64.powi(2) {
        format!("{:.0} MB", b / 1024f64.powi(2))
    } else {
        format!("{:.0} KB", b / 1024.0)
    }
}

impl Models {
    pub fn new() -> Result<Self, Error> {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(|e| Error::Io("starting runtime".into(), e))?;
        let settings = Settings::load(&config::config_path())?;
        let store = Store::open(&settings.models_dir)?;
        let catalog = Catalog::parse(CATALOG_TOML)?;
        let m = Self { rt, waker: None, catalog, settings, store, shared: Default::default(), pending_folder: Default::default() };
        m.refresh();
        Ok(m)
    }

    pub fn set_waker(&mut self, w: Waker) {
        self.waker = Some(w);
    }

    pub fn store_root(&self) -> PathBuf {
        self.store.root().to_path_buf()
    }

    /// Recompute idle statuses from disk (active downloads are left alone).
    pub fn refresh(&self) {
        let installed = self.store.installed().unwrap_or_default();
        let mut sh = self.shared.lock().unwrap();
        for spec in &self.catalog.models {
            if sh.status.get(&spec.id).is_some_and(Status::is_active) {
                continue;
            }
            let st = if let Some(m) = installed.iter().find(|m| m.id == spec.id) {
                Status::Installed { source: m.source.clone() }
            } else {
                let (done, total) = download::partial_progress(&self.store, spec);
                if done > 0 { Status::Paused { done, total } } else { Status::NotDownloaded }
            };
            sh.status.insert(spec.id.clone(), st);
        }
    }

    pub fn status(&self, id: &str) -> Status {
        self.shared.lock().unwrap().status.get(id).cloned().unwrap_or(Status::NotDownloaded)
    }

    pub fn op(&self) -> Option<String> {
        self.shared.lock().unwrap().op.clone()
    }

    pub fn any_active(&self) -> bool {
        let sh = self.shared.lock().unwrap();
        sh.op.is_some() || sh.status.values().any(Status::is_active)
    }

    pub fn take_notices(&self) -> Vec<Notice> {
        std::mem::take(&mut self.shared.lock().unwrap().notices)
    }

    fn wake(waker: &Option<Waker>) {
        if let Some(w) = waker {
            w.wake();
        }
    }

    fn notice(&self, text: impl Into<String>, ok: bool) {
        self.shared.lock().unwrap().notices.push(Notice { text: text.into(), ok });
        Self::wake(&self.waker);
    }

    pub fn download(&self, spec: &ModelSpec) {
        let spec = spec.clone();
        let (shared, waker) = (self.shared.clone(), self.waker.clone());
        let dl = match Downloader::new(self.store.clone(), self.settings.download.clone()) {
            Ok(d) => d,
            Err(e) => return self.notice(friendly(&e), false),
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dl = dl.with_events(tx);
        {
            let mut sh = shared.lock().unwrap();
            sh.cancels.insert(spec.id.clone(), dl.cancel_token());
            sh.status.insert(spec.id.clone(), Status::Starting);
        }
        Self::wake(&waker);

        // Events → status.
        let (sh2, w2, id2) = (shared.clone(), waker.clone(), spec.id.clone());
        self.rt.spawn(async move {
            let mut note: Option<String> = None;
            while let Some(e) = rx.recv().await {
                let st = match e {
                    Event::Progress { done, total, bytes_per_sec, .. } => {
                        if bytes_per_sec > 0 {
                            note = None;
                        }
                        Status::Downloading { done, total, bps: bytes_per_sec, note: note.clone() }
                    }
                    Event::Retrying { wait, reason, failures_in_row, .. } => {
                        note = Some(format!(
                            "Red inestable ({reason}). Reintento #{failures_in_row} en {:.0} s…",
                            wait.as_secs_f64().ceil()
                        ));
                        match sh2.lock().unwrap().status.get(&id2) {
                            Some(Status::Downloading { done, total, .. }) => {
                                Status::Downloading { done: *done, total: *total, bps: 0, note: note.clone() }
                            }
                            _ => continue,
                        }
                    }
                    Event::Verifying { done, total, .. } => Status::Verifying { done, total },
                    _ => continue,
                };
                sh2.lock().unwrap().status.insert(id2.clone(), st);
                Self::wake(&w2);
            }
        });

        let (store, spec2) = (self.store.clone(), spec.clone());
        self.rt.spawn(async move {
            let r = dl.download_model(&spec2).await;
            drop(dl);
            let mut sh = shared.lock().unwrap();
            sh.cancels.remove(&spec2.id);
            let st = match &r {
                Ok(()) => {
                    sh.notices.push(Notice { text: format!("{} instalado.", spec2.name), ok: true });
                    Status::Installed { source: "download".into() }
                }
                Err(Error::Cancelled) => {
                    let (done, total) = download::partial_progress(&store, &spec2);
                    Status::Paused { done, total }
                }
                Err(e) => Status::Failed(friendly(e)),
            };
            sh.status.insert(spec2.id.clone(), st);
            drop(sh);
            Self::wake(&waker);
        });
    }

    pub fn pause(&self, id: &str) {
        if let Some(c) = self.shared.lock().unwrap().cancels.get(id) {
            c.cancel();
        }
    }

    pub fn remove(&self, id: &str) {
        match self.store.remove(id) {
            Ok(()) => {
                self.shared.lock().unwrap().status.insert(id.into(), Status::NotDownloaded);
                self.notice("Modelo eliminado.", true);
            }
            Err(e) => self.notice(friendly(&e), false),
        }
    }

    fn begin_op(&self, text: &str) -> Option<CancellationToken> {
        let mut sh = self.shared.lock().unwrap();
        if sh.op.is_some() {
            return None;
        }
        let c = CancellationToken::new();
        sh.op = Some(text.into());
        sh.op_cancel = Some(c.clone());
        Some(c)
    }

    pub fn cancel_op(&self) {
        if let Some(c) = &self.shared.lock().unwrap().op_cancel {
            c.cancel();
        }
    }

    fn archive_progress(shared: &Arc<Mutex<Shared>>, waker: &Option<Waker>, verb: &str, e: ArchiveEvent) {
        if let ArchiveEvent::File { model, done, total, .. } = e {
            shared.lock().unwrap().op =
                Some(format!("{verb} {model}: {:.0}% de {}", done as f64 * 100.0 / total.max(1) as f64, human(total)));
            Self::wake(waker);
        }
    }

    fn finish_op(shared: &Arc<Mutex<Shared>>, waker: &Option<Waker>, notice: Notice) {
        let mut sh = shared.lock().unwrap();
        sh.op = None;
        sh.op_cancel = None;
        sh.notices.push(notice);
        drop(sh);
        Self::wake(waker);
    }

    pub fn export(&self, out: PathBuf) {
        let Some(cancel) = self.begin_op("Exportando…") else { return };
        let (store, shared, waker) = (self.store.clone(), self.shared.clone(), self.waker.clone());
        self.rt.spawn_blocking(move || {
            let r = archive::export(&store, &[], &out, &cancel, |e| Self::archive_progress(&shared, &waker, "Exportando", e));
            let n = match r {
                Ok(m) => Notice { text: format!("Exportados {} modelos a {}", m.models.len(), out.display()), ok: true },
                Err(e) => Notice { text: format!("No se pudo exportar: {}", friendly(&e)), ok: false },
            };
            Self::finish_op(&shared, &waker, n);
        });
    }

    pub fn import(&self, zip: PathBuf) {
        let Some(cancel) = self.begin_op("Importando…") else { return };
        let (store, shared, waker, catalog) = (self.store.clone(), self.shared.clone(), self.waker.clone(), self.catalog.clone());
        let me_shared = self.shared.clone();
        self.rt.spawn_blocking(move || {
            let r = archive::import(&store, &zip, Some(&catalog), false, &cancel, |e| {
                Self::archive_progress(&shared, &waker, "Importando", e)
            });
            let n = match r {
                Ok(ids) if ids.is_empty() => Notice { text: "Esos modelos ya estaban instalados.".into(), ok: true },
                Ok(ids) => {
                    let mut sh = me_shared.lock().unwrap();
                    for id in &ids {
                        sh.status.insert(id.clone(), Status::Installed { source: "import".into() });
                    }
                    Notice { text: format!("Importados: {}", ids.join(", ")), ok: true }
                }
                Err(e) => Notice { text: format!("No se pudo importar: {}", friendly(&e)), ok: false },
            };
            Self::finish_op(&shared, &waker, n);
        });
    }

    /// Change the models folder, optionally moving what's there. Runs in the background;
    /// the new folder takes effect when it finishes (call [`Models::poll_folder_change`]).
    pub fn change_folder(&mut self, new_dir: PathBuf, move_files: bool) {
        if self.shared.lock().unwrap().status.values().any(Status::is_active) {
            return self.notice("Pausa las descargas antes de cambiar la carpeta.", false);
        }
        if !move_files {
            match Store::open(&new_dir) {
                Ok(s) => self.apply_folder(s),
                Err(e) => self.notice(friendly(&e), false),
            }
            return;
        }
        let Some(_cancel) = self.begin_op("Moviendo modelos…") else { return };
        let (store, shared, waker) = (self.store.clone(), self.shared.clone(), self.waker.clone());
        let pending = self.pending_folder.clone();
        self.rt.spawn_blocking(move || {
            let r = store.relocate(&new_dir);
            let n = match r {
                Ok(s) => {
                    *pending.lock().unwrap() = Some(s);
                    Notice { text: format!("Modelos movidos a {}", new_dir.display()), ok: true }
                }
                Err(e) => Notice { text: format!("No se pudieron mover: {}", friendly(&e)), ok: false },
            };
            Self::finish_op(&shared, &waker, n);
        });
    }

    pub fn poll_folder_change(&mut self) {
        let next = self.pending_folder.lock().unwrap().take();
        if let Some(s) = next {
            self.apply_folder(s);
        }
    }

    fn apply_folder(&mut self, s: Store) {
        self.settings.models_dir = s.root().to_path_buf();
        if let Err(e) = self.settings.save(&config::config_path()) {
            self.notice(format!("No se pudo guardar la configuración: {}", friendly(&e)), false);
        }
        self.store = s;
        self.shared.lock().unwrap().status.clear();
        self.refresh();
    }
}
