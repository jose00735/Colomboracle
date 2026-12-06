// No console window when started from the Start Menu.
#![cfg_attr(not(test), windows_subsystem = "windows")]

mod activity;
mod appcfg;
mod companion;
mod extension;
mod models;
mod status;
mod theme;

use activity::{Activity, Source};
use appcfg::AppConfig;
use companion::Companion;

use cpui::{App, Appearance, Color, FileDialog, IconName, Options, Ui};
use models::{Models, Status, human};

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Estado,
    Modelos,
    Acerca,
}

struct ColomboApp {
    _rt: tokio::runtime::Runtime,
    page: Page,
    models: Result<Models, String>,
    log: Activity,
    companion: Companion,
    cfg: AppConfig,
    status: status::StatusUi,
    logo: Option<cpui::Bitmap>,
    waker_set: bool,
    move_files: bool,
    confirm_remove: Option<String>,
    /// Result of the last extension reinstall: (ok, message, folder).
    ext_result: Option<(bool, String)>,
}

impl ColomboApp {
    fn new() -> Self {
        // `--about` opens on the About screen (used by the installer's help text and for checks).
        let page = if std::env::args().any(|a| a == "--about") { Page::Acerca } else { Page::Estado };
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(3).enable_all().build().expect("tokio runtime");
        let log = Activity::new();
        log.info(Source::App, format!("Colomboracle {} iniciado.", env!("CARGO_PKG_VERSION")));
        let cfg = AppConfig::load();
        let companion = Companion::new(log.clone(), cfg.token.clone());
        companion.start(rt.handle(), cfg.port);
        let models = Models::new(rt.handle().clone()).map_err(|e| e.to_string());
        match &models {
            Ok(m) => log.info(Source::Models, format!("Carpeta de modelos: {}", m.store_root().display())),
            Err(e) => log.error(Source::Models, format!("No se pudo abrir la carpeta de modelos: {e}")),
        }
        Self {
            _rt: rt,
            page,
            models,
            log,
            companion,
            cfg,
            status: status::StatusUi::default(),
            logo: window_icon(),
            waker_set: false,
            move_files: true,
            confirm_remove: None,
            ext_result: None,
        }
    }
}

impl App for ColomboApp {
    fn ui(&mut self, ui: &mut Ui<'_>) {
        if !self.waker_set {
            self.log.set_waker(ui.waker());
        }
        if let Ok(m) = &mut self.models {
            if !self.waker_set {
                m.set_waker(ui.waker());
            }
            m.poll_folder_change();
            for n in m.take_notices() {
                if n.ok {
                    self.log.ok(Source::Models, n.text.clone());
                } else {
                    self.log.warn(Source::Models, n.text.clone());
                }
                if n.ok {
                    ui.toast(n.text).success();
                } else {
                    ui.toast(n.text).danger();
                }
            }
        }
        self.waker_set = true;

        ui.row().fill().children(|ui| {
            ui.column().w(220).h_fill().p(12).gap(2).bg_surface().children(|ui| {
                ui.row().gap(10).items_center().px(8).py(10).children(|ui| {
                    match &self.logo {
                        Some(b) => {
                            ui.image(b).w(26).h(26);
                        }
                        None => {
                            ui.icon(IconName::Globe).text_color(Color::hex(theme::SPIDER_RED));
                        }
                    }
                    ui.text("Colomboracle").font_bold();
                });
                ui.separator();
                ui.sidebar_item(&mut self.page, Page::Estado, "Estado").icon(IconName::Cpu);
                ui.sidebar_item(&mut self.page, Page::Modelos, "Modelos").icon(IconName::Package);
                ui.spacer();
                ui.sidebar_item(&mut self.page, Page::Acerca, "Acerca de").icon(IconName::Info);
            });
            ui.scroll().fill().children(|ui| {
                ui.column().w_fill().p(24).gap(16).children(|ui| match self.page {
                    Page::Estado => {
                        let models = self.models.as_ref().ok();
                        self.status.page(ui, &self.companion, models, &self.log, &mut self.cfg)
                    }
                    Page::Modelos => self.models_page(ui),
                    Page::Acerca => self.about_page(ui),
                });
            });
        });
    }
}

