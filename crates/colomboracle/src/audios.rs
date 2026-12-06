//! "Audios" screen: the per-video Spanish tracks (dubbed, assigned by hand or imported),
//! grouped by course, with zip export (everything or one course) and import.

use std::sync::{Arc, Mutex};

use colombo_audio::{Entry, Library};
use cpui::{Color, FileDialog, IconName, Ui};

use crate::activity::{Activity, Source};
use crate::models::{Status, human};
use crate::theme;

#[derive(Default)]
struct Shared {
    op: Option<String>,
    notices: Vec<(bool, String)>,
}

pub struct AudiosUi {
    shared: Arc<Mutex<Shared>>,
    /// Course to export when the save dialog returns (None = everything).
    export_course: Option<String>,
    replace_on_import: bool,
    confirm_remove: Option<String>,
}

impl Default for AudiosUi {
    fn default() -> Self {
        Self { shared: Default::default(), export_course: None, replace_on_import: false, confirm_remove: None }
    }
}

fn group(entries: Vec<Entry>) -> Vec<(String, Vec<Entry>)> {
    let mut out: Vec<(String, Vec<Entry>)> = Vec::new();
    for e in entries {
        let c = e.meta.course_or_default();
        match out.last_mut() {
            Some((name, v)) if *name == c => v.push(e),
            _ => out.push((c, vec![e])),
        }
    }
    out
}

impl AudiosUi {
    fn busy(&self) -> bool {
        self.shared.lock().unwrap().op.is_some()
    }

    fn run(&self, label: String, log: &Activity, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        let shared = self.shared.clone();
        shared.lock().unwrap().op = Some(label);
        let log = log.clone();
        log.wake();
        std::thread::spawn(move || {
            let r = f();
            match &r {
                Ok(m) => log.ok(Source::App, m.clone()),
                Err(m) => log.warn(Source::App, m.clone()),
            }
            let mut s = shared.lock().unwrap();
            s.op = None;
            s.notices.push(match r {
                Ok(m) => (true, m),
                Err(m) => (false, m),
            });
            drop(s);
            log.wake();
        });
    }

