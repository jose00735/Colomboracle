//! Per-user install: `%LOCALAPPDATA%\Programs\Colomboracle`, Start Menu shortcut,
//! "Apps & features" entry under HKCU. No admin rights needed.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

mod payload {
    include!(concat!(env!("OUT_DIR"), "/payload.rs"));
}

pub const APP_EXE: &str = "Colomboracle.exe";
pub const UNINSTALL_EXE: &str = "uninstall.exe";
const UNINSTALL_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Colomboracle";
const VERSION: &str = env!("CARGO_PKG_VERSION");

pub fn has_payload() -> bool {
    !payload::PAYLOAD.is_empty()
}

pub fn payload_size() -> u64 {
    payload::PAYLOAD.iter().map(|(_, b)| b.len() as u64).sum()
}

fn env_path(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from)
}

pub fn default_install_dir() -> PathBuf {
    previous_install_dir().unwrap_or_else(|| {
        env_path("LOCALAPPDATA").unwrap_or_else(|| PathBuf::from(r"C:\Colomboracle")).join("Programs").join("Colomboracle")
    })
}

fn start_menu_lnk() -> Option<PathBuf> {
    env_path("APPDATA").map(|p| p.join(r"Microsoft\Windows\Start Menu\Programs\Colomboracle.lnk"))
}

fn desktop_lnk() -> Option<PathBuf> {
    env_path("USERPROFILE").map(|p| p.join("Desktop").join("Colomboracle.lnk"))
}

/// Where the app writes the Chrome extension (same as the app's extension::install_dir).
pub fn extension_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Colomboracle").map(|d| d.data_local_dir().join("extension"))
}

#[cfg(windows)]
pub fn previous_install_dir() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let k = RegKey::predef(HKEY_CURRENT_USER).open_subkey(UNINSTALL_KEY).ok()?;
    let p: String = k.get_value("InstallLocation").ok()?;
    Some(PathBuf::from(p))
}

#[cfg(not(windows))]
pub fn previous_install_dir() -> Option<PathBuf> {
    None
}

pub struct Choices {
    pub dir: PathBuf,
    pub desktop_shortcut: bool,
    pub models_dir: PathBuf,
}

/// True if the file exists and can't be opened for writing (the app is running).
fn in_use(p: &Path) -> bool {
    p.exists() && fs::OpenOptions::new().write(true).open(p).is_err()
}

pub fn install(c: &Choices, mut progress: impl FnMut(&str)) -> io::Result<()> {
    if !has_payload() {
        return Err(io::Error::other("este instalador se compiló sin archivos (usa tools/build-installer.ps1)"));
    }
    fs::create_dir_all(&c.dir)?;
    if in_use(&c.dir.join(APP_EXE)) {
        return Err(io::Error::other("Colomboracle está abierto. Ciérralo e inténtalo de nuevo."));
    }
    for (name, bytes) in payload::PAYLOAD {
        progress(&format!("Copiando {name}…"));
        let dst = c.dir.join(name);
        let tmp = c.dir.join(format!("{name}.new"));
        fs::write(&tmp, bytes)?;
        fs::rename(&tmp, &dst)?;
    }
    progress("Copiando desinstalador…");
    let me = std::env::current_exe()?;
    let un = c.dir.join(UNINSTALL_EXE);
    if me != un {
        fs::copy(&me, &un)?;
    }

    progress("Guardando la carpeta de modelos…");
    let cfg_path = colombo_models::config::config_path();
    let mut settings = colombo_models::Settings::load(&cfg_path).map_err(io::Error::other)?;
    if settings.models_dir != c.models_dir {
        settings.models_dir = c.models_dir.clone();
        settings.save(&cfg_path).map_err(io::Error::other)?;
    }
    fs::create_dir_all(&c.models_dir)?;

    progress("Creando accesos directos…");
    let exe = c.dir.join(APP_EXE);
    if let Some(l) = start_menu_lnk() {
        shortcut(&exe, &l)?;
    }
    match desktop_lnk() {
        Some(l) if c.desktop_shortcut => shortcut(&exe, &l)?,
        Some(l) => {
            let _ = fs::remove_file(l);
        }
        None => {}
    }

    progress("Registrando en Aplicaciones…");
    register(&c.dir)?;
    Ok(())
}

/// Run the installed app's `--install-extension` (writes the extension, opens Chrome).
pub fn install_extension(dir: &Path) -> io::Result<()> {
    let status = Command::new(dir.join(APP_EXE)).arg("--install-extension").status()?;
    if status.success() { Ok(()) } else { Err(io::Error::other("no se pudo copiar la extensión")) }
}

