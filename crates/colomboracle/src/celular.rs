//! «Con el celular»: for internet too bad to download models at home.
//!
//! 1. Before leaving, each missing model shows a QR with its official download link; the
//!    phone downloads it on a better network.
//! 2. Back home, the files are copied to the PC (USB, memory card…) and imported with
//!    "Importar archivos descargados…": each one is matched to the catalog (by name, or by
//!    size if it was renamed), checked against its SHA-256 and moved into the model store
//!    (copied if it's on another drive; the original is then left alone).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use colombo_models::store::{InstalledFile, InstalledModel};
use colombo_models::{Catalog, Store};
use cpui::{Bitmap, FileDialog, IconName, Ui};
use sha2::{Digest, Sha256};

use crate::activity::{Activity, Source};
use crate::models::{Models, Status, human};

/// A QR code as an image (black on white, with the standard quiet border).
pub fn qr(text: &str, scale: usize) -> Option<Bitmap> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).ok()?;
    let w = code.width();
    let border = 4;
    let n = (w + 2 * border) * scale;
    let mut rgba = vec![255u8; n * n * 4];
    for (i, c) in code.to_colors().iter().enumerate() {
        if *c != qrcode::Color::Dark {
            continue;
        }
        let (mx, my) = (i % w + border, i / w + border);
        for y in my * scale..(my + 1) * scale {
            for x in mx * scale..(mx + 1) * scale {
                let o = (y * n + x) * 4;
                rgba[o..o + 3].copy_from_slice(&[0, 0, 0]);
            }
        }
    }
    Bitmap::from_rgba(n as u32, n as u32, rgba)
}

/// Import one downloaded file into the store. `progress(done, total)` follows the SHA-256 pass.
/// Returns a message for the user. A file that fails any check is left untouched.
/// With `verify = false` the SHA-256 pass is skipped (only name/size are checked): faster,
/// but a damaged file would only show up later, when the model fails to load.
pub fn import_file(root: &Path, catalog: &Catalog, path: &Path, verify: bool, mut progress: impl FnMut(u64, u64)) -> Result<String, String> {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
    let size = std::fs::metadata(path).map_err(|e| format!("{name}: {e}"))?.len();
    let all: Vec<_> = catalog.models.iter().flat_map(|m| m.files.iter().map(move |f| (m, f))).collect();
    let by_name: Vec<_> = all.iter().filter(|(_, f)| f.name == name).collect();
    let by_size: Vec<_> = all.iter().filter(|(_, f)| f.size == size).collect();
    let (spec, file) = match (by_name.as_slice(), by_size.as_slice()) {
        ([one], _) => **one,
        ([], [one]) => **one,
        _ => return Err(format!("«{name}» no es ninguno de los archivos de los modelos de Colomboracle.")),
    };
    if size != file.size {
        return Err(format!("«{name}» pesa {} y debería pesar {}: parece que la descarga no terminó.", human(size), human(file.size)));
    }

    // 1. Check it before touching anything.
    if verify {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{name}: {e}"))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 4 << 20];
    let mut done = 0u64;
    loop {
        let n = f.read(&mut buf).map_err(|e| format!("{name}: {e}"))?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
        done += n as u64;
        progress(done, size);
    }
    drop(f);
    if hex::encode(h.finalize()) != file.sha256 {
        return Err(format!("«{name}» no coincide con el original (SHA-256 distinto): está dañado o incompleto. No se instaló; descárgalo otra vez."));
    }
    }

    // 2. Put it where the download would have.
    let store = Store::open(root).map_err(|e| e.to_string())?;
    let _guard = store
        .lock_model(&spec.id)
        .map_err(|_| "La app está descargando ese mismo modelo. Páusalo en Modelos y vuelve a intentarlo.".to_string())?;
    std::fs::create_dir_all(store.model_dir(&spec.id)).map_err(|e| e.to_string())?;
    let dst = store.final_path(&spec.id, &file.name);
    let moved = if dst == path {
        true
    } else {
        let _ = std::fs::remove_file(&dst);
        match std::fs::rename(path, &dst) {
            Ok(()) => true,
            Err(_) => {
                // Another drive: copy next to the destination, then swap in.
                let tmp = dst.with_file_name(format!("{}.import", file.name));
                std::fs::copy(path, &tmp).map_err(|e| format!("No se pudo copiar {name}: {e}"))?;
                if std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) != file.size {
                    let _ = std::fs::remove_file(&tmp);
                    return Err(format!("La copia de {name} quedó incompleta (¿falta espacio?)."));
                }
                std::fs::rename(&tmp, &dst).map_err(|e| e.to_string())?;
                false
            }
        }
    };
    let _ = std::fs::remove_file(store.part_path(&spec.id, &file.name));
    let _ = std::fs::remove_file(store.state_path(&spec.id, &file.name));
    let complete = spec
        .files
        .iter()
        .all(|f| std::fs::metadata(store.final_path(&spec.id, &f.name)).is_ok_and(|m| m.len() == f.size));
    if complete {
        store
            .register(InstalledModel {
                id: spec.id.clone(),
                name: spec.name.clone(),
                role: spec.role.clone(),
                license: spec.license.clone(),
                files: spec.files.iter().map(|f| InstalledFile { name: f.name.clone(), size: f.size, sha256: f.sha256.clone() }).collect(),
                source: if verify { "import" } else { "import-sin-verificar" }.into(),
                installed_at: colombo_models::store::now_rfc3339(),
            })
            .map_err(|e| e.to_string())?;
    }
    let how = if moved { "movido" } else { "copiado (el original sigue donde estaba; ya lo puedes borrar)" };
    let state = if complete { "instalado" } else { "guardado; faltan otras partes del modelo" };
    let unchecked = if verify { "" } else { " Sin comprobar el SHA-256." };
    Ok(format!("{} {state}: {name} {how}.{unchecked}", spec.name))
}

