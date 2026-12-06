//! Colomboracle model manager.
//!
//! * [`download`]: resumable, segmented, verify-on-finish downloads built for very lossy
//!   networks. State lives next to the partial file, so a download that halts (network
//!   gone, app closed, PC rebooted) continues where it stopped.
//! * [`config`]: where models are stored (user-configurable, with a safe move).
//! * [`archive`]: export installed models to a `.zip` and import them back, verified.
//! * [`store`]: the on-disk layout and the registry of installed models.

pub mod archive;
pub mod catalog;
pub mod config;
pub mod download;
mod fsutil;
pub mod store;

pub use catalog::{Catalog, FileSpec, ModelSpec};
pub use config::{DownloadSettings, Settings};
pub use store::Store;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("unknown model {0:?}")]
    UnknownModel(String),
    #[error("not enough disk space in {dir}: need {need} bytes, {free} free")]
    NoSpace { dir: String, need: u64, free: u64 },
    #[error("{0} is busy (another download, export or import is using it)")]
    Busy(String),
    #[error("checksum mismatch for {file}: expected {expected}, got {actual}")]
    Checksum { file: String, expected: String, actual: String },
    #[error("download of {file} failed permanently: {reason}")]
    Fatal { file: String, reason: String },
    #[error("gave up on {file} after {attempts} failed attempts in a row: {last}")]
    GaveUp { file: String, attempts: u32, last: String },
    #[error("cancelled")]
    Cancelled,
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

pub(crate) fn io_err(ctx: impl std::fmt::Display) -> impl FnOnce(std::io::Error) -> Error {
    move |e| Error::Io(ctx.to_string(), e)
}
