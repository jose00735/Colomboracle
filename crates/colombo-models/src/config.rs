//! User settings: where models live and how hard downloads try.
//!
//! Stored in `%APPDATA%\Colomboracle\config\config.toml` (override the whole path with
//! the `COLOMBORACLE_CONFIG` environment variable).

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::{Error, fsutil, io_err};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Folder that holds every model, partial download and the registry.
    pub models_dir: PathBuf,
    pub download: DownloadSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct DownloadSettings {
    /// Parallel connections per file. Several connections keep throughput up when
    /// packet loss makes each single TCP stream crawl.
    pub connections: usize,
    /// A file is split into chunks of this size; progress is tracked per chunk.
    pub chunk_mib: u64,
    /// Abort a connection that delivers no bytes for this long, then retry.
    pub stall_timeout_secs: u64,
    pub connect_timeout_secs: u64,
    /// Durable checkpoint at least every this many MiB per connection.
    pub checkpoint_mib: u64,
    /// Backoff between retries grows up to this cap.
    pub max_backoff_secs: u64,
    /// Stop after this many failures in a row with no progress. `None` (default) means
    /// keep retrying until cancelled: the download waits out the outage and continues.
    pub give_up_after: Option<u32>,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            connections: 4,
            chunk_mib: 16,
            stall_timeout_secs: 30,
            connect_timeout_secs: 15,
            checkpoint_mib: 4,
            max_backoff_secs: 60,
            give_up_after: None,
        }
    }
}

impl DownloadSettings {
    pub fn chunk_size(&self) -> u64 {
        self.chunk_mib.clamp(1, 1024) * 1024 * 1024
    }
    pub fn stall_timeout(&self) -> Duration {
        Duration::from_secs(self.stall_timeout_secs.max(1))
    }
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout_secs.max(1))
    }
    pub fn max_backoff(&self) -> Duration {
        Duration::from_secs(self.max_backoff_secs.max(1))
    }
    pub fn checkpoint_bytes(&self) -> u64 {
        self.checkpoint_mib.clamp(1, 256) * 1024 * 1024
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self { models_dir: default_models_dir(), download: DownloadSettings::default() }
    }
}

fn project_dirs() -> Option<directories::ProjectDirs> {
    directories::ProjectDirs::from("", "", "Colomboracle")
}

/// `%LOCALAPPDATA%\Colomboracle\data\models`: local, not roaming, because models are huge.
pub fn default_models_dir() -> PathBuf {
    project_dirs()
        .map(|d| d.data_local_dir().join("models"))
        .unwrap_or_else(|| PathBuf::from("models"))
}

pub fn config_path() -> PathBuf {
    if let Some(p) = std::env::var_os("COLOMBORACLE_CONFIG") {
        return PathBuf::from(p);
    }
    project_dirs()
        .map(|d| d.config_dir().join("config.toml"))
        .unwrap_or_else(|| PathBuf::from("config.toml"))
}

impl Settings {
    /// Load from `path`, or defaults if the file doesn't exist yet.
    pub fn load(path: &Path) -> Result<Self, Error> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| Error::Invalid(format!("{}: {e}", path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(Error::Io(format!("reading {}", path.display()), e)),
        }
    }

    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io_err(format!("creating {}", dir.display())))?;
        }
        let text = toml::to_string_pretty(self).map_err(|e| Error::Invalid(e.to_string()))?;
        fsutil::atomic_write(path, text.as_bytes()).map_err(io_err(format!("writing {}", path.display())))
    }
}