#[derive(Default)]
struct Job {
    /// What's being checked right now, with (done, total).
    current: Option<(String, u64, u64)>,
    notices: Vec<(bool, String)>,
    changed: bool,
}

/// The "Con el celular" card on the Modelos screen.
#[derive(Default)]
pub struct CelularUi {
    job: Arc<Mutex<Job>>,
    busy: Arc<AtomicBool>,
    /// Model whose download QR codes are shown.
    open_model: Option<String>,
    qr_cache: HashMap<String, Option<Bitmap>>,
    /// "Importar sin comprobar el SHA-256" (off by default).
    skip_check: bool,
}

impl CelularUi {
    fn qr_for(&mut self, text: &str, scale: usize) -> Option<&Bitmap> {
        self.qr_cache.entry(text.to_owned()).or_insert_with(|| qr(text, scale)).as_ref()
    }

    fn import(&self, paths: Vec<PathBuf>, root: PathBuf, catalog: Catalog, log: &Activity) {
        let verify = !self.skip_check;
        self.busy.store(true, Ordering::SeqCst);
        let (job, busy, log) = (self.job.clone(), self.busy.clone(), log.clone());
        std::thread::spawn(move || {
            for p in paths {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let check = if verify { "comprobando SHA-256" } else { "sin comprobar SHA-256" };
                log.info(Source::Models, format!("Importando {name} ({check})…"));
                let mut last = std::time::Instant::now();
                let r = import_file(&root, &catalog, &p, verify, |d, t| {
                    if last.elapsed().as_millis() > 300 || d == t {
                        last = std::time::Instant::now();
                        job.lock().unwrap().current = Some((name.clone(), d, t));
                        log.wake();
                    }
                });
                match &r {
                    Ok(m) => log.ok(Source::Models, m.clone()),
                    Err(m) => log.warn(Source::Models, m.clone()),
                }
                let mut j = job.lock().unwrap();
                j.current = None;
                j.changed = true;
                j.notices.push((r.is_ok(), r.unwrap_or_else(|e| e)));
            }
            busy.store(false, Ordering::SeqCst);
            log.wake();
        });
    }

