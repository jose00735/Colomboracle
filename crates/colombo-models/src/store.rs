//! On-disk layout of the models folder and the registry of installed models.
//!
//! ```text
//! <models_dir>/
//!   installed.json                 registry of complete, verified models
//!   .store.lock                    shared by every operation, exclusive for relocation
//!   <model-id>/<file>              finished files
//!   .partial/<model-id>/<file>.part        data being downloaded / imported
//!   .partial/<model-id>/<file>.part.json   resume state (see download.rs)
//!   .partial/<model-id>.lock               one operation per model at a time
//! ```

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use crate::catalog::{validate_file_name, validate_id};
use crate::{Error, fsutil, io_err};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct InstalledModel {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub license: String,
    pub files: Vec<InstalledFile>,
    /// "download" or "import".
    pub source: String,
    pub installed_at: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Registry {
    #[serde(default)]
    models: BTreeMap<String, InstalledModel>,
}

/// A handle on a models folder.
#[derive(Debug, Clone)]
pub struct Store {
    root: PathBuf,
}

/// Held while an operation uses a model; released on drop.
#[derive(Debug)]
pub struct Guard {
    _store: File,
    _model: Option<File>,
}

fn try_lock(file: &File, exclusive: bool, what: &Path) -> Result<(), Error> {
    let r = if exclusive { file.try_lock() } else { file.try_lock_shared() };
    match r {
        Ok(()) => Ok(()),
        Err(std::fs::TryLockError::WouldBlock) => Err(Error::Busy(what.display().to_string())),
        Err(std::fs::TryLockError::Error(e)) => Err(Error::Io(format!("locking {}", what.display()), e)),
    }
}

fn open_lock_file(path: &Path) -> Result<File, Error> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .map_err(io_err(format!("opening {}", path.display())))
}

pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_default()
}

impl Store {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, Error> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(io_err(format!("creating {}", root.display())))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn model_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    pub fn final_path(&self, id: &str, file: &str) -> PathBuf {
        self.root.join(id).join(file)
    }

    pub fn partial_dir(&self, id: &str) -> PathBuf {
        self.root.join(".partial").join(id)
    }

    pub fn part_path(&self, id: &str, file: &str) -> PathBuf {
        self.partial_dir(id).join(format!("{file}.part"))
    }

    pub fn state_path(&self, id: &str, file: &str) -> PathBuf {
        self.partial_dir(id).join(format!("{file}.part.json"))
    }

    /// Lock the store (shared) and one model (exclusive) for a download/import/export.
    pub fn lock_model(&self, id: &str) -> Result<Guard, Error> {
        validate_id(id)?;
        let store_lock = self.root.join(".store.lock");
        let s = open_lock_file(&store_lock)?;
        try_lock(&s, false, &self.root)?;
        let model_lock = self.root.join(".partial").join(format!("{id}.lock"));
        let m = open_lock_file(&model_lock)?;
        try_lock(&m, true, &model_lock)?;
        Ok(Guard { _store: s, _model: Some(m) })
    }

    /// Lock the whole store exclusively (nothing else may run), for relocation.
    pub fn lock_all(&self) -> Result<Guard, Error> {
        let store_lock = self.root.join(".store.lock");
        let s = open_lock_file(&store_lock)?;
        try_lock(&s, true, &self.root)?;
        Ok(Guard { _store: s, _model: None })
    }

    fn registry_path(&self) -> PathBuf {
        self.root.join("installed.json")
    }

