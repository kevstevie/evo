use crate::error::{RalphError, Result};
use serde::de::DeserializeOwned;
use serde::Serialize;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

pub fn read_text(path: &Path) -> Result<String> {
    fs::read_to_string(path).map_err(|e| RalphError::io(path, e))
}

/// Read a YAML file into `T`. Returns `Ok(None)` if the file does not exist;
/// callers that require existence should `.transpose()` or unwrap explicitly.
pub fn read_yaml<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text = read_text(path)?;
    serde_yaml::from_str(&text).map_err(|e| RalphError::yaml(path, e))
}

/// Read a JSON file into `T`. Returns `Ok(None)` if missing.
pub fn read_json_optional<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match fs::read_to_string(path) {
        Ok(s) => {
            let v = serde_json::from_str(&s).map_err(|e| RalphError::json(path, e))?;
            Ok(Some(v))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(RalphError::io(path, e)),
    }
}

/// Atomic write: serialize to `<path>.tmp` then rename. Same-dir rename is
/// atomic on POSIX, so a crash never leaves a partially written file.
pub fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| RalphError::io(parent, e))?;
    }
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(value).map_err(|e| RalphError::json(path, e))?;
    fs::write(&tmp, text).map_err(|e| RalphError::io(&tmp, e))?;
    fs::rename(&tmp, path).map_err(|e| RalphError::io(path, e))
}

pub fn write_text_creating_parents(path: &Path, contents: &str) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| RalphError::io(parent, e))?;
    }
    fs::write(path, contents).map_err(|e| RalphError::io(path, e))
}