    pub fn card(&mut self, ui: &mut Ui<'_>, m: &Models, log: &Activity) {
        let busy = self.busy.load(Ordering::SeqCst);
        let (current, notices, changed) = {
            let mut j = self.job.lock().unwrap();
            (j.current.clone(), std::mem::take(&mut j.notices), std::mem::take(&mut j.changed))
        };
        if changed {
            m.refresh();
        }
        for (ok, n) in notices {
            if ok {
                ui.toast(n).success();
            } else {
                ui.toast(n).danger();
            }
        }
        if busy {
            ui.request_repaint_after(std::time::Duration::from_millis(400));
        }
        let missing: Vec<_> = m
            .catalog
            .models
            .iter()
            .filter(|s| !matches!(m.status(&s.id), Status::Installed { .. }))
            .cloned()
            .collect();
        ui.card().p(16).gap(10).children(|ui| {
            ui.row().gap(8).items_center().children(|ui| {
                ui.icon(IconName::Smartphone);
                ui.text("Con el celular").font_semibold();
            });
            ui.text("¿El internet de aquí no da? Descarga los modelos con el celular en otra red, pásalos a la PC por cable USB e impórtalos aquí.")
                .text_sm()
                .muted();

            ui.text("1. Antes de salir: escanea el código del modelo y descárgalo en el celular").font_medium();
            if missing.is_empty() {
                ui.text("Ya tienes todos los modelos.").text_sm().muted();
            }
            ui.column().gap(6).children(|ui| {
                for s in &missing {
                    let size: u64 = s.files.iter().map(|f| f.size).sum();
                    let on = self.open_model.as_deref() == Some(s.id.as_str());
                    let b = ui.button(format!("{} · {}", s.name, human(size))).small();
                    let b = if on { b.primary() } else { b.outline() };
                    if b.clicked() {
                        self.open_model = if on { None } else { Some(s.id.clone()) };
                    }
                }
            });
            if let Some(spec) = self.open_model.as_ref().and_then(|id| missing.iter().find(|s| &s.id == id)).cloned() {
                for f in &spec.files {
                    ui.row().gap(14).items_center().children(|ui| {
                        if let Some(b) = self.qr_for(&f.url, 4) {
                            ui.image(b).w(220).h(220);
                        }
                        ui.column().gap(4).children(|ui| {
                            ui.text(&f.name).font_medium();
                            ui.text(format!("{} · necesitas ese espacio libre en el celular", human(f.size))).text_sm().muted();
                            ui.text(&f.url).text_sm().mono().selectable();
                            if ui.button("Copiar enlace").icon(IconName::Copy).ghost().small().clicked() {
                                ui.copy_text(&f.url);
                            }
                        });
                    });
                }
            }

            ui.separator();
            ui.text("2. De vuelta en casa: pásalos a la PC (cable USB) e impórtalos").font_medium();
            ui.text("Cada archivo se comprueba con su SHA-256 oficial antes de instalarlo. Si está en el mismo disco que la carpeta de modelos se mueve al instante; si no, se copia y el original queda donde estaba.")
                .text_sm()
                .muted();
            ui.checkbox(&mut self.skip_check, "Importar sin comprobar el SHA-256");
            if self.skip_check {
                ui.text("Más rápido, pero un archivo dañado o incompleto se instalaría igual y fallaría después, al usarlo. Igual se revisan el nombre y el tamaño.")
                    .text_sm()
                    .muted();
            }
            if ui.button("Importar archivos descargados…").icon(IconName::Upload).primary().disabled(busy).clicked() {
                ui.show_file_dialog(
                    "celular-import",
                    FileDialog::open_files().title("Elige los modelos descargados").filter("Modelos", &["gguf", "bin", "zip", "pth", "json"]),
                );
            }
            if let Some((name, d, t)) = &current {
                ui.text(format!("Comprobando {name}…")).text_sm().font_medium();
                ui.progress(*d as f64 / (*t).max(1) as f64).w_fill();
                ui.text(format!("{} de {}", human(*d), human(*t))).text_sm().muted();
            } else if busy {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.spinner();
                    ui.text("Instalando…").text_sm();
                });
            }
        });
        if let Some(paths) = ui.file_dialog_result("celular-import") {
            self.import(paths.to_vec(), m.store_root(), m.catalog.clone(), log);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(data: &[u8]) -> Catalog {
        Catalog::parse(&format!(
            "[[model]]\nid = \"m1\"\nname = \"Modelo 1\"\nrole = \"asr\"\n[[model.file]]\nname = \"m1.gguf\"\nurl = \"https://example.invalid/m1.gguf\"\nsize = {}\nsha256 = \"{}\"\n",
            data.len(),
            hex::encode(Sha256::digest(data))
        ))
        .unwrap()
    }

    #[test]
    fn import_moves_verified_file_even_if_renamed() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..1_000_000u32).map(|i| (i % 241) as u8).collect();
        let src = dir.path().join("descargas").join("m1 (1).gguf");
        std::fs::create_dir_all(src.parent().unwrap()).unwrap();
        std::fs::write(&src, &data).unwrap();
        let root = dir.path().join("modelos");
        let msg = import_file(&root, &catalog(&data), &src, true, |_, _| {}).unwrap();
        assert!(msg.contains("instalado"), "{msg}");
        let store = Store::open(&root).unwrap();
        assert_eq!(std::fs::read(store.final_path("m1", "m1.gguf")).unwrap(), data);
        assert_eq!(store.get_installed("m1").unwrap().unwrap().source, "import");
        assert!(!src.exists(), "same drive: moved, not copied");
    }

    #[test]
    fn import_rejects_damaged_or_unknown_file_and_keeps_it() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..700_000u32).map(|i| (i % 239) as u8).collect();
        let mut bad = data.clone();
        bad[500_000] ^= 0xFF;
        let src = dir.path().join("m1.gguf");
        std::fs::write(&src, &bad).unwrap();
        let root = dir.path().join("modelos");
        assert!(import_file(&root, &catalog(&data), &src, true, |_, _| {}).unwrap_err().contains("SHA-256"));
        assert!(src.exists(), "a rejected file is left alone");
        let other = dir.path().join("otro.gguf");
        std::fs::write(&other, b"x").unwrap();
        assert!(import_file(&root, &catalog(&data), &other, true, |_, _| {}).is_err());
        assert!(Store::open(&root).unwrap().get_installed("m1").unwrap().is_none());
    }
}