    pub fn page(
        &mut self,
        ui: &mut Ui<'_>,
        lib: &Library,
        models_root: &std::path::Path,
        ffmpeg_status: Option<Status>,
        log: &Activity,
    ) {
        for (ok, n) in std::mem::take(&mut self.shared.lock().unwrap().notices) {
            if ok {
                ui.toast(n).success();
            } else {
                ui.toast(n).danger();
            }
        }
        ui.heading("Audios");
        ui.text(
            "Cada video doblado (o con un MP3 que asignaste desde la extensión) guarda su audio una sola vez, \
             con el nombre «Curso - Módulo - Video». Si el video ya tiene audio, no se vuelve a doblar.",
        )
        .muted();

        let entries = lib.list().unwrap_or_default();
        let busy = self.busy();

        ui.card().p(16).gap(10).children(|ui| {
            ui.text("Biblioteca").font_semibold();
            ui.text(lib.root().display()).mono().text_sm().selectable();
            let total: u64 = entries.iter().map(|e| e.size).sum();
            ui.text(format!("{} audios · {}", entries.len(), human(total))).muted().text_sm();
            ui.row().gap(8).items_center().children(|ui| {
                if ui.button("Exportar todo a .zip…").icon(IconName::Archive).outline().disabled(busy || entries.is_empty()).clicked() {
                    self.export_course = None;
                    let name = format!("colomboracle-audios-{}.zip", crate::today());
                    ui.show_file_dialog(
                        "audio-export",
                        FileDialog::save_file().title("Exportar audios").file_name(name).filter("Zip", &["zip"]),
                    );
                }
                if ui.button("Importar .zip…").icon(IconName::Upload).outline().disabled(busy).clicked() {
                    ui.show_file_dialog(
                        "audio-import",
                        FileDialog::open_files().title("Importar audios").filter("Zip", &["zip"]),
                    );
                }
                if ui.button("Abrir carpeta").icon(IconName::FolderOpen).ghost().clicked() {
                    let _ = std::process::Command::new("explorer").arg(lib.root()).spawn();
                }
            });
            ui.checkbox(&mut self.replace_on_import, "Al importar, reemplazar los audios distintos que ya tengo");
            if let Some(op) = self.shared.lock().unwrap().op.clone() {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.spinner();
                    ui.text(op).text_sm();
                });
            }
        });

        // ffmpeg (turns the finished WAV dub into MP3).
        ui.card().p(16).gap(6).children(|ui| {
            ui.text("ffmpeg").font_semibold();
            match crate::tools::ffmpeg(models_root) {
                Some(p) => {
                    ui.text(format!("✓ {}", p.display())).text_sm().text_color(Color::hex(theme::OK));
                }
                None => match ffmpeg_status {
                    Some(Status::Downloading { done, total, .. } | Status::Verifying { done, total } | Status::Paused { done, total }) => {
                        ui.progress(done as f64 / total.max(1) as f64).w_fill();
                        ui.text(format!("La app lo está descargando: {} de {}", human(done), human(total))).muted().text_sm();
                    }
                    Some(Status::Starting) => {
                        ui.text("La app lo está descargando…").muted().text_sm();
                    }
                    Some(Status::Failed(msg)) => {
                        ui.text(format!("La descarga falló ({msg}); la app lo reintentará sola en unos minutos."))
                            .text_sm()
                            .text_color(Color::hex(theme::WARN));
                    }
                    _ => {
                        ui.text("Todavía no está; la app lo descarga sola (114 MB) para convertir cada doblaje a MP3.")
                            .muted()
                            .text_sm();
                    }
                },
            }
        });

        if let Some([p]) = ui.file_dialog_result("audio-export") {
            let mut out = p.clone();
            if out.extension().is_none() {
                out.set_extension("zip");
            }
            let course = self.export_course.take();
            let lib = lib.clone();
            let what = course.clone().map(|c| format!("«{c}»")).unwrap_or_else(|| "todos los audios".into());
            self.run(format!("Exportando {what}…"), log, move || {
                lib.export(&out, course.as_deref(), |_, _| {})
                    .map(|n| format!("Exportados {n} audios a {}", out.display()))
                    .map_err(|e| format!("No se pudo exportar: {e}"))
            });
        }
        if let Some(paths) = ui.file_dialog_result("audio-import") {
            let paths = paths.to_vec();
            let lib = lib.clone();
            let replace = self.replace_on_import;
            self.run("Importando audios…".into(), log, move || {
                let (mut a, mut r, mut s) = (0, 0, 0);
                for p in &paths {
                    let rep = lib.import(p, replace, |_, _| {}).map_err(|e| format!("No se pudo importar {}: {e}", p.display()))?;
                    a += rep.added.len();
                    r += rep.replaced.len();
                    s += rep.skipped.len();
                }
                Ok(format!("Importación lista: {a} nuevos, {r} reemplazados, {s} ya estaban."))
            });
        }

        if entries.is_empty() {
            ui.card().p(16).children(|ui| {
                ui.text("Todavía no hay audios. Dobla un video, asigna un MP3 desde las opciones de la extensión, o importa un .zip.")
                    .muted();
            });
            return;
        }

        for (course, items) in group(entries) {
            ui.card().p(16).gap(8).children(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&course).font_semibold();
                    ui.badge(format!("{}", items.len()));
                    ui.spacer();
                    if ui.button("Exportar curso…").icon(IconName::Archive).ghost().small().disabled(busy).clicked() {
                        self.export_course = Some(course.clone());
                        let name = format!("{} - audios.zip", colombo_audio::safe_file_name(&course));
                        ui.show_file_dialog(
                            "audio-export",
                            FileDialog::save_file().title("Exportar audios del curso").file_name(name).filter("Zip", &["zip"]),
                        );
                    }
                });
                for e in &items {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.column().gap(2).children(|ui| {
                            let module = if e.meta.module.is_empty() { String::new() } else { format!("{} · ", e.meta.module) };
                            ui.text(format!("{module}{}", e.meta.video)).text_sm();
                            ui.text(format!("{} · {} · {}", e.source.label(), human(e.size), e.meta.media_id)).muted().text_sm();
                        });
                        ui.spacer();
                        let id = &e.meta.media_id;
                        if self.confirm_remove.as_deref() == Some(id.as_str()) {
                            ui.text("¿Borrar este audio?").text_sm();
                            if ui.button("Borrar").danger().small().clicked() {
                                match lib.remove(id) {
                                    Ok(_) => log.info(Source::App, format!("Audio borrado: {}", e.file)),
                                    Err(err) => log.warn(Source::App, format!("No se pudo borrar: {err}")),
                                }
                                self.confirm_remove = None;
                            }
                            if ui.button("Cancelar").ghost().small().clicked() {
                                self.confirm_remove = None;
                            }
                        } else if ui.button("").icon(IconName::Trash).ghost().small().clicked() {
                            self.confirm_remove = Some(id.clone());
                        }
                    });
                }
            });
        }
    }
}
