//! Colomboracle audio library.
//!
//! Every finished dub (or an MP3 the user assigns by hand) is stored once per video as
//! `<Course>/<Course - Module - Video>.mp3`, tagged with the video's id, and indexed in
//! `library.json`. A video that already has an audio is never dubbed again. Audios can
//! be exported to a zip (everything, or one course) and imported on another PC.

pub mod ffmpeg;
pub mod library;
pub mod sample;
mod tag;

pub use library::{Entry, ImportReport, Library, Source};

use serde::{Deserialize, Serialize};

/// Which video an audio belongs to.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct VideoMeta {
    /// Stable id, e.g. `bc:6398574799112` (Brightcove video id).
    pub media_id: String,
    #[serde(default)]
    pub course: String,
    #[serde(default)]
    pub module: String,
    #[serde(default)]
    pub video: String,
    #[serde(default)]
    pub page_url: String,
}

impl VideoMeta {
    /// `Course - Module - Video`, skipping empty parts; falls back to the media id.
    pub fn display_name(&self) -> String {
        let parts: Vec<&str> = [&self.course, &self.module, &self.video]
            .into_iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .collect();
        if parts.is_empty() { self.media_id.clone() } else { parts.join(" - ") }
    }

    pub fn course_or_default(&self) -> String {
        let c = self.course.trim();
        if c.is_empty() { "Sin curso".into() } else { c.into() }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("{0}: {1}")]
    Io(String, #[source] std::io::Error),
    #[error("invalid: {0}")]
    Invalid(String),
    #[error("ffmpeg not found")]
    NoFfmpeg,
    #[error("ffmpeg failed: {0}")]
    Ffmpeg(String),
    #[error("checksum mismatch for {0}")]
    Checksum(String),
    #[error("tagging failed: {0}")]
    Tag(String),
}

pub(crate) fn io_err(ctx: impl std::fmt::Display) -> impl FnOnce(std::io::Error) -> Error {
    move |e| Error::Io(ctx.to_string(), e)
}

/// Make a string safe as a Windows file or folder name.
pub fn safe_file_name(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => out.push(' '),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    let collapsed = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut t: String = collapsed.trim_matches(|c: char| c == '.' || c == ' ').chars().take(150).collect();
    t = t.trim_end_matches(['.', ' ']).to_owned();
    if t.is_empty() {
        return "audio".into();
    }
    let upper = t.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2",
        "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.contains(&stem) {
        t.insert(0, '_');
    }
    t
}

pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc().format(&time::format_description::well_known::Rfc3339).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        let m = VideoMeta {
            media_id: "bc:1".into(),
            course: "Oracle Agentic AI Foundations".into(),
            module: "2. Introduction to AI Agents".into(),
            video: "Module Intro".into(),
            page_url: String::new(),
        };
        assert_eq!(m.display_name(), "Oracle Agentic AI Foundations - 2. Introduction to AI Agents - Module Intro");
        assert_eq!(safe_file_name("OCI: Create / Delete? <Bucket>*"), "OCI Create Delete Bucket");
        assert_eq!(safe_file_name("CON"), "_CON");
        assert_eq!(safe_file_name("..."), "audio");
        assert_eq!(VideoMeta { media_id: "bc:9".into(), ..Default::default() }.display_name(), "bc:9");
    }
}
