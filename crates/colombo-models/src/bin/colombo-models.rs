//! `colombo-models`: manage Colomboracle's local models from the terminal.
//!
//! Ctrl+C pauses a download safely; run the same command again to continue.

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use colombo_models::archive::{self, ArchiveEvent};
use colombo_models::download::{self, Downloader, Event};
use colombo_models::{Catalog, Settings, Store, config};
use tokio_util::sync::CancellationToken;

#[derive(Parser)]
#[command(name = "colombo-models", version, about = "Download, store, export and import Colomboracle models")]
struct Cli {
    /// Model catalog (default: models.toml next to the program or in the current folder).
    #[arg(long, global = true)]
    catalog: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show the settings file, the models folder and disk use.
    Config,
    /// Change where models are stored.
    SetDir {
        path: PathBuf,
        /// Move existing models and partial downloads there (verified copy across drives).
        #[arg(long = "move")]
        move_files: bool,
    },
    /// List catalog models with their status.
    List,
    /// Download (or resume) models. Ctrl+C pauses; run again to continue.
    Download {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Re-check the SHA-256 of installed models.
    Verify { ids: Vec<String> },
    /// Delete a model (finished files and partial downloads).
    Remove { id: String },
    /// Export installed models to a zip (all if none given).
    Export {
        ids: Vec<String>,
        #[arg(short, long)]
        output: PathBuf,
    },
    /// Import models from an exported zip.
    Import {
        zip: PathBuf,
        /// Reinstall even if the same model is already installed.
        #[arg(long)]
        force: bool,
    },
}

fn find_catalog(arg: Option<PathBuf>) -> Result<Catalog> {
    let candidates: Vec<PathBuf> = match arg {
        Some(p) => vec![p],
        None => {
            let mut v = vec![PathBuf::from("models.toml")];
            if let Ok(exe) = std::env::current_exe() {
                if let Some(d) = exe.parent() {
                    v.push(d.join("models.toml"));
                }
            }
            v
        }
    };
    for p in &candidates {
        if p.is_file() {
            return Catalog::load(p).with_context(|| format!("loading {}", p.display()));
        }
    }
    bail!("models.toml not found (looked in {:?}); pass --catalog", candidates)
}

fn gib(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.2} GiB", b as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.1} MiB", b as f64 / (1u64 << 20) as f64)
    }
}

fn eta(remaining: u64, bps: u64) -> String {
    if bps == 0 {
        return "--".into();
    }
    let s = remaining / bps;
    format!("{}h{:02}m{:02}s", s / 3600, s / 60 % 60, s % 60)
}

