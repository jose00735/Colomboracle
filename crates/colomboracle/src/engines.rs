//! The inference engines and the models they run, as installed in the model store.
//!
//! - **whisper.cpp** (`whisper-cpp-*`, official CPU build): English speech → text with
//!   timestamps, for videos without English captions. Runs on the CPU so the GPU stays free.
//! - **llama.cpp** (`llama-cpp-*-vulkan`, official Vulkan build): runs the translation
//!   model (Gemma 3 12B or Qwen3 14B) on the Radeon through `llama-server`.
//!
//! Engines are downloaded or imported like any model (a checked .zip) and unpacked next
//! to it on first use. Child processes are tied to the app: if Colomboracle closes or
//! crashes, Windows ends them too (a job object), so no engine keeps holding memory.

use std::io::Read;
use std::path::{Path, PathBuf};

use colombo_models::Store;

pub const WHISPER_ENGINE: &str = "whisper-cpp-b5907";
pub const LLAMA_ENGINE: &str = "llama-cpp-b13041-vulkan";
/// Whisper models, best first.
const ASR_MODELS: [&str; 2] = ["whisper-large-v3-turbo", "whisper-large-v3-turbo-q5"];
/// Translation models, preferred first.
const TRANSLATE_MODELS: [&str; 2] = ["qwen3-14b-q4km", "gemma3-12b-q4km"];

/// Path of the first file of an installed model (None if it isn't fully installed).
fn installed_file(root: &Path, id: &str) -> Option<PathBuf> {
    let store = Store::open(root).ok()?;
    let m = store.get_installed(id).ok()??;
    let f = m.files.first()?;
    let p = store.final_path(id, &f.name);
    std::fs::metadata(&p).is_ok_and(|x| x.len() == f.size).then_some(p)
}

/// Unpack an engine's zip into `<root>/<id>/bin` once, and find `exe` inside.
fn unpacked(root: &Path, id: &str, exes: &[&str]) -> Option<PathBuf> {
    let zip_path = installed_file(root, id)?;
    let bin = root.join(id).join("bin");
    let marker = bin.join(".unpacked");
    if !marker.is_file() {
        let _ = std::fs::remove_dir_all(&bin);
        let mut z = zip::ZipArchive::new(std::fs::File::open(&zip_path).ok()?).ok()?;
        for i in 0..z.len() {
            let mut e = z.by_index(i).ok()?;
            let Some(rel) = e.enclosed_name() else { continue };
            let out = bin.join(rel);
            if e.is_dir() {
                std::fs::create_dir_all(&out).ok()?;
                continue;
            }
            std::fs::create_dir_all(out.parent()?).ok()?;
            let mut bytes = Vec::with_capacity(e.size() as usize);
            e.read_to_end(&mut bytes).ok()?;
            std::fs::write(&out, bytes).ok()?;
        }
        std::fs::write(&marker, b"ok").ok()?;
    }
    find(&bin, exes)
}

fn find(dir: &Path, names: &[&str]) -> Option<PathBuf> {
    for n in names {
        if let Some(p) = find_one(dir, n) {
            return Some(p);
        }
    }
    None
}

fn find_one(dir: &Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(dir).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(x) = find_one(&p, name) {
                return Some(x);
            }
        } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(name)) {
            return Some(p);
        }
    }
    None
}

pub fn whisper_cli(root: &Path) -> Option<PathBuf> {
    unpacked(root, WHISPER_ENGINE, &["whisper-cli.exe", "main.exe"])
}

pub fn llama_server(root: &Path) -> Option<PathBuf> {
    unpacked(root, LLAMA_ENGINE, &["llama-server.exe"])
}

pub fn whisper_model(root: &Path) -> Option<PathBuf> {
    ASR_MODELS.iter().find_map(|id| installed_file(root, id))
}

/// (model id, path) of the translation model to use.
pub fn translate_model(root: &Path) -> Option<(&'static str, PathBuf)> {
    TRANSLATE_MODELS.iter().find_map(|id| installed_file(root, id).map(|p| (*id, p)))
}

/// What's missing for a transcription with Whisper, in words for the user.
pub fn missing_for_asr(root: &Path) -> Vec<&'static str> {
    let mut v = Vec::new();
    if crate::tools::ffmpeg(root).is_none() {
        v.push("ffmpeg");
    }
    if whisper_cli(root).is_none() {
        v.push("«Motor de transcripción whisper.cpp»");
    }
    if whisper_model(root).is_none() {
        v.push("un modelo Whisper large-v3-turbo");
    }
    v
}

pub fn missing_for_translation(root: &Path) -> Vec<&'static str> {
    let mut v = Vec::new();
    if llama_server(root).is_none() {
        v.push("«Motor de traducción llama.cpp»");
    }
    if translate_model(root).is_none() {
        v.push("Gemma 3 12B o Qwen3 14B");
    }
    v
}

pub fn join_es(items: &[&str]) -> String {
    match items {
        [] => String::new(),
        [a] => (*a).to_string(),
        [rest @ .., last] => format!("{} y {last}", rest.join(", ")),
    }
}

/// Windows ends every process in this job when the app's handle to it closes (app exit
/// or crash), so engines never outlive Colomboracle.
#[cfg(windows)]
pub fn tie_to_app(child: &tokio::process::Child) {
    use std::sync::OnceLock;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    static JOB: OnceLock<usize> = OnceLock::new();
    let job = *JOB.get_or_init(|| unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if h.is_null() {
            return 0;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            h,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        h as usize
    });
    if job == 0 {
        return;
    }
    if let Some(raw) = child.raw_handle() {
        unsafe {
            AssignProcessToJobObject(job as HANDLE, raw as HANDLE);
        }
    }
}

#[cfg(not(windows))]
pub fn tie_to_app(_child: &tokio::process::Child) {}

/// A command with no console window.
pub fn command(exe: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(exe);
    #[cfg(windows)]
    c.creation_flags(0x0800_0000);
    c.kill_on_drop(true);
    c.stdin(std::process::Stdio::null());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use colombo_models::store::{InstalledFile, InstalledModel};
    use std::io::Write;

    #[test]
    fn engine_zip_is_unpacked_once_and_found() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(llama_server(root).is_none(), "not installed yet");
        let mut z = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        for name in ["llama-server.exe", "ggml-vulkan.dll"] {
            z.start_file(name, zip::write::SimpleFileOptions::default()).unwrap();
            z.write_all(b"x").unwrap();
        }
        let bytes = z.finish().unwrap().into_inner();
        let store = Store::open(root).unwrap();
        let name = "llama-b13041-bin-win-vulkan-x64.zip";
        std::fs::create_dir_all(store.model_dir(LLAMA_ENGINE)).unwrap();
        std::fs::write(store.final_path(LLAMA_ENGINE, name), &bytes).unwrap();
        store
            .register(InstalledModel {
                id: LLAMA_ENGINE.into(),
                name: "llama".into(),
                role: "engine".into(),
                license: String::new(),
                files: vec![InstalledFile { name: name.into(), size: bytes.len() as u64, sha256: String::new() }],
                source: "import".into(),
                installed_at: colombo_models::store::now_rfc3339(),
            })
            .unwrap();
        let exe = llama_server(root).expect("unpacked");
        assert!(exe.ends_with(std::path::Path::new("bin").join("llama-server.exe")));
        assert!(exe.with_file_name("ggml-vulkan.dll").is_file(), "its DLLs come along");
        assert_eq!(missing_for_translation(root), vec!["Gemma 3 12B o Qwen3 14B"]);
        assert_eq!(join_es(&["a", "b", "c"]), "a, b y c");
    }
}
