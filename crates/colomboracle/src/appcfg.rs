//! App-only settings: the local server port and the pairing code the extension must send.
//! Stored next to the model settings as `app.toml`.

use rand::Rng;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_PORT: u16 = 47800;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub port: u16,
    pub token: String,
    /// Take the Spanish script from MyLearn's Spanish captions when a video has them
    /// (fast, no GPU); otherwise always translate with the local model.
    pub spanish_from_mylearn: bool,
    /// Programs using the GPU that the user said not to ask about again (path, lowercase).
    pub rivals_never_ask: Vec<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self { port: DEFAULT_PORT, token: String::new(), spanish_from_mylearn: true, rivals_never_ask: Vec::new() }
    }
}

fn path() -> PathBuf {
    let models_cfg = colombo_models::config::config_path();
    models_cfg.parent().map(|p| p.join("app.toml")).unwrap_or_else(|| PathBuf::from("app.toml"))
}

pub fn new_token() -> String {
    const ABC: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    let mut rng = rand::rng();
    let raw: String = (0..24).map(|_| ABC[rng.random_range(0..ABC.len())] as char).collect();
    // groups of 4 are easier to compare by eye
    raw.as_bytes().chunks(4).map(|c| std::str::from_utf8(c).unwrap()).collect::<Vec<_>>().join("-")
}

impl AppConfig {
    /// Load, creating a pairing code on first run.
    pub fn load() -> Self {
        let mut c: AppConfig = std::fs::read_to_string(path()).ok().and_then(|t| toml::from_str(&t).ok()).unwrap_or_default();
        if c.token.is_empty() {
            c.token = new_token();
            let _ = c.save();
        }
        // For running a second copy (tests) next to the installed app.
        if let Some(port) = std::env::var("COLOMBORACLE_PORT").ok().and_then(|p| p.parse().ok()) {
            c.port = port;
        }
        c
    }

    pub fn save(&self) -> std::io::Result<()> {
        let p = path();
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, toml::to_string_pretty(self).map_err(std::io::Error::other)?)
    }
}
