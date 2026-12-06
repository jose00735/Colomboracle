// Colomboracle installer. Run with `--uninstall` (or as uninstall.exe) to remove.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod install;

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use cpui::{App, Appearance, Color, FileDialog, IconName, Options, Theme, Ui};

const RED: u32 = 0xD7263D;

#[derive(Clone, PartialEq)]
enum Step {
    Choose,
    Working,
    Done,
    Failed(String),
}

struct Setup {
    uninstall: bool,
    step: Step,
    dir: PathBuf,
    models_dir: PathBuf,
    desktop: bool,
    extension: bool,
    remove_models: bool,
    progress: Arc<Mutex<(String, Option<Result<(), String>>)>>,
}

impl Setup {
    fn new(uninstall: bool) -> Self {
        let dir = if uninstall {
            std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)).unwrap_or_else(install::default_install_dir)
        } else {
            install::default_install_dir()
        };
        let models_dir = colombo_models::Settings::load(&colombo_models::config::config_path())
            .map(|s| s.models_dir)
            .unwrap_or_else(|_| colombo_models::config::default_models_dir());
        Self {
            uninstall,
            step: Step::Choose,
            dir,
            models_dir,
            desktop: true,
            extension: true,
            remove_models: false,
            progress: Arc::new(Mutex::new((String::new(), None))),
        }
    }

    fn start(&mut self, ui: &mut Ui<'_>) {
        self.step = Step::Working;
        let progress = self.progress.clone();
        let waker = ui.waker();
        let report = {
            let p = progress.clone();
            let w = waker.clone();
            move |s: &str| {
                p.lock().unwrap().0 = s.to_owned();
                w.wake();
            }
        };
        if self.uninstall {
            let c = install::UninstallChoices { dir: self.dir.clone(), remove_models: self.remove_models };
            std::thread::spawn(move || {
                let r = install::uninstall(&c, report).map_err(|e| e.to_string());
                progress.lock().unwrap().1 = Some(r);
                waker.wake();
            });
        } else {
            let c = install::Choices { dir: self.dir.clone(), desktop_shortcut: self.desktop, models_dir: self.models_dir.clone() };
            let ext = self.extension;
            std::thread::spawn(move || {
                let mut report = report;
                let mut r = install::install(&c, &mut report).map_err(|e| e.to_string());
                if r.is_ok() && ext {
                    report("Copiando la extensión y abriendo Chrome…");
                    r = install::install_extension(&c.dir).map_err(|e| format!("Programa instalado, pero la extensión falló: {e}"));
                }
                progress.lock().unwrap().1 = Some(r);
                waker.wake();
            });
        }
    }
}

impl App for Setup {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if self.step == Step::Working {
            if let Some(r) = self.progress.lock().unwrap().1.take() {
                self.step = match r {
                    Ok(()) => Step::Done,
                    Err(e) => Step::Failed(e),
                };
            }
        }
        ui.column().fill().p(28).gap(16).children(|ui| {
            ui.row().gap(10).items_center().children(|ui| {
                ui.icon(IconName::Globe).text_color(Color::hex(RED));
                ui.title(if self.uninstall { "Desinstalar Colomboracle" } else { "Instalar Colomboracle" });
            });
            match self.step.clone() {
                Step::Choose if self.uninstall => self.choose_uninstall(ui),
                Step::Choose => self.choose_install(ui),
                Step::Working => {
                    ui.row().gap(10).items_center().children(|ui| {
                        ui.spinner();
                        ui.text(self.progress.lock().unwrap().0.clone());
                    });
                }
                Step::Done if self.uninstall => {
                    ui.alert("Colomboracle se desinstaló.").success();
                    if !self.remove_models {
                        ui.text(format!("Tus modelos siguen en {}", self.models_dir.display())).muted().text_sm();
                    }
                    ui.text("Si cargaste la extensión en Chrome, quítala en chrome://extensions.").muted().text_sm();
                    if ui.button("Cerrar").primary().clicked() {
                        install::schedule_self_delete(&self.dir);
                        std::process::exit(0);
                    }
                }
                Step::Done => self.done_install(ui),
                Step::Failed(e) => {
                    ui.alert(e.as_str()).danger().title("Algo salió mal");
                    ui.row().gap(8).children(|ui| {
                        if ui.button("Reintentar").primary().clicked() {
                            self.step = Step::Choose;
                        }
                        if ui.button("Salir").ghost().clicked() {
                            std::process::exit(1);
                        }
                    });
                }
            }
        });
    }
}

