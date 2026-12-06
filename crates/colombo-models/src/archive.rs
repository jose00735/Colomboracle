//! Export installed models to a `.zip` and import them back.
//!
//! Layout of an export:
//! ```text
//! colomboracle-export.json        manifest: models, file names, sizes, SHA-256
//! models/<model-id>/<file>        stored without compression (model weights don't compress)
//! ```
//! Zip64 is used, so files over 4 GB are fine. Export re-hashes every file while it
//! copies, so a corrupt model is never exported. Import only extracts files the manifest
//! lists, checks names against path traversal, checks every SHA-256 (against the catalog
//! too, when the model is in it), and only then moves the files into place.

use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, BufWriter, Read};
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

use crate::catalog::{Catalog, validate_file_name, validate_id};
use crate::store::{InstalledModel, Store, now_rfc3339};
use crate::{Error, fsutil, io_err};

pub const MANIFEST_NAME: &str = "colomboracle-export.json";
const FORMAT: &str = "colomboracle-models";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub version: u32,
    pub created_at: String,
    pub app_version: String,
    pub models: Vec<InstalledModel>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ArchiveEvent {
    /// Bytes copied for one file.
    File { model: String, file: String, done: u64, total: u64 },
    ModelDone { model: String },
    Skipped { model: String, reason: String },
}

fn entry_name(id: &str, file: &str) -> String {
    format!("models/{id}/{file}")
}

/// Reader wrapper that stops when cancelled.
struct Cancellable<'a, R> {
    inner: R,
    cancel: &'a CancellationToken,
}

impl<R: Read> Read for Cancellable<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        self.inner.read(buf)
    }
}

fn map_cancel(cancel: &CancellationToken, ctx: String) -> impl FnOnce(io::Error) -> Error + '_ {
    move |e| if cancel.is_cancelled() { Error::Cancelled } else { Error::Io(ctx, e) }
}

/// Export `ids` (all installed models if empty) into `out` (a `.zip`). Blocking.
pub fn export(
    store: &Store,
    ids: &[String],
    out: &Path,
    cancel: &CancellationToken,
    mut on: impl FnMut(ArchiveEvent),
) -> Result<Manifest, Error> {
    let installed = store.installed()?;
    let models: Vec<InstalledModel> = if ids.is_empty() {
        installed
    } else {
        ids.iter()
            .map(|id| installed.iter().find(|m| &m.id == id).cloned().ok_or_else(|| Error::UnknownModel(id.clone())))
            .collect::<Result<_, _>>()?
    };
    if models.is_empty() {
        return Err(Error::Invalid("no installed models to export".into()));
    }
    let _guards = models.iter().map(|m| store.lock_model(&m.id)).collect::<Result<Vec<_>, _>>()?;

    let total: u64 = models.iter().flat_map(|m| &m.files).map(|f| f.size).sum();
    let out_dir = out.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(out_dir).map_err(io_err(format!("creating {}", out_dir.display())))?;
    let free = fsutil::free_space(out_dir).map_err(io_err("checking free space"))?;
    if free < total + 16 * 1024 * 1024 {
        return Err(Error::NoSpace { dir: out_dir.display().to_string(), need: total, free });
    }

    let manifest = Manifest {
        format: FORMAT.into(),
        version: FORMAT_VERSION,
        created_at: now_rfc3339(),
        app_version: env!("CARGO_PKG_VERSION").into(),
        models: models.clone(),
    };

    let tmp = out.with_extension("zip.partial");
    let result = (|| -> Result<(), Error> {
        let file = File::create(&tmp).map_err(io_err(format!("creating {}", tmp.display())))?;
        let mut zip = zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, file));
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .large_file(true);
        let zerr = |e: zip::result::ZipError| Error::Invalid(format!("zip: {e}"));

        zip.start_file(MANIFEST_NAME, opts).map_err(zerr)?;
        serde_json::to_writer_pretty(&mut zip, &manifest).map_err(|e| Error::Invalid(e.to_string()))?;

        for m in &models {
            for f in &m.files {
                let src = store.final_path(&m.id, &f.name);
                let r = File::open(&src).map_err(io_err(format!("opening {}", src.display())))?;
                zip.start_file(entry_name(&m.id, &f.name), opts).map_err(zerr)?;
                let (model, file, size) = (m.id.clone(), f.name.clone(), f.size);
                let (n, sha) = fsutil::copy_hashing(Cancellable { inner: r, cancel }, &mut zip, |done| {
                    if done % (64 << 20) < (1 << 20) || done == size {
                        on(ArchiveEvent::File { model: model.clone(), file: file.clone(), done, total: size });
                    }
                })
                .map_err(map_cancel(cancel, format!("exporting {}", src.display())))?;
                if n != f.size || sha != f.sha256 {
                    return Err(Error::Checksum { file: src.display().to_string(), expected: f.sha256.clone(), actual: sha });
                }
            }
            on(ArchiveEvent::ModelDone { model: m.id.clone() });
        }
        let w = zip.finish().map_err(zerr)?;
        let file = w.into_inner().map_err(|e| Error::Io("flushing zip".into(), e.into_error()))?;
        file.sync_all().map_err(io_err("flushing zip"))?;
        Ok(())
    })();
    if let Err(e) = result {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, out).map_err(io_err(format!("writing {}", out.display())))?;
    Ok(manifest)
}