    fn read_registry(&self) -> Result<Registry, Error> {
        match fs::read(self.registry_path()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| Error::Invalid(format!("installed.json: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Registry::default()),
            Err(e) => Err(Error::Io("reading installed.json".into(), e)),
        }
    }

    /// Read-modify-write the registry under its own short lock (other processes may also write).
    fn update_registry(&self, f: impl FnOnce(&mut Registry)) -> Result<(), Error> {
        let lock_path = self.root.join("installed.json.lock");
        let lock = open_lock_file(&lock_path)?;
        lock.lock().map_err(io_err("locking installed.json"))?;
        let mut reg = self.read_registry()?;
        f(&mut reg);
        let bytes = serde_json::to_vec_pretty(&reg).map_err(|e| Error::Invalid(e.to_string()))?;
        fsutil::atomic_write(&self.registry_path(), &bytes).map_err(io_err("writing installed.json"))
    }

    pub fn installed(&self) -> Result<Vec<InstalledModel>, Error> {
        Ok(self.read_registry()?.models.into_values().collect())
    }

    pub fn get_installed(&self, id: &str) -> Result<Option<InstalledModel>, Error> {
        Ok(self.read_registry()?.models.remove(id))
    }

    pub fn register(&self, model: InstalledModel) -> Result<(), Error> {
        validate_id(&model.id)?;
        for f in &model.files {
            validate_file_name(&f.name)?;
        }
        self.update_registry(|r| {
            r.models.insert(model.id.clone(), model);
        })
    }

    /// Remove a model's files, partials and registry entry.
    pub fn remove(&self, id: &str) -> Result<(), Error> {
        let _g = self.lock_model(id)?;
        self.update_registry(|r| {
            r.models.remove(id);
        })?;
        for dir in [self.model_dir(id), self.partial_dir(id)] {
            if dir.exists() {
                fs::remove_dir_all(&dir).map_err(io_err(format!("removing {}", dir.display())))?;
            }
        }
        Ok(())
    }

    /// Re-hash an installed model's files against the registry.
    pub fn verify(&self, id: &str, mut progress: impl FnMut(&str, u64, u64)) -> Result<(), Error> {
        let m = self.get_installed(id)?.ok_or_else(|| Error::UnknownModel(id.into()))?;
        for f in &m.files {
            let p = self.final_path(id, &f.name);
            let sha = fsutil::sha256_file(&p, |d| progress(&f.name, d, f.size))
                .map_err(io_err(format!("reading {}", p.display())))?;
            if sha != f.sha256 {
                return Err(Error::Checksum { file: p.display().to_string(), expected: f.sha256.clone(), actual: sha });
            }
        }
        Ok(())
    }

    /// Total bytes in this store (finished + partial files).
    pub fn disk_usage(&self) -> u64 {
        fn walk(p: &Path) -> u64 {
            let Ok(rd) = fs::read_dir(p) else { return 0 };
            rd.flatten()
                .map(|e| match e.file_type() {
                    Ok(t) if t.is_dir() => walk(&e.path()),
                    Ok(_) => e.metadata().map(|m| m.len()).unwrap_or(0),
                    Err(_) => 0,
                })
                .sum()
        }
        walk(&self.root)
    }

    /// Move everything (finished models, partial downloads, registry) into `new_root`.
    ///
    /// Same volume: instant renames. Different volume: copy, verify the SHA-256 of
    /// finished files, then delete the original. Fails with [`Error::Busy`] while any
    /// download/import/export is running. Models already in `new_root` are kept; if the
    /// same model exists in both, the destination's copy wins and the source copy is left.
    pub fn relocate(&self, new_root: &Path) -> Result<Store, Error> {
        let new_root = std::path::absolute(new_root).map_err(io_err("resolving new folder"))?;
        let old_root = std::path::absolute(&self.root).map_err(io_err("resolving folder"))?;
        if new_root == old_root {
            return Store::open(new_root);
        }
        if new_root.starts_with(&old_root) || old_root.starts_with(&new_root) {
            return Err(Error::Invalid("the new folder can't be inside the old one, or the other way round".into()));
        }
        let _g = self.lock_all()?;
        let dest = Store::open(&new_root)?;
        let _dg = dest.lock_all()?;

        let need = self.disk_usage();
        let free = fsutil::free_space(&new_root).map_err(io_err("checking free space"))?;
        // Same volume needs no extra space; we can't tell cheaply, so try and only
        // enforce the check if the first rename turns out to be a copy.
        let reg = self.read_registry()?;
        let dest_reg = dest.read_registry()?;
        let mut moved = Vec::new();
        for (id, m) in &reg.models {
            if dest_reg.models.contains_key(id) {
                continue;
            }
            let src_dir = self.model_dir(id);
            let dst_dir = dest.model_dir(id);
            if fs::rename(&src_dir, &dst_dir).is_err() {
                if free < need {
                    return Err(Error::NoSpace { dir: new_root.display().to_string(), need, free });
                }
                for f in &m.files {
                    fsutil::move_file(&src_dir.join(&f.name), &dst_dir.join(&f.name), Some(&f.sha256))
                        .map_err(io_err(format!("moving {id}/{}", f.name)))?;
                }
                let _ = fs::remove_dir(&src_dir);
            }
            moved.push(m.clone());
        }
        // Partial downloads: move whole per-model folders (they're resumable either way).
        let partial_root = self.root.join(".partial");
        if let Ok(rd) = fs::read_dir(&partial_root) {
            for e in rd.flatten() {
                if !e.path().is_dir() {
                    continue;
                }
                let dst = new_root.join(".partial").join(e.file_name());
                if dst.exists() {
                    continue;
                }
                fs::create_dir_all(dst.parent().unwrap()).map_err(io_err("creating .partial"))?;
                if fs::rename(e.path(), &dst).is_err() {
                    fs::create_dir_all(&dst).map_err(io_err("creating partial dir"))?;
                    for f in fs::read_dir(e.path()).map_err(io_err("reading partial dir"))?.flatten() {
                        fsutil::move_file(&f.path(), &dst.join(f.file_name()), None)
                            .map_err(io_err(format!("moving {}", f.path().display())))?;
                    }
                    let _ = fs::remove_dir(e.path());
                }
            }
        }
        dest.update_registry(|r| {
            for m in moved.iter().cloned() {
                r.models.entry(m.id.clone()).or_insert(m);
            }
        })?;
        self.update_registry(|r| {
            for m in &moved {
                r.models.remove(&m.id);
            }
        })?;
        Ok(dest)
    }
}
