//! ffmpeg: either on PATH, or the pinned build downloaded through the model manager
//! (`ffmpeg-9.1` in models.toml) and unpacked next to it on first use.

use std::io::Read;
use std::path::{Path, PathBuf};

pub const FFMPEG_ID: &str = "ffmpeg-9.1";
const ZIP_NAME: &str = "ffmpeg-9.1-essentials_build.zip";

fn exe_in(models_root: &Path) -> PathBuf {
    models_root.join(FFMPEG_ID).join("ffmpeg.exe")
}

pub fn unpacked(models_root: &Path) -> bool {
    exe_in(models_root).is_file()
}

/// Unpack `bin/ffmpeg.exe` from the downloaded zip if it isn't there yet.
fn unpack(models_root: &Path) -> Option<PathBuf> {
    let exe = exe_in(models_root);
    if exe.is_file() {
        return Some(exe);
    }
    let zip_path = models_root.join(FFMPEG_ID).join(ZIP_NAME);
    let mut zip = zip::ZipArchive::new(std::fs::File::open(&zip_path).ok()?).ok()?;
    let name = zip.file_names().find(|n| n.ends_with("/bin/ffmpeg.exe"))?.to_owned();
    let mut f = zip.by_name(&name).ok()?;
    let mut bytes = Vec::with_capacity(f.size() as usize);
    f.read_to_end(&mut bytes).ok()?;
    let tmp = exe.with_extension("exe.part");
    std::fs::write(&tmp, &bytes).ok()?;
    std::fs::rename(&tmp, &exe).ok()?;
    Some(exe)
}

/// Find ffmpeg: our own copy first, then PATH.
pub fn ffmpeg(models_root: &Path) -> Option<PathBuf> {
    unpack(models_root).or_else(|| colombo_audio::ffmpeg::locate(&[]))
}