/// Read the manifest of an export without extracting anything.
pub fn read_manifest(zip_path: &Path) -> Result<Manifest, Error> {
    let file = File::open(zip_path).map_err(io_err(format!("opening {}", zip_path.display())))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| Error::Invalid(format!("not a valid zip: {e}")))?;
    manifest_of(&mut zip)
}

fn manifest_of(zip: &mut zip::ZipArchive<File>) -> Result<Manifest, Error> {
    let mut entry = zip
        .by_name(MANIFEST_NAME)
        .map_err(|_| Error::Invalid(format!("not a Colomboracle export (no {MANIFEST_NAME})")))?;
    if entry.size() > 4 * 1024 * 1024 {
        return Err(Error::Invalid("manifest too large".into()));
    }
    let mut text = String::new();
    entry.read_to_string(&mut text).map_err(io_err("reading manifest"))?;
    let m: Manifest = serde_json::from_str(&text).map_err(|e| Error::Invalid(format!("manifest: {e}")))?;
    if m.format != FORMAT || m.version > FORMAT_VERSION {
        return Err(Error::Invalid(format!("unsupported export format {} v{}", m.format, m.version)));
    }
    for model in &m.models {
        validate_id(&model.id)?;
        for f in &model.files {
            validate_file_name(&f.name)?;
            if f.sha256.len() != 64 || !f.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(Error::Invalid(format!("{}/{}: bad sha256", model.id, f.name)));
            }
        }
    }
    Ok(m)
}

/// Removes leftover temp files if an import fails half-way.
struct Cleanup(Vec<PathBuf>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = fs::remove_file(p);
        }
    }
}

