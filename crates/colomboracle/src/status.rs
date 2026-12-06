//! Estado screen: is everything connected, which models are loaded, what are the
//! jobs doing, and a live activity log.

use std::time::{Duration, Instant};

use cpui::{Color, IconName, Ui};

use crate::activity::{Activity, Level, Source};
use crate::appcfg::{self, AppConfig};
use crate::companion::{Companion, STEPS, ServerStatus, StepState};
use crate::models::{Models, Status, human};
use crate::theme;

pub struct StatusUi {
    show_token: bool,
    filter: Option<Source>,
    sys: Option<sysinfo::System>,
    last_sys: Option<Instant>,
    ram_used: u64,
    ram_total: u64,
    app_mem: u64,
}

impl Default for StatusUi {
    fn default() -> Self {
        Self { show_token: false, filter: None, sys: sysinfo::System::new().ok(), last_sys: None, ram_used: 0, ram_total: 0, app_mem: 0 }
    }
}

const DANGER_TEXT: u32 = 0xFF6B7D;

fn ago(t: Instant) -> String {
    let s = t.elapsed().as_secs();
    if s < 5 {
        "ahora mismo".into()
    } else if s < 120 {
        format!("hace {s} s")
    } else if s < 7200 {
        format!("hace {} min", s / 60)
    } else {
        format!("hace {} h", s / 3600)
    }
}

