// Embeds the Chrome extension (../../extension) into the app, so the app can
// (re)install it on its own from the About screen.
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn walk(dir: &Path, base: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).expect("extension dir").flatten().collect();
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            walk(&p, base, out);
        } else {
            out.push(p.strip_prefix(base).unwrap().to_path_buf());
        }
    }
}

fn main() {
    let ext = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../extension").canonicalize().expect("extension/ folder");
    println!("cargo:rerun-if-changed={}", ext.display());
    let mut files = Vec::new();
    walk(&ext, &ext, &mut files);
    let mut src = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for rel in &files {
        let name = rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/");
        println!("cargo:rerun-if-changed={}", ext.join(rel).display());
        writeln!(src, "    ({name:?}, include_bytes!({:?})),", ext.join(rel).display().to_string()).unwrap();
    }
    src.push_str("];\n");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("extension_files.rs");
    std::fs::write(out, src).unwrap();

    // The narrator's reference clip for voice cloning (OpenSLR 72, CC BY-SA 4.0). The .wav
    // files are kept out of git; a checkout without them builds with an empty clip.
    let voices = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../voices");
    for (name, file) in [("narradora.wav", "narradora_co_a.wav")] {
        let src = voices.join(file);
        println!("cargo:rerun-if-changed={}", src.display());
        let bytes = std::fs::read(&src).unwrap_or_default();
        std::fs::write(PathBuf::from(std::env::var("OUT_DIR").unwrap()).join(name), bytes).unwrap();
    }

    // Exe icon (Explorer, taskbar, shortcuts).
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let ico = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/icon/colomboracle.ico");
        println!("cargo:rerun-if-changed={}", ico.display());
        let mut r = winresource::WindowsResource::new();
        r.set_icon(ico.to_str().unwrap());
        r.set("ProductName", "Colomboracle");
        r.set("FileDescription", "Colomboracle");
        r.compile().expect("embedding the icon (needs rc.exe from the Windows SDK)");
    }
}
