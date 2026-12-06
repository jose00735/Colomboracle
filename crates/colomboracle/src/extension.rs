//! The Chrome extension ships inside the app. "Reinstall" writes a fresh copy to
//! `%LOCALAPPDATA%\Colomboracle\data\extension` and opens `chrome://extensions`.
//!
//! Chrome only installs off-store extensions by hand ("Load unpacked", developer
//! mode), so the user does that click once. The manifest's `key` pins the ID, so
//! reinstalling keeps the same extension and its settings; afterwards a reload in
//! chrome://extensions is enough.

use std::path::{Path, PathBuf};
use std::process::Command;

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/extension_files.rs"));
}

/// Fixed by the public key in `extension/manifest.json`.
pub const EXTENSION_ID: &str = "kjefihkdlofoohdnifgondlfdlfngcop";

pub fn install_dir() -> PathBuf {
    directories::ProjectDirs::from("", "", "Colomboracle")
        .map(|d| d.data_local_dir().join("extension"))
        .unwrap_or_else(|| PathBuf::from("extension"))
}

pub fn bundled_version() -> String {
    embedded::FILES
        .iter()
        .find(|(n, _)| *n == "manifest.json")
        .and_then(|(_, b)| std::str::from_utf8(b).ok())
        .and_then(|s| s.split("\"version\"").nth(1))
        .and_then(|s| s.split('"').nth(1))
        .unwrap_or("?")
        .to_owned()
}

/// Is this folder one of our extension copies (so it's safe to replace)?
fn is_ours(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join("manifest.json")).is_ok_and(|m| m.contains("\"name\": \"Colomboracle\""))
}

/// Write a fresh copy of the bundled extension. Returns the folder.
pub fn deploy() -> std::io::Result<PathBuf> {
    let dir = install_dir();
    if dir.exists() {
        let empty = std::fs::read_dir(&dir)?.next().is_none();
        if !empty && !is_ours(&dir) {
            return Err(std::io::Error::other(format!(
                "{} exists and is not a Colomboracle extension; not touching it",
                dir.display()
            )));
        }
        std::fs::remove_dir_all(&dir)?;
    }
    for (name, bytes) in embedded::FILES {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(p, bytes)?;
    }
    Ok(dir)
}

pub fn is_deployed() -> bool {
    is_ours(&install_dir())
}

#[cfg(windows)]
fn find_chrome() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    const APP_PATH: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\chrome.exe";
    for root in [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE] {
        if let Ok(k) = RegKey::predef(root).open_subkey(APP_PATH) {
            if let Ok(p) = k.get_value::<String, _>("") {
                let p = PathBuf::from(p.trim_matches('"'));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    let candidates = [
        std::env::var_os("ProgramFiles").map(|p| PathBuf::from(p).join(r"Google\Chrome\Application\chrome.exe")),
        std::env::var_os("ProgramFiles(x86)").map(|p| PathBuf::from(p).join(r"Google\Chrome\Application\chrome.exe")),
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join(r"Google\Chrome\Application\chrome.exe")),
    ];
    candidates.into_iter().flatten().find(|p| p.is_file())
}

#[cfg(not(windows))]
fn find_chrome() -> Option<PathBuf> {
    None
}

/// Open chrome://extensions in Chrome. Returns false if Chrome wasn't found.
pub fn open_chrome_extensions() -> bool {
    match find_chrome() {
        Some(chrome) => Command::new(chrome).arg("chrome://extensions/").spawn().is_ok(),
        None => false,
    }
}

pub fn reveal(path: &Path) {
    #[cfg(windows)]
    let _ = Command::new("explorer.exe").arg(path).spawn();
    #[cfg(not(windows))]
    let _ = path;
}

/// Steps shown after reinstalling.
pub const STEPS: [&str; 4] = [
    "En Chrome se abrió chrome://extensions. Activa «Modo de desarrollador» (arriba a la derecha).",
    "Si Colomboracle ya aparece en la lista, pulsa su botón ⟳ Recargar y listo.",
    "Si no aparece, pulsa «Cargar descomprimida» y elige la carpeta de abajo (la ruta ya está copiada).",
    "Comprueba que el ID sea el de abajo; así se conservan tus ajustes.",
];

#[cfg(test)]
mod tests {
    #[test]
    fn manifest_is_embedded_and_has_key() {
        let m = super::embedded::FILES.iter().find(|(n, _)| *n == "manifest.json").expect("manifest");
        let s = std::str::from_utf8(m.1).unwrap();
        assert!(s.contains("\"key\""));
        assert!(s.contains("\"name\": \"Colomboracle\""));
        assert_ne!(super::bundled_version(), "?");
    }
}