impl ColomboApp {
    fn models_page(&mut self, ui: &mut Ui<'_>) {
        ui.heading("Modelos");
        let m = match &mut self.models {
            Ok(m) => m,
            Err(e) => {
                ui.alert(e.as_str()).danger().title("No se pudo abrir la carpeta de modelos");
                return;
            }
        };
        ui.text("Las descargas se pueden pausar y continúan donde quedaron, aunque se corte la red o cierres la app.")
            .muted();

        // Storage folder + backup.
        ui.card().p(16).gap(10).children(|ui| {
            ui.text("Carpeta de modelos").font_semibold();
            ui.text(m.store_root().display()).mono().text_sm().selectable();
            ui.row().gap(8).items_center().children(|ui| {
                let busy = m.any_active();
                if ui.button("Cambiar carpeta…").icon(IconName::FolderOpen).outline().disabled(busy).clicked() {
                    ui.show_file_dialog("models-dir", FileDialog::open_folder().title("Elige dónde guardar los modelos"));
                }
                ui.checkbox(&mut self.move_files, "Mover los modelos que ya tengo");
            });
            ui.row().gap(8).children(|ui| {
                let busy = m.op().is_some();
                if ui.button("Exportar a .zip…").icon(IconName::Archive).outline().disabled(busy).clicked() {
                    let name = format!("colomboracle-modelos-{}.zip", today());
                    ui.show_file_dialog(
                        "export",
                        FileDialog::save_file().title("Exportar modelos").file_name(name).filter("Zip", &["zip"]),
                    );
                }
                if ui.button("Importar .zip…").icon(IconName::Upload).outline().disabled(busy).clicked() {
                    ui.show_file_dialog(
                        "import",
                        FileDialog::open_files().title("Importar modelos").filter("Zip", &["zip"]),
                    );
                }
            });
            if let Some(op) = m.op() {
                ui.row().gap(8).items_center().children(|ui| {
                    ui.spinner();
                    ui.text(op).text_sm();
                    if ui.button("Cancelar").ghost().small().clicked() {
                        m.cancel_op();
                    }
                });
            }
        });
        if let Some([p]) = ui.file_dialog_result("models-dir") {
            let p = p.clone();
            m.change_folder(p, self.move_files);
        }
        if let Some([p]) = ui.file_dialog_result("export") {
            let mut p = p.clone();
            if p.extension().is_none() {
                p.set_extension("zip");
            }
            m.export(p);
        }
        if let Some(paths) = ui.file_dialog_result("import") {
            for p in paths.to_vec() {
                m.import(p);
            }
        }

        let specs = m.catalog.models.clone();
        for spec in &specs {
            let status = m.status(&spec.id);
            let total: u64 = spec.files.iter().map(|f| f.size).sum();
            ui.card().p(16).gap(8).children(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text(&spec.name).font_semibold();
                    ui.badge(role_label(&spec.role));
                    ui.spacer();
                    ui.text(human(total)).muted().text_sm();
                });
                match &status {
                    Status::NotDownloaded => {
                        ui.text("No descargado").muted().text_sm();
                    }
                    Status::Starting => {
                        ui.row().gap(8).items_center().children(|ui| {
                            ui.spinner();
                            ui.text("Conectando…").text_sm();
                        });
                    }
                    Status::Paused { done, total } => {
                        ui.progress(*done as f64 / (*total).max(1) as f64).w_fill();
                        ui.text(format!("En pausa: {} de {}", human(*done), human(*total))).muted().text_sm();
                    }
                    Status::Downloading { done, total, bps, note } => {
                        ui.progress(*done as f64 / (*total).max(1) as f64).w_fill();
                        let eta = if *bps > 0 { format!(" · faltan {}", eta(total - done, *bps)) } else { String::new() };
                        ui.text(format!(
                            "{:.1}% · {} de {} · {}/s{eta}",
                            *done as f64 * 100.0 / (*total).max(1) as f64,
                            human(*done),
                            human(*total),
                            human(*bps)
                        ))
                        .text_sm();
                        if let Some(n) = note {
                            ui.text(n).text_sm().text_color(Color::hex(theme::WARN));
                        }
                    }
                    Status::Verifying { done, total } => {
                        ui.progress(*done as f64 / (*total).max(1) as f64).w_fill();
                        ui.text("Verificando SHA-256…").text_sm();
                    }
                    Status::Installed { source } => {
                        let how = if source == "import" { "importado" } else { "descargado" };
                        ui.text(format!("✓ Instalado ({how} y verificado)")).text_sm().text_color(Color::hex(theme::OK));
                    }
                    Status::Failed(msg) => {
                        ui.text(msg).text_sm().text_color(Color::hex(theme::WARN));
                    }
                }
                ui.row().gap(8).children(|ui| match &status {
                    Status::NotDownloaded | Status::Failed(_) => {
                        if ui.button("Descargar").icon(IconName::Download).primary().clicked() {
                            m.download(spec);
                        }
                    }
                    Status::Paused { .. } => {
                        if ui.button("Reanudar").icon(IconName::Play).primary().clicked() {
                            m.download(spec);
                        }
                        remove_button(ui, &mut self.confirm_remove, m, &spec.id, "Descartar");
                    }
                    Status::Starting | Status::Downloading { .. } => {
                        if ui.button("Pausar").icon(IconName::Pause).outline().clicked() {
                            m.pause(&spec.id);
                        }
                    }
                    Status::Verifying { .. } => {}
                    Status::Installed { .. } => remove_button(ui, &mut self.confirm_remove, m, &spec.id, "Eliminar"),
                });
            });
        }
    }

    fn about_page(&mut self, ui: &mut Ui<'_>) {
        ui.heading("Acerca de Colomboracle");
        ui.text(format!("Versión {}", env!("CARGO_PKG_VERSION"))).muted();
        ui.text(
            "Dobla al español los videos de mylearn.oracle.com en tu propia computadora: \
             transcribe, traduce dejando los términos técnicos en inglés y narra con voz femenina. \
             Nada sale de tu equipo.",
        );

        ui.card().p(16).gap(10).children(|ui| {
            ui.row().gap(8).items_center().children(|ui| {
                ui.text("Extensión de Chrome").font_semibold();
                ui.badge(format!("v{}", extension::bundled_version()));
                if extension::is_deployed() {
                    ui.badge("copiada").success();
                }
            });
            ui.text("Si el botón «Doblar al español» no aparece o algo falla, reinstálala desde aquí.")
                .muted()
                .text_sm();
            ui.row().gap(8).children(|ui| {
                if ui.button("Reinstalar extensión").icon(IconName::Download).primary().clicked() {
                    self.ext_result = Some(match extension::deploy() {
                        Ok(dir) => {
                            ui.copy_text(dir.display());
                            let opened = extension::open_chrome_extensions();
                            extension::reveal(&dir);
                            let msg = if opened {
                                "Archivos listos. Sigue estos pasos en Chrome:".to_owned()
                            } else {
                                "Archivos listos, pero no encontré Chrome. Ábrelo y ve a chrome://extensions:".to_owned()
                            };
                            (true, msg)
                        }
                        Err(e) => (false, format!("No se pudo copiar la extensión: {e}")),
                    });
                }
                if ui.button("Abrir carpeta").icon(IconName::FolderOpen).outline().clicked() {
                    extension::reveal(&extension::install_dir());
                }
                if ui.button("Copiar ruta").icon(IconName::Copy).ghost().clicked() {
                    ui.copy_text(extension::install_dir().display());
                    ui.toast("Ruta copiada");
                }
            });
            if let Some((ok, msg)) = &self.ext_result {
                if *ok {
                    ui.column().gap(4).children(|ui| {
                        ui.text(msg).font_semibold().text_sm();
                        for (i, s) in extension::STEPS.iter().enumerate() {
                            ui.text(format!("{}. {s}", i + 1)).text_sm();
                        }
                    });
                } else {
                    ui.text(msg).text_sm().text_color(Color::hex(theme::WARN));
                }
            }
            ui.separator();
            ui.text("Carpeta").muted().text_sm();
            ui.text(extension::install_dir().display()).mono().text_sm().selectable();
            ui.text("ID esperado").muted().text_sm();
            ui.text(extension::EXTENSION_ID).mono().text_sm().selectable();
        });

        ui.card().p(16).gap(6).children(|ui| {
            ui.text("Créditos y licencias").font_semibold();
            for line in [
                "Voz de referencia: «Crowdsourced high-quality Colombian Spanish speech data set» (OpenSLR 72), © Google, CC BY-SA 4.0.",
                "Modelos: Qwen3 (Apache-2.0), Gemma 3 (Gemma Terms of Use), Whisper (MIT).",
                "Interfaz: CPUI (Apache-2.0).",
                "Uso personal. Colomboracle no está afiliado a Oracle.",
            ] {
                ui.text(line).text_sm().muted();
            }
        });
    }
}

