//! The model catalog (`models.toml`): what can be downloaded and how to check it.

use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::Error;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Catalog {
    #[serde(rename = "model", default)]
    pub models: Vec<ModelSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ModelSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub license: String,
    #[serde(rename = "file")]
    pub files: Vec<FileSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileSpec {
    /// File name on disk, relative to the model's folder. Must be a plain name.
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mirrors: Vec<String>,
    pub size: u64,
    /// Lowercase hex SHA-256.
    pub sha256: String,
}

impl FileSpec {
    /// Main URL followed by mirrors.
    pub fn urls(&self) -> Vec<String> {
        std::iter::once(self.url.clone()).chain(self.mirrors.iter().cloned()).collect()
    }
}

impl Catalog {
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Error::Io(format!("reading catalog {}", path.display()), e))?;
        Self::parse(&text)
    }

    pub fn parse(text: &str) -> Result<Self, Error> {
        let cat: Catalog = toml::from_str(text).map_err(|e| Error::Invalid(format!("catalog: {e}")))?;
        for m in &cat.models {
            validate_id(&m.id)?;
            for f in &m.files {
                validate_file_name(&f.name)?;
                if f.sha256.len() != 64 || !f.sha256.chars().all(|c| c.is_ascii_hexdigit()) {
                    return Err(Error::Invalid(format!("{}/{}: sha256 must be 64 hex chars", m.id, f.name)));
                }
            }
        }
        Ok(cat)
    }

    pub fn get(&self, id: &str) -> Option<&ModelSpec> {
        self.models.iter().find(|m| m.id == id)
    }
}

/// Model ids become folder names, so keep them boring.
pub fn validate_id(id: &str) -> Result<(), Error> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        && !id.starts_with('.');
    if ok { Ok(()) } else { Err(Error::Invalid(format!("bad model id {id:?}"))) }
}

/// File names must not contain separators or traversal (they also come from imported zips).
pub fn validate_file_name(name: &str) -> Result<(), Error> {
    let ok = !name.is_empty()
        && name.len() <= 200
        && !name.starts_with('.')
        && !name.contains(['/', '\\', ':', '\0'])
        && name != "..";
    if ok { Ok(()) } else { Err(Error::Invalid(format!("bad file name {name:?}"))) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal() {
        assert!(validate_file_name("../x").is_err());
        assert!(validate_file_name("a\\b").is_err());
        assert!(validate_file_name("C:x").is_err());
        assert!(validate_id("..").is_err());
        assert!(validate_file_name("model.gguf").is_ok());
    }

    #[test]
    fn parses_repo_catalog() {
        let text = include_str!("../../../models.toml");
        let cat = Catalog::parse(text).unwrap();
        assert!(cat.get("qwen3-14b-q4km").is_some());
    }
}
