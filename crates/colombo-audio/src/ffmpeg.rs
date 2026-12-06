//! Finding and running ffmpeg (WAV → MP3).

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::Error;

const EXE: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

/// Look in `extra` folders first (the app's own copy), then on PATH.
pub fn locate(extra: &[PathBuf]) -> Option<PathBuf> {
    for d in extra {
        let p = d.join(EXE);
        if p.is_file() {
            return Some(p);
        }
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|d| d.join(EXE)).find(|p| p.is_file())
}

fn command(ffmpeg: &Path) -> Command {
    let mut c = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // no console window
    }
    c
}

pub fn version(ffmpeg: &Path) -> Option<String> {
    let out = command(ffmpeg).arg("-version").output().ok()?;
    String::from_utf8_lossy(&out.stdout).lines().next().map(|l| l.trim().to_owned())
}

/// Encode any audio ffmpeg understands to mono MP3 (96 kbps, 44.1 kHz): small and
/// plenty for speech, and plays everywhere.
pub fn to_mp3(ffmpeg: &Path, input: &Path, output: &Path) -> Result<(), Error> {
    let out = command(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-nostdin", "-y", "-i"])
        .arg(input)
        .args(["-vn", "-ac", "1", "-ar", "44100", "-c:a", "libmp3lame", "-b:a", "96k", "-f", "mp3"])
        .arg(output)
        .output()
        .map_err(|e| Error::Ffmpeg(format!("could not start {}: {e}", ffmpeg.display())))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(Error::Ffmpeg(err.lines().last().unwrap_or("unknown error").to_owned()));
    }
    Ok(())
}

/// Duration in seconds, read from ffmpeg's own report (no ffprobe needed).
pub fn duration(ffmpeg: &Path, input: &Path) -> Option<f64> {
    let out = command(ffmpeg).args(["-hide_banner", "-nostdin", "-i"]).arg(input).output().ok()?;
    let err = String::from_utf8_lossy(&out.stderr);
    let d = err.split("Duration: ").nth(1)?.split(',').next()?.trim();
    let mut secs = 0.0;
    for p in d.split(':') {
        secs = secs * 60.0 + p.parse::<f64>().ok()?;
    }
    Some(secs)
}
