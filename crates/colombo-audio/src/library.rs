//! The audio library on disk.
//!
//! ```text
//! <root>/library.json                        index: media id → entry
//! <root>/<Course>/<Course - Module - Video>.mp3
//! ```
//! Export zip: `colomboracle-audios.json` (manifest) + the same `<Course>/<file>.mp3` paths.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, VideoMeta, ffmpeg, io_err, now_rfc3339, safe_file_name, tag};

pub const MANIFEST: &str = "colomboracle-audios.json";
const FORMAT: &str = "colomboracle-audios";

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    /// Produced by the dubbing pipeline.
    Dub,
    /// An MP3 the user assigned from the extension options.
    Manual,
    /// Came from another PC's export.
    Import,
}

impl Source {
    pub fn label(self) -> &'static str {
        match self {
            Source::Dub => "Doblaje",
            Source::Manual => "Manual",
            Source::Import => "Importado",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    #[serde(flatten)]
    pub meta: VideoMeta,
    /// Relative to the library root, `/`-separated.
    pub file: String,
    pub size: u64,
    pub sha256: String,
    pub source: Source,
    pub created_at: String,
    #[serde(default)]
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, Entry>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    format: String,
    version: u32,
    created_at: String,
    course: Option<String>,
    entries: Vec<Entry>,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ImportReport {
    pub added: Vec<String>,
    pub replaced: Vec<String>,
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Library {
    root: PathBuf,
}

/// `%LOCALAPPDATA%\Colomboracle\dataudios`, or `COLOMBORACLE_AUDIOS` if set.
pub fn default_root() -> PathBuf {
    if let Some(p) = std::env::var_os("COLOMBORACLE_AUDIOS") {
        return PathBuf::from(p);
    }
    directories::ProjectDirs::from("", "", "Colomboracle")
        .map(|d| d.data_local_dir().join("audios"))
        .unwrap_or_else(|| PathBuf::from("audios"))
}

fn sha256_file(p: &Path) -> io::Result<(u64, String)> {
    let mut f = File::open(p)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut n = 0u64;
    loop {
        let k = f.read(&mut buf)?;
        if k == 0 {
            break;
        }
        h.update(&buf[..k]);
        n += k as u64;
    }
    Ok((n, hex::encode(h.finalize())))
}

/// MP3 files start with an ID3 tag or an MPEG audio frame sync.
pub fn looks_like_mp3(head: &[u8]) -> bool {
    head.starts_with(b"ID3") || (head.len() >= 2 && head[0] == 0xFF && (head[1] & 0xE0) == 0xE0)
}

impl Library {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, Error> {
        let root = root.into();
        fs::create_dir_all(&root).map_err(io_err(format!("creating {}", root.display())))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("library.json")
    }

    fn read_index(&self) -> Result<Index, Error> {
        match fs::read(self.index_path()) {
            Ok(b) => serde_json::from_slice(&b).map_err(|e| Error::Invalid(format!("library.json: {e}"))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Index { version: 1, ..Default::default() }),
            Err(e) => Err(Error::Io("reading library.json".into(), e)),
        }
    }

    /// Read-modify-write the index under a lock (the app's server and UI both write).
    fn update_index<T>(&self, f: impl FnOnce(&mut Index) -> T) -> Result<T, Error> {
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join("library.json.lock"))
            .map_err(io_err("opening library lock"))?;
        lock.lock().map_err(io_err("locking library"))?;
        let mut idx = self.read_index()?;
        idx.version = 1;
        let out = f(&mut idx);
        let bytes = serde_json::to_vec_pretty(&idx).map_err(|e| Error::Invalid(e.to_string()))?;
        let tmp = self.root.join("library.json.tmp");
        {
            let mut fh = File::create(&tmp).map_err(io_err("writing library.json"))?;
            fh.write_all(&bytes).map_err(io_err("writing library.json"))?;
            fh.sync_all().map_err(io_err("writing library.json"))?;
        }
        fs::rename(&tmp, self.index_path()).map_err(io_err("writing library.json"))?;
        Ok(out)
    }

    pub fn list(&self) -> Result<Vec<Entry>, Error> {
        let mut v: Vec<Entry> = self.read_index()?.entries.into_values().collect();
        v.sort_by(|a, b| (&a.meta.course, &a.meta.module, &a.meta.video).cmp(&(&b.meta.course, &b.meta.module, &b.meta.video)));
        Ok(v)
    }

    pub fn courses(&self) -> Result<Vec<String>, Error> {
        let mut c: Vec<String> = self.list()?.into_iter().map(|e| e.meta.course_or_default()).collect();
        c.dedup();
        Ok(c)
    }

    /// The audio for a video, if it exists on disk.
    pub fn get(&self, media_id: &str) -> Result<Option<(Entry, PathBuf)>, Error> {
        Ok(self.read_index()?.entries.remove(media_id).map(|e| {
            let p = self.abs(&e.file);
            (e, p)
        }).filter(|(_, p)| p.is_file()))
    }

    fn abs(&self, rel: &str) -> PathBuf {
        rel.split('/').fold(self.root.clone(), |p, part| p.join(part))
    }

    /// Pick `<Course>/<Course - Module - Video>.mp3`, adding " (2)" etc. if another video
    /// already uses that name.
    fn target_rel(&self, idx: &Index, meta: &VideoMeta) -> String {
        let folder = safe_file_name(&meta.course_or_default());
        let stem = safe_file_name(&meta.display_name());
        for n in 1.. {
            let name = if n == 1 { format!("{stem}.mp3") } else { format!("{stem} ({n}).mp3") };
            let rel = format!("{folder}/{name}");
            let taken = idx.entries.values().any(|e| e.file.eq_ignore_ascii_case(&rel) && e.meta.media_id != meta.media_id);
            if !taken {
                return rel;
            }
        }
        unreachable!()
    }

    /// Move a finished, tagged MP3 into place and index it (replacing any older audio).
    fn install(&self, meta: &VideoMeta, mp3_tmp: &Path, source: Source, duration: Option<f64>, retag: bool) -> Result<Entry, Error> {
        if retag {
            tag::write(mp3_tmp, meta)?;
        }
        let (size, sha) = sha256_file(mp3_tmp).map_err(io_err("hashing audio"))?;
        self.update_index(|idx| -> Result<Entry, Error> {
            let rel = self.target_rel(idx, meta);
            let dst = self.abs(&rel);
            if let Some(dir) = dst.parent() {
                fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
            }
            if let Some(old) = idx.entries.get(&meta.media_id) {
                let old_path = self.abs(&old.file);
                if old_path != dst {
                    let _ = fs::remove_file(old_path);
                }
            }
            if dst.exists() {
                fs::remove_file(&dst).map_err(io_err(format!("replacing {}", dst.display())))?;
            }
            fs::rename(mp3_tmp, &dst).map_err(io_err(format!("saving {}", dst.display())))?;
            let entry = Entry {
                meta: meta.clone(),
                file: rel,
                size,
                sha256: sha,
                source,
                created_at: now_rfc3339(),
                duration_secs: duration,
            };
            idx.entries.insert(meta.media_id.clone(), entry.clone());
            Ok(entry)
        })?
    }

    fn tmp_path(&self, ext: &str) -> PathBuf {
        let n: u64 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
        self.root.join(format!(".incoming-{n}.{ext}"))
    }

    /// Store an MP3 given by the user for a video (tagged automatically).
    pub fn add_mp3_bytes(&self, meta: &VideoMeta, bytes: &[u8], source: Source) -> Result<Entry, Error> {
        if meta.media_id.trim().is_empty() {
            return Err(Error::Invalid("missing media id".into()));
        }
        if !looks_like_mp3(&bytes[..bytes.len().min(4)]) {
            return Err(Error::Invalid("the file is not an MP3".into()));
        }
        let tmp = self.tmp_path("mp3");
        fs::write(&tmp, bytes).map_err(io_err("writing audio"))?;
        let r = self.install(meta, &tmp, source, None, true);
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r
    }

    /// Transcode a finished dub (WAV or anything ffmpeg reads) to MP3 and store it.
    pub fn add_with_ffmpeg(&self, ffmpeg_exe: &Path, meta: &VideoMeta, input: &Path, source: Source) -> Result<Entry, Error> {
        let tmp = self.tmp_path("mp3");
        let r = ffmpeg::to_mp3(ffmpeg_exe, input, &tmp)
            .and_then(|()| self.install(meta, &tmp, source, ffmpeg::duration(ffmpeg_exe, &tmp), true));
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        r
    }

    /// If this video's audio was stored under different names (e.g. before the course and
    /// module were known), rename and re-tag it. Returns the new entry if anything changed.
    pub fn relabel(&self, meta: &VideoMeta) -> Result<Option<Entry>, Error> {
        let Some((old, path)) = self.get(&meta.media_id)? else { return Ok(None) };
        let same = |a: &str, b: &str| a.trim() == b.trim();
        if same(&old.meta.course, &meta.course) && same(&old.meta.module, &meta.module) && same(&old.meta.video, &meta.video) {
            return Ok(None);
        }
        let tmp = self.tmp_path("mp3");
        fs::copy(&path, &tmp).map_err(io_err("copying audio"))?;
        let mut m = meta.clone();
        if m.page_url.is_empty() {
            m.page_url = old.meta.page_url.clone();
        }
        let r = self.install(&m, &tmp, old.source, old.duration_secs, true);
        if r.is_err() {
            let _ = fs::remove_file(&tmp);
        } else if let Some(dir) = path.parent() {
            let _ = fs::remove_dir(dir); // the old course folder, only if now empty
        }
        r.map(Some)
    }

    pub fn remove(&self, media_id: &str) -> Result<bool, Error> {
        let removed = self.update_index(|idx| idx.entries.remove(media_id))?;
        if let Some(e) = &removed {
            let p = self.abs(&e.file);
            let _ = fs::remove_file(&p);
            if let Some(dir) = p.parent() {
                let _ = fs::remove_dir(dir); // only if empty
            }
        }
        Ok(removed.is_some())
    }

    /// Export all audios, or only one course's, into a zip. Returns how many were written.
    pub fn export(&self, out: &Path, course: Option<&str>, mut progress: impl FnMut(usize, usize)) -> Result<usize, Error> {
        let entries: Vec<Entry> = self
            .list()?
            .into_iter()
            .filter(|e| course.is_none_or(|c| e.meta.course_or_default() == c))
            .filter(|e| self.abs(&e.file).is_file())
            .collect();
        if entries.is_empty() {
            return Err(Error::Invalid("no audios to export".into()));
        }
        let manifest = Manifest {
            format: FORMAT.into(),
            version: 1,
            created_at: now_rfc3339(),
            course: course.map(str::to_owned),
            entries: entries.clone(),
        };
        if let Some(dir) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
        }
        let tmp = out.with_extension("zip.partial");
        let result = (|| -> Result<(), Error> {
            let f = File::create(&tmp).map_err(io_err(format!("creating {}", tmp.display())))?;
            let mut zip = zip::ZipWriter::new(io::BufWriter::new(f));
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored).large_file(true);
            let zerr = |e: zip::result::ZipError| Error::Invalid(format!("zip: {e}"));
            zip.start_file(MANIFEST, opts).map_err(zerr)?;
            serde_json::to_writer_pretty(&mut zip, &manifest).map_err(|e| Error::Invalid(e.to_string()))?;
            for (i, e) in entries.iter().enumerate() {
                zip.start_file(e.file.as_str(), opts).map_err(zerr)?;
                let mut src = File::open(self.abs(&e.file)).map_err(io_err(format!("reading {}", e.file)))?;
                io::copy(&mut src, &mut zip).map_err(io_err(format!("exporting {}", e.file)))?;
                progress(i + 1, entries.len());
            }
            let w = zip.finish().map_err(zerr)?;
            w.into_inner().map_err(|e| Error::Io("flushing zip".into(), e.into_error()))?.sync_all().map_err(io_err("flushing zip"))?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
        fs::rename(&tmp, out).map_err(io_err(format!("writing {}", out.display())))?;
        Ok(entries.len())
    }

    /// Import an export zip. Same video + same content is skipped; same video with a
    /// different audio is replaced only if `replace` is true.
    pub fn import(&self, zip_path: &Path, replace: bool, mut progress: impl FnMut(usize, usize)) -> Result<ImportReport, Error> {
        let f = File::open(zip_path).map_err(io_err(format!("opening {}", zip_path.display())))?;
        let mut zip = zip::ZipArchive::new(f).map_err(|e| Error::Invalid(format!("not a valid zip: {e}")))?;
        let manifest: Manifest = {
            let mut m = zip.by_name(MANIFEST).map_err(|_| Error::Invalid("not a Colomboracle audio export".into()))?;
            if m.size() > 16 * 1024 * 1024 {
                return Err(Error::Invalid("manifest too large".into()));
            }
            let mut s = String::new();
            m.read_to_string(&mut s).map_err(io_err("reading manifest"))?;
            serde_json::from_str(&s).map_err(|e| Error::Invalid(format!("manifest: {e}")))?
        };
        if manifest.format != FORMAT || manifest.version > 1 {
            return Err(Error::Invalid("unsupported audio export format".into()));
        }
        let current = self.read_index()?;
        let mut report = ImportReport::default();
        let total = manifest.entries.len();
        for (i, e) in manifest.entries.into_iter().enumerate() {
            progress(i + 1, total);
            let name = e.meta.display_name();
            if let Some(cur) = current.entries.get(&e.meta.media_id) {
                if cur.sha256 == e.sha256 || !replace {
                    report.skipped.push(name);
                    continue;
                }
            }
            // Only extract the file the manifest names, and only if its path is safe.
            let mut zf = zip.by_name(&e.file).map_err(|_| Error::Invalid(format!("zip is missing {}", e.file)))?;
            if zf.enclosed_name().is_none() || !e.file.ends_with(".mp3") {
                return Err(Error::Invalid(format!("unsafe path in zip: {}", e.file)));
            }
            let tmp = self.tmp_path("mp3");
            let mut h = Sha256::new();
            {
                let mut out = File::create(&tmp).map_err(io_err("extracting audio"))?;
                let mut buf = vec![0u8; 1 << 16];
                loop {
                    let k = zf.read(&mut buf).map_err(io_err("extracting audio"))?;
                    if k == 0 {
                        break;
                    }
                    h.update(&buf[..k]);
                    out.write_all(&buf[..k]).map_err(io_err("extracting audio"))?;
                }
            }
            if hex::encode(h.finalize()) != e.sha256 {
                let _ = fs::remove_file(&tmp);
                return Err(Error::Checksum(e.file.clone()));
            }
            let replaced = current.entries.contains_key(&e.meta.media_id);
            // Already tagged by the exporting PC; keep the bytes (and hash) identical.
            let r = self.install(&e.meta, &tmp, Source::Import, e.duration_secs, false);
            if r.is_err() {
                let _ = fs::remove_file(&tmp);
            }
            r?;
            if replaced { report.replaced.push(name) } else { report.added.push(name) }
        }
        Ok(report)
    }

    /// Media id stored inside an MP3's tags (for files moved around by hand).
    pub fn media_id_in(path: &Path) -> Option<String> {
        tag::read_media_id(path)
    }
}