impl Setup {
    fn choose_install(&mut self, ui: &mut Ui<'_>) {
        ui.text("Dobla al español los videos de Oracle MyLearn, todo en tu computadora. Se instala solo para tu usuario; no hace falta ser administrador.")
            .muted();
        if !install::has_payload() {
            ui.alert("Genéralo con tools/build-installer.ps1.").danger().title("Este instalador está vacío");
            return;
        }
        ui.card().p(16).gap(8).children(|ui| {
            ui.text("Programa").font_semibold();
            ui.text(self.dir.display()).mono().text_sm();
            if ui.button("Cambiar…").icon(IconName::FolderOpen).outline().small().clicked() {
                ui.show_file_dialog("dir", FileDialog::open_folder().title("¿Dónde instalar Colomboracle?"));
            }
        });
        if let Some([p]) = ui.file_dialog_result("dir") {
            self.dir = if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("Colomboracle")) {
                p.clone()
            } else {
                p.join("Colomboracle")
            };
        }
        ui.card().p(16).gap(8).children(|ui| {
            ui.text("Modelos de IA (pueden ocupar 10–20 GB)").font_semibold();
            ui.text(self.models_dir.display()).mono().text_sm();
            if ui.button("Cambiar…").icon(IconName::FolderOpen).outline().small().clicked() {
                ui.show_file_dialog("models", FileDialog::open_folder().title("¿Dónde guardar los modelos?"));
            }
            ui.text("Si ya tienes modelos en otra carpeta, puedes moverlos después desde la app (Modelos).").muted().text_sm();
        });
        if let Some([p]) = ui.file_dialog_result("models") {
            self.models_dir = p.clone();
        }
        ui.checkbox(&mut self.desktop, "Crear acceso directo en el escritorio");
        ui.checkbox(&mut self.extension, "Instalar la extensión de Chrome al terminar");
        ui.row().gap(8).children(|ui| {
            if ui.button("Instalar").icon(IconName::Download).primary().clicked() {
                self.start(ui);
            }
            if ui.button("Cancelar").ghost().clicked() {
                std::process::exit(0);
            }
        });
    }

    fn done_install(&mut self, ui: &mut Ui<'_>) {
        ui.alert("Colomboracle quedó instalado.").success();
        if self.extension {
            ui.card().p(16).gap(6).children(|ui| {
                ui.text("Último paso: cargar la extensión en Chrome").font_semibold();
                for s in [
                    "1. En la pestaña chrome://extensions que se abrió, activa «Modo de desarrollador».",
                    "2. Pulsa «Cargar descomprimida» y elige esta carpeta:",
                ] {
                    ui.text(s).text_sm();
                }
                let ext = install::extension_dir().map(|p| p.display().to_string()).unwrap_or_default();
                ui.text(&ext).mono().text_sm().selectable();
                ui.row().gap(8).children(|ui| {
                    if ui.button("Copiar ruta").icon(IconName::Copy).outline().small().clicked() {
                        ui.copy_text(&ext);
                        ui.toast("Ruta copiada");
                    }
                });
                ui.text("3. Listo. Si algún día falla, ve a Colomboracle → Acerca de → Reinstalar extensión.").text_sm();
            });
        }
        ui.row().gap(8).children(|ui| {
            if ui.button("Abrir Colomboracle").icon(IconName::Play).primary().clicked() {
                install::launch(&self.dir);
                std::process::exit(0);
            }
            if ui.button("Cerrar").ghost().clicked() {
                std::process::exit(0);
            }
        });
    }

    fn choose_uninstall(&mut self, ui: &mut Ui<'_>) {
        ui.text(format!("Se quitará el programa de {}", self.dir.display())).muted();
        let label = format!("Borrar también los modelos descargados ({})", self.models_dir.display());
        ui.checkbox(&mut self.remove_models, label);
        if self.remove_models {
            ui.alert("Tendrías que volver a descargarlos (varios GB). Exporta un .zip antes desde la app si quieres conservarlos.").warning().title("Los modelos se borran de forma permanente");
        }
        ui.row().gap(8).children(|ui| {
            if ui.button("Desinstalar").icon(IconName::Trash).danger().clicked() {
                self.start(ui);
            }
            if ui.button("Cancelar").ghost().clicked() {
                std::process::exit(0);
            }
        });
    }
}

fn window_icon() -> Option<cpui::Bitmap> {
    cpui::Bitmap::from_rgba(64, 64, include_bytes!("../../../assets/icon/icon-64.rgba").to_vec())
}

fn main() -> Result<(), cpui::Error> {
    let me = std::env::current_exe().ok();
    let uninstall = std::env::args().any(|a| a == "--uninstall")
        || me.as_ref().and_then(|p| p.file_name()).is_some_and(|n| n.eq_ignore_ascii_case(install::UNINSTALL_EXE));
    let mut dark = Theme::dark().with_accent(Color::hex(RED));
    dark.background = Color::hex(0x0C1633);
    dark.surface = Color::hex(0x16224A);
    dark.border = Color::hex(0x2A3A6B);
    dark.foreground = Color::hex(0xF5F7FF);
    dark.muted_foreground = Color::hex(0xB9C2E0);
    let mut options = Options::new(if uninstall { "Desinstalar Colomboracle" } else { "Instalar Colomboracle" })
        .size(640, 600)
        .resizable(false)
        .appearance(Appearance::Dark)
        .themes(Theme::light().with_accent(Color::hex(RED)), dark);
    if let Some(icon) = window_icon() {
        options = options.icon(icon);
    }
    cpui::run(options, Setup::new(uninstall))
}