#[cfg(test)]
mod unchecked {
    use super::*;

    #[test]
    fn import_without_sha_check_still_checks_size() {
        let dir = tempfile::tempdir().unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i % 233) as u8).collect();
        let cat = Catalog::parse(&format!(
            "[[model]]
id = \"m1\"
name = \"Modelo 1\"
role = \"asr\"
[[model.file]]
name = \"m1.gguf\"
url = \"https://example.invalid/m1.gguf\"
size = {}
sha256 = \"{}\"
",
            data.len(),
            hex::encode(Sha256::digest(&data))
        ))
        .unwrap();
        let root = dir.path().join("modelos");
        let mut odd = data.clone();
        odd[10] ^= 1; // same size, different bytes: accepted when not checking
        let src = dir.path().join("m1.gguf");
        std::fs::write(&src, &odd).unwrap();
        let mut hashed = false;
        let msg = import_file(&root, &cat, &src, false, |_, _| hashed = true).unwrap();
        assert!(!hashed && msg.contains("Sin comprobar"), "{msg}");
        let store = Store::open(&root).unwrap();
        assert_eq!(store.get_installed("m1").unwrap().unwrap().source, "import-sin-verificar");
        // a short file is still refused
        let short = dir.path().join("x").join("m1.gguf");
        std::fs::create_dir_all(short.parent().unwrap()).unwrap();
        std::fs::write(&short, &data[..1000]).unwrap();
        assert!(import_file(&root, &cat, &short, false, |_, _| {}).is_err());
    }
}