fn ctrl_c_cancels(token: CancellationToken) {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            eprintln!("\nPausing... (progress is saved)");
            token.cancel();
        }
    });
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    let cfg_path = config::config_path();
    let mut settings = Settings::load(&cfg_path)?;

    match cli.cmd {
        Cmd::Config => {
            let store = Store::open(&settings.models_dir)?;
            println!("settings file : {}", cfg_path.display());
            println!("models folder : {}", settings.models_dir.display());
            println!("used          : {}", gib(store.disk_usage()));
            println!("\n{}", toml::to_string_pretty(&settings)?);
        }
        Cmd::SetDir { path, move_files } => {
            let new = std::path::absolute(&path)?;
            if move_files {
                let old = Store::open(&settings.models_dir)?;
                println!("Moving models from {} to {} ...", old.root().display(), new.display());
                let store = tokio::task::spawn_blocking(move || old.relocate(&new)).await??;
                settings.models_dir = store.root().to_path_buf();
            } else {
                Store::open(&new)?;
                settings.models_dir = new;
            }
            settings.save(&cfg_path)?;
            println!("Models folder is now {}", settings.models_dir.display());
        }
        Cmd::List => {
            let catalog = find_catalog(cli.catalog)?;
            let store = Store::open(&settings.models_dir)?;
            for spec in &catalog.models {
                let total: u64 = spec.files.iter().map(|f| f.size).sum();
                let status = match store.get_installed(&spec.id)? {
                    Some(m) => format!("installed ({})", m.source),
                    None => {
                        let (done, total) = download::partial_progress(&store, spec);
                        if done > 0 {
                            format!("paused at {:.1}% ({} of {})", done as f64 * 100.0 / total as f64, gib(done), gib(total))
                        } else {
                            "not downloaded".into()
                        }
                    }
                };
                println!("{:28} {:>10}  {:9}  {}", spec.id, gib(total), spec.role, status);
            }
            for m in store.installed()? {
                if catalog.get(&m.id).is_none() {
                    println!("{:28} {:>10}  {:9}  installed ({}, not in catalog)", m.id, gib(m.files.iter().map(|f| f.size).sum()), m.role, m.source);
                }
            }
        }
        Cmd::Download { ids } => {
            let catalog = find_catalog(cli.catalog)?;
            let specs = ids
                .iter()
                .map(|id| catalog.get(id).cloned().with_context(|| format!("{id} is not in the catalog")))
                .collect::<Result<Vec<_>>>()?;
            let store = Store::open(&settings.models_dir)?;
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let dl = Downloader::new(store, settings.download.clone())?.with_events(tx);
            ctrl_c_cancels(dl.cancel_token());
            let printer = tokio::spawn(async move {
                let mut err = std::io::stderr();
                while let Some(e) = rx.recv().await {
                    match e {
                        Event::FileStarted { model, file, total, resumed_from } => {
                            if resumed_from > 0 {
                                eprintln!("{model}/{file}: resuming at {} of {}", gib(resumed_from), gib(total));
                            } else {
                                eprintln!("{model}/{file}: starting ({})", gib(total));
                            }
                        }
                        Event::Progress { done, total, bytes_per_sec, .. } => {
                            let _ = write!(
                                err,
                                "\r  {:5.1}%  {} / {}  {}/s  ETA {}        ",
                                done as f64 * 100.0 / total.max(1) as f64,
                                gib(done),
                                gib(total),
                                gib(bytes_per_sec),
                                eta(total - done, bytes_per_sec)
                            );
                        }
                        Event::Retrying { failures_in_row, wait, reason, .. } => {
                            eprintln!("\n  network problem ({reason}); retry #{failures_in_row} in {:.1}s", wait.as_secs_f64());
                        }
                        Event::Verifying { done, total, .. } => {
                            let _ = write!(err, "\r  verifying {:5.1}%                              ", done as f64 * 100.0 / total.max(1) as f64);
                        }
                        Event::Restarting { reason, .. } => eprintln!("\n  {reason}"),
                        Event::FileDone { model, file } => eprintln!("\n{model}/{file}: verified"),
                        Event::ModelDone { model } => eprintln!("{model}: installed"),
                    }
                }
            });
            let mut result = Ok(());
            for spec in &specs {
                if let Err(e) = dl.download_model(spec).await {
                    result = Err(e);
                    break;
                }
            }
            drop(dl);
            let _ = tokio::time::timeout(Duration::from_secs(2), printer).await;
            match result {
                Err(colombo_models::Error::Cancelled) => {
                    eprintln!("Paused. Run the same command again to continue.");
                    std::process::exit(130);
                }
                r => r?,
            }
        }
        Cmd::Verify { ids } => {
            let store = Store::open(&settings.models_dir)?;
            let ids = if ids.is_empty() { store.installed()?.into_iter().map(|m| m.id).collect() } else { ids };
            for id in ids {
                let s = store.clone();
                let id2 = id.clone();
                let r = tokio::task::spawn_blocking(move || {
                    s.verify(&id2, |f, d, t| {
                        if d % (256 << 20) < (1 << 20) {
                            eprint!("\r  {f}: {:5.1}%", d as f64 * 100.0 / t.max(1) as f64);
                        }
                    })
                })
                .await?;
                match r {
                    Ok(()) => eprintln!("\r{id}: OK                         "),
                    Err(e) => eprintln!("\r{id}: FAILED: {e}"),
                }
            }
        }
        Cmd::Remove { id } => {
            Store::open(&settings.models_dir)?.remove(&id)?;
            println!("{id} removed");
        }
        Cmd::Export { ids, output } => {
            let store = Store::open(&settings.models_dir)?;
            let cancel = CancellationToken::new();
            ctrl_c_cancels(cancel.clone());
            let out = output.clone();
            let m = tokio::task::spawn_blocking(move || {
                archive::export(&store, &ids, &out, &cancel, |e| print_archive_event(&e))
            })
            .await??;
            eprintln!("\nExported {} model(s) to {}", m.models.len(), output.display());
        }
        Cmd::Import { zip, force } => {
            let catalog = find_catalog(cli.catalog).ok();
            let store = Store::open(&settings.models_dir)?;
            let cancel = CancellationToken::new();
            ctrl_c_cancels(cancel.clone());
            let z = zip.clone();
            let ids = tokio::task::spawn_blocking(move || {
                archive::import(&store, &z, catalog.as_ref(), force, &cancel, |e| print_archive_event(&e))
            })
            .await??;
            eprintln!("\nImported {} model(s) from {}: {}", ids.len(), zip.display(), ids.join(", "));
        }
    }
    Ok(())
}

fn print_archive_event(e: &ArchiveEvent) {
    match e {
        ArchiveEvent::File { model, file, done, total } => {
            eprint!("\r  {model}/{file}: {:5.1}% of {}   ", *done as f64 * 100.0 / (*total).max(1) as f64, gib(*total));
        }
        ArchiveEvent::ModelDone { model } => eprintln!("\n{model}: done"),
        ArchiveEvent::Skipped { model, reason } => eprintln!("{model}: skipped ({reason})"),
    }
}