impl StatusUi {
    fn refresh_sys(&mut self) {
        if self.last_sys.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return;
        }
        self.last_sys = Some(Instant::now());
        let Some(sys) = self.sys.as_mut() else { return };
        sys.refresh_memory();
        self.ram_used = sys.used_memory();
        self.ram_total = sys.total_memory();
        if let Ok(pid) = sysinfo::get_current_pid() {
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
            self.app_mem = sys.process(pid).map(|p| p.memory()).unwrap_or(0);
        }
    }

    pub fn page(&mut self, ui: &mut Ui<'_>, comp: &Companion, models: Option<&Models>, log: &Activity, cfg: &mut AppConfig) {
        self.refresh_sys();
        // relative times and memory keep moving
        ui.request_repaint_after(Duration::from_secs(2));

        ui.heading("Estado");

        // ---- top row: app / extension / resources
        let server = comp.0.server.lock().unwrap().clone();
        let ext = comp.0.ext.lock().unwrap().clone();
        ui.row().w_fill().gap(12).children(|ui| {
            ui.card().p(14).gap(4).w_fill().children(|ui| {
                ui.text("App").muted().text_sm();
                match &server {
                    ServerStatus::Starting => {
                        ui.text("Iniciando…").font_semibold();
                    }
                    ServerStatus::Listening(p) => {
                        ui.text("● En línea").font_semibold().text_color(Color::hex(theme::OK));
                        ui.text(format!("127.0.0.1:{p}")).mono().text_sm();
                    }
                    ServerStatus::Failed(e) => {
                        ui.text("● Sin servidor").font_semibold().text_color(Color::hex(DANGER_TEXT));
                        ui.text(e).text_sm().muted();
                    }
                }
            });
            ui.card().p(14).gap(4).w_fill().children(|ui| {
                ui.text("Extensión de Chrome").muted().text_sm();
                let recent = ext.last_seen.is_some_and(|t| t.elapsed() < Duration::from_secs(120));
                match ext.last_seen {
                    Some(t) if recent => {
                        ui.text("● Conectada").font_semibold().text_color(Color::hex(theme::OK));
                        ui.text(format!("v{} · {}", ext.version.as_deref().unwrap_or("?"), ago(t))).text_sm();
                    }
                    Some(t) => {
                        ui.text("● Inactiva").font_semibold().text_color(Color::hex(theme::WARN));
                        ui.text(format!("Último contacto {}", ago(t))).text_sm();
                    }
                    None => {
                        ui.text("● Sin conexión aún").font_semibold().text_color(Color::hex(theme::WARN));
                        ui.text("Abre un video en MyLearn").text_sm().muted();
                    }
                }
                if ext.rejected > 0 && !recent {
                    ui.text(format!("{} intentos con código incorrecto", ext.rejected)).text_sm().text_color(Color::hex(theme::WARN));
                }
            });
            ui.card().p(14).gap(4).w_fill().children(|ui| {
                ui.text("Memoria").muted().text_sm();
                ui.text(format!("{} de {}", human(self.ram_used), human(self.ram_total))).font_semibold();
                ui.progress(self.ram_used as f64 / self.ram_total.max(1) as f64).w_fill();
                ui.text(format!("Colomboracle usa {}", human(self.app_mem))).text_sm().muted();
            });
        });

        // ---- pairing
        ui.card().p(16).gap(8).children(|ui| {
            ui.text("Emparejamiento").font_semibold();
            ui.text("Pega este código en la extensión (clic en el ícono de Colomboracle → Opciones). Sin él, la app rechaza las peticiones.")
                .text_sm()
                .muted();
            ui.row().gap(8).items_center().children(|ui| {
                let shown = if self.show_token { cfg.token.clone() } else { cfg.token.chars().map(|c| if c == '-' { '-' } else { '•' }).collect() };
                ui.text(shown).mono().font_semibold();
                let label = if self.show_token { "Ocultar" } else { "Mostrar" };
                if ui.button(label).ghost().small().clicked() {
                    self.show_token = !self.show_token;
                }
                if ui.button("Copiar").icon(IconName::Copy).outline().small().clicked() {
                    ui.copy_text(&cfg.token);
                    ui.toast("Código copiado");
                }
                if ui.button("Generar otro").ghost().small().clicked() {
                    cfg.token = appcfg::new_token();
                    let _ = cfg.save();
                    comp.set_token(cfg.token.clone());
                    log.warn(Source::App, "Se generó un código de emparejamiento nuevo; actualízalo en las opciones de la extensión.");
                }
            });
        });

        // ---- models per role
        ui.card().p(16).gap(8).children(|ui| {
            ui.text("Modelos").font_semibold();
            let roles = [
                ("asr", "Transcripción", "Se usan los subtítulos en inglés de MyLearn; Whisper queda de respaldo."),
                ("translate", "Traducción", ""),
                ("tts", "Voz", "Chatterbox / XTTS: se elige en la prueba M1."),
            ];
            for (role, label, note) in roles {
                ui.row().w_fill().gap(10).items_center().children(|ui| {
                    ui.text(label).font_medium().w(120);
                    let installed: Vec<String> = models
                        .map(|m| {
                            m.catalog
                                .models
                                .iter()
                                .filter(|s| s.role == role && matches!(m.status(&s.id), Status::Installed { .. }))
                                .map(|s| s.name.clone())
                                .collect()
                        })
                        .unwrap_or_default();
                    if installed.is_empty() {
                        ui.text("Ninguno instalado").text_sm().muted();
                    } else {
                        ui.text(installed.join(", ")).text_sm();
                    }
                    ui.spacer();
                    // No inference engine is wired up yet (M2), so nothing is in memory.
                    ui.badge("No cargado");
                });
                if !note.is_empty() {
                    ui.text(note).text_sm().muted();
                }
            }
            ui.text("Los modelos se cargan en memoria cuando llegue el motor de inferencia (M2: llama.cpp y whisper.cpp con Vulkan).")
                .text_sm()
                .muted();
        });

        // ---- jobs
        let jobs = comp.jobs();
        if !jobs.is_empty() {
            let (waiting, parked) = comp.queue_counts();
            let mut cancel: Option<String> = None;
            ui.card().p(16).gap(10).children(|ui| {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("Doblajes").font_semibold();
                    if waiting > 0 {
                        ui.badge(format!("{waiting} en cola"));
                    }
                    if parked > 0 {
                        ui.badge(format!("{parked} esperan el motor"));
                    }
                    ui.spacer();
                    if ui.button("Limpiar terminados").ghost().small().clicked() {
                        comp.clear_finished();
                    }
                });
                const SHOWN: usize = 8;
                for j in jobs.iter().rev().take(SHOWN) {
                    ui.column().gap(6).children(|ui| {
                        ui.row().w_fill().gap(8).items_center().children(|ui| {
                            ui.text(&j.title).font_medium().truncate();
                            if j.prefetch {
                                ui.badge("Anticipado");
                            }
                            ui.spacer();
                            ui.text(&j.stage).text_sm().muted();
                            if (j.state == "queued" || j.state == "waiting")
                                && ui.button("Quitar").icon(IconName::Trash).ghost().small().clicked()
                            {
                                cancel = Some(j.id.clone());
                            }
                        });
                        ui.row().gap(6).children(|ui| {
                            for (i, name) in STEPS.iter().enumerate() {
                                let (mark, color) = match j.steps[i] {
                                    StepState::Done => ("✓", Some(theme::OK)),
                                    StepState::Running => ("…", Some(theme::LENS_WHITE)),
                                    StepState::Unavailable => ("–", Some(theme::WARN)),
                                    StepState::Failed => ("✕", Some(DANGER_TEXT)),
                                    StepState::Pending => ("○", None),
                                };
                                let t = ui.text(format!("{mark} {name}")).text_sm();
                                match color {
                                    Some(c) => t.text_color(Color::hex(c)),
                                    None => t.muted(),
                                };
                            }
                        });
                        if let Some(e) = &j.error {
                            ui.text(e).text_sm().text_color(Color::hex(theme::WARN));
                        }
                    });
                }
                if jobs.len() > SHOWN {
                    ui.text(format!("y {} más…", jobs.len() - SHOWN)).text_sm().muted();
                }
            });
            if let Some(id) = cancel {
                comp.cancel(&id);
            }
        }

        // ---- activity log
        ui.card().p(16).gap(8).children(|ui| {
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("Registro de actividad").font_semibold();
                ui.spacer();
                for (label, f) in [
                    ("Todo", None),
                    ("Extensión", Some(Source::Extension)),
                    ("Transcripción", Some(Source::Transcription)),
                    ("Traducción", Some(Source::Translation)),
                    ("Voz", Some(Source::Voice)),
                    ("Sincronía", Some(Source::Sync)),
                ] {
                    let b = ui.button(label).small();
                    let b = if self.filter == f { b.primary() } else { b.ghost() };
                    if b.clicked() {
                        self.filter = f;
                    }
                }
            });
            let entries = log.snapshot();
            ui.scroll().w_fill().h(320).stick_to_end().children(|ui| {
                ui.column().w_fill().gap(4).children(|ui| {
                    let mut shown = 0;
                    for e in entries.iter().filter(|e| self.filter.is_none_or(|f| f == e.source)) {
                        shown += 1;
                        ui.row().w_fill().gap(8).children(|ui| {
                            ui.text(&e.time).mono().text_sm().muted();
                            ui.text(e.source.label()).text_sm().font_semibold().w(104);
                            let t = ui.text(&e.text).text_sm();
                            match e.level {
                                Level::Ok => t.text_color(Color::hex(theme::OK)),
                                Level::Warn => t.text_color(Color::hex(theme::WARN)),
                                Level::Error => t.text_color(Color::hex(DANGER_TEXT)),
                                Level::Info => t,
                            };
                        });
                    }
                    if shown == 0 {
                        ui.text("Nada todavía.").text_sm().muted();
                    }
                });
            });
            ui.row().gap(8).children(|ui| {
                if ui.button("Limpiar").ghost().small().clicked() {
                    log.clear();
                }
                if let Some(f) = log.file() {
                    if ui.button("Abrir archivo de registro").icon(IconName::FolderOpen).ghost().small().clicked() {
                        crate::extension::reveal(&f);
                    }
                }
            });
        });
    }
}