/// Import models from an export. Returns the ids that were installed. Blocking.
///
/// Models already installed with identical files are skipped unless `force`.
/// When `catalog` knows a model, every file must match the catalog's SHA-256 too.
pub fn import(
    store: &Store,
    zip_path: &Path,
    catalog: Option<&Catalog>,
    force: bool,
    cancel: &CancellationToken,
    mut on: impl FnMut(ArchiveEvent),
) -> Result<Vec<String>, Error> {
    let file = File::open(zip_path).map_err(io_err(format!("opening {}", zip_path.display())))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| Error::Invalid(format!("not a valid zip: {e}")))?;
    let manifest = manifest_of(&mut zip)?;

    // Check the whole archive before touching the store.
    for m in &manifest.models {
        if let Some(spec) = catalog.and_then(|c| c.get(&m.id)) {
            for f in &m.files {
                let known = spec.files.iter().find(|s| s.name == f.name);
                if known.is_some_and(|s| s.sha256 != f.sha256 || s.size != f.size) {
                    return Err(Error::Invalid(format!(
                        "{}/{} in the zip doesn't match the catalog (different version or tampered)",
                        m.id, f.name
                    )));
                }
            }
        }
        for f in &m.files {
            let e = zip
                .by_name(&entry_name(&m.id, &f.name))
                .map_err(|_| Error::Invalid(format!("zip is missing {}/{}", m.id, f.name)))?;
            if e.size() != f.size {
                return Err(Error::Invalid(format!("{}/{}: size in zip doesn't match manifest", m.id, f.name)));
            }
            if e.enclosed_name().is_none() {
                return Err(Error::Invalid(format!("unsafe path in zip: {}", e.name())));
            }
        }
    }

    let mut imported = Vec::new();
    for m in &manifest.models {
        let _guard = store.lock_model(&m.id)?;
        if !force {
            if let Some(cur) = store.get_installed(&m.id)? {
                let same = cur.files.len() == m.files.len()
                    && m.files.iter().all(|f| cur.files.iter().any(|c| c.name == f.name && c.sha256 == f.sha256));
                if same {
                    on(ArchiveEvent::Skipped { model: m.id.clone(), reason: "already installed".into() });
                    continue;
                }
            }
        }
        let need: u64 = m.files.iter().map(|f| f.size).sum();
        let pdir = store.partial_dir(&m.id);
        fs::create_dir_all(&pdir).map_err(io_err(format!("creating {}", pdir.display())))?;
        let free = fsutil::free_space(&pdir).map_err(io_err("checking free space"))?;
        if free < need + 64 * 1024 * 1024 {
            return Err(Error::NoSpace { dir: pdir.display().to_string(), need, free });
        }

        let mut cleanup = Cleanup(Vec::new());
        for f in &m.files {
            let tmp = pdir.join(format!("{}.import", f.name));
            cleanup.0.push(tmp.clone());
            let entry = zip.by_name(&entry_name(&m.id, &f.name)).map_err(|e| Error::Invalid(format!("zip: {e}")))?;
            let mut w = File::create(&tmp).map_err(io_err(format!("creating {}", tmp.display())))?;
            let (model, name, size) = (m.id.clone(), f.name.clone(), f.size);
            let (n, sha) = fsutil::copy_hashing(Cancellable { inner: entry, cancel }, BufWriter::with_capacity(1 << 20, &mut w), |done| {
                if done % (64 << 20) < (1 << 20) || done == size {
                    on(ArchiveEvent::File { model: model.clone(), file: name.clone(), done, total: size });
                }
            })
            .map_err(map_cancel(cancel, format!("extracting {}/{}", m.id, f.name)))?;
            w.sync_all().map_err(io_err("flushing extracted file"))?;
            if n != f.size || sha != f.sha256 {
                return Err(Error::Checksum { file: format!("{}/{}", m.id, f.name), expected: f.sha256.clone(), actual: sha });
            }
        }
        let dir = store.model_dir(&m.id);
        fs::create_dir_all(&dir).map_err(io_err(format!("creating {}", dir.display())))?;
        for f in &m.files {
            let dst = store.final_path(&m.id, &f.name);
            if dst.exists() {
                fs::remove_file(&dst).map_err(io_err(format!("replacing {}", dst.display())))?;
            }
            fs::rename(pdir.join(format!("{}.import", f.name)), &dst).map_err(io_err(format!("installing {}", dst.display())))?;
        }
        cleanup.0.clear();
        let mut rec = m.clone();
        rec.source = "import".into();
        rec.installed_at = now_rfc3339();
        store.register(rec)?;
        let _ = fs::remove_dir(&pdir);
        on(ArchiveEvent::ModelDone { model: m.id.clone() });
        imported.push(m.id.clone());
    }
    Ok(imported)
}