fn remove_button(ui: &mut Ui<'_>, confirm: &mut Option<String>, m: &Models, id: &str, label: &str) {
    if confirm.as_deref() == Some(id) {
        if ui.button(format!("Sí, {}", label.to_lowercase())).icon(IconName::Trash).danger().clicked() {
            m.remove(id);
            *confirm = None;
        }
        if ui.button("No").ghost().clicked() {
            *confirm = None;
        }
    } else if ui.button(label).icon(IconName::Trash).ghost().clicked() {
        *confirm = Some(id.to_owned());
    }
}

fn role_label(role: &str) -> &'static str {
    match role {
        "translate" => "Traducción",
        "asr" => "Transcripción",
        "tts" => "Voz",
        _ => "Modelo",
    }
}

fn eta(remaining: u64, bps: u64) -> String {
    let s = remaining / bps.max(1);
    if s >= 3600 {
        format!("{} h {:02} min", s / 3600, s / 60 % 60)
    } else if s >= 60 {
        format!("{} min", s / 60)
    } else {
        format!("{s} s")
    }
}

fn today() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    now.format(time::macros::format_description!("[year][month][day]")).unwrap_or_default()
}

fn window_icon() -> Option<cpui::Bitmap> {
    cpui::Bitmap::from_rgba(64, 64, include_bytes!("../../../assets/icon/icon-64.rgba").to_vec())
}

fn main() -> Result<(), cpui::Error> {
    // Used by the installer: write the extension files and open chrome://extensions.
    if std::env::args().any(|a| a == "--install-extension") {
        if let Ok(_dir) = extension::deploy() {
            extension::open_chrome_extensions();
        }
        return Ok(());
    }
    let mut options = Options::new("Colomboracle")
        .size(980, 720)
        .min_size(760, 520)
        .appearance(Appearance::Dark)
        .themes(theme::light(), theme::dark());
    if let Some(icon) = window_icon() {
        options = options.icon(icon);
    }
    cpui::run(options, ColomboApp::new())
}
