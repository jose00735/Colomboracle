use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::Path;

use sha2::{Digest, Sha256};

/// Write `data` at `offset` without moving a shared cursor (safe with several handles).
pub fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    while !data.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(file, data, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(file, data, offset)?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write returned 0"));
        }
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Replace `path` atomically: write a temp file, flush it to disk, rename over.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!(
        "{}.tmp",
        path.extension().and_then(|e| e.to_str()).unwrap_or("")
    ));
    {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)
}

/// Free bytes on the volume holding `dir` (walks up to an existing ancestor).
pub fn free_space(dir: &Path) -> io::Result<u64> {
    let mut p = dir;
    loop {
        if p.exists() {
            return fs4::available_space(p);
        }
        p = p.parent().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing ancestor"))?;
    }
}

/// Stream a file through SHA-256, reporting progress.
pub fn sha256_file(path: &Path, mut progress: impl FnMut(u64)) -> io::Result<String> {
    let mut f = File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done += n as u64;
        progress(done);
    }
    Ok(hex::encode(h.finalize()))
}

/// Copy with SHA-256 computed on the way, so a copy and its check cost one read.
pub fn copy_hashing(mut r: impl Read, mut w: impl Write, mut progress: impl FnMut(u64)) -> io::Result<(u64, String)> {
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        h.update(&buf[..n]);
        w.write_all(&buf[..n])?;
        done += n as u64;
        progress(done);
    }
    Ok((done, hex::encode(h.finalize())))
}

/// Move a file, falling back to copy + verify + delete across volumes.
pub fn move_file(src: &Path, dst: &Path, expected_sha: Option<&str>) -> io::Result<()> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(src, dst) {
        Ok(()) => return Ok(()),
        Err(_) if src.exists() => {} // likely cross-device; fall through to copy
        Err(e) => return Err(e),
    }
    let tmp = dst.with_extension("moving");
    let (_, sha) = {
        let r = File::open(src)?;
        let mut w = File::create(&tmp)?;
        let out = copy_hashing(r, &mut w, |_| {})?;
        w.sync_all()?;
        out
    };
    if let Some(exp) = expected_sha {
        if !sha.eq_ignore_ascii_case(exp) {
            let _ = fs::remove_file(&tmp);
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("copy of {} is corrupt", src.display())));
        }
    }
    fs::rename(&tmp, dst)?;
    fs::remove_file(src)
}