pub fn launch(dir: &Path) {
    let _ = Command::new(dir.join(APP_EXE)).current_dir(dir).spawn();
}

#[cfg(windows)]
fn shortcut(target: &Path, lnk: &Path) -> io::Result<()> {
    if let Some(p) = lnk.parent() {
        fs::create_dir_all(p)?;
    }
    let mut sl = mslnk::ShellLink::new(target).map_err(io::Error::other)?;
    sl.set_working_dir(target.parent().map(|p| p.display().to_string()));
    sl.set_name(Some("Colomboracle: doblaje al español de Oracle MyLearn".into()));
    sl.create_lnk(lnk).map_err(io::Error::other)
}

#[cfg(not(windows))]
fn shortcut(_: &Path, _: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn register(dir: &Path) -> io::Result<()> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(UNINSTALL_KEY)?;
    let d = dir.display().to_string();
    k.set_value("DisplayName", &"Colomboracle")?;
    k.set_value("DisplayVersion", &VERSION)?;
    k.set_value("Publisher", &"Colomboracle (uso personal)")?;
    k.set_value("InstallLocation", &d)?;
    k.set_value("DisplayIcon", &format!("{d}\\{APP_EXE}"))?;
    k.set_value("UninstallString", &format!("\"{d}\\{UNINSTALL_EXE}\" --uninstall"))?;
    k.set_value("EstimatedSize", &((payload_size() / 1024) as u32))?;
    k.set_value("NoModify", &1u32)?;
    k.set_value("NoRepair", &1u32)?;
    Ok(())
}

#[cfg(not(windows))]
fn register(_: &Path) -> io::Result<()> {
    Ok(())
}

pub struct UninstallChoices {
    pub dir: PathBuf,
    pub remove_models: bool,
}

/// Remove only what Colomboracle put in the models folder (it may be a user folder).
fn remove_models_in(root: &Path) -> io::Result<()> {
    let store = colombo_models::Store::open(root).map_err(io::Error::other)?;
    for m in store.installed().map_err(io::Error::other)? {
        let _ = fs::remove_dir_all(store.model_dir(&m.id));
    }
    for name in [".partial", "installed.json", "installed.json.lock", ".store.lock"] {
        let p = root.join(name);
        let _ = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
    }
    let _ = fs::remove_dir(root); // only if now empty
    Ok(())
}

pub fn uninstall(c: &UninstallChoices, mut progress: impl FnMut(&str)) -> io::Result<()> {
    if in_use(&c.dir.join(APP_EXE)) {
        return Err(io::Error::other("Colomboracle está abierto. Ciérralo e inténtalo de nuevo."));
    }
    if c.remove_models {
        progress("Borrando modelos…");
        let cfg_path = colombo_models::config::config_path();
        if let Ok(s) = colombo_models::Settings::load(&cfg_path) {
            remove_models_in(&s.models_dir)?;
        }
        let _ = fs::remove_file(&cfg_path);
    }
    progress("Quitando accesos directos…");
    for l in [start_menu_lnk(), desktop_lnk()].into_iter().flatten() {
        let _ = fs::remove_file(l);
    }
    progress("Quitando la copia de la extensión…");
    if let Some(d) = extension_dir() {
        if fs::read_to_string(d.join("manifest.json")).is_ok_and(|m| m.contains("\"name\": \"Colomboracle\"")) {
            let _ = fs::remove_dir_all(d);
        }
    }
    progress("Borrando archivos del programa…");
    for name in [APP_EXE, "colombo-models.exe", "models.toml"] {
        let p = c.dir.join(name);
        if p.exists() {
            fs::remove_file(p)?;
        }
    }
    #[cfg(windows)]
    {
        use winreg::RegKey;
        use winreg::enums::HKEY_CURRENT_USER;
        let _ = RegKey::predef(HKEY_CURRENT_USER).delete_subkey_all(UNINSTALL_KEY);
    }
    Ok(())
}

/// The running uninstall.exe can't delete itself; a hidden cmd does it after we exit.
pub fn schedule_self_delete(dir: &Path) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let un = dir.join(UNINSTALL_EXE);
        let script = format!(
            "ping 127.0.0.1 -n 3 >NUL & del /F /Q \"{}\" & rmdir \"{}\"",
            un.display(),
            dir.display()
        );
        let _ = Command::new("cmd").args(["/C", &script]).creation_flags(0x0800_0000).spawn();
    }
    #[cfg(not(windows))]
    let _ = dir;
}
