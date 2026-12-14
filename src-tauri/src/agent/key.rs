//! The Claude API key, in its own file next to `config.json`
//! (`anthropic-key`), never in the config itself: the config travels (state
//! snapshots to clients, a follower adopting its leader's show, feedback
//! report bundles), and the key must not. It is typed into Settings, written
//! here, and read only by the agent; clients learn only whether one is set.

use std::fs;
use std::path::{Path, PathBuf};

const FILE: &str = "anthropic-key";

pub fn dir() -> PathBuf {
    crate::config::config_path()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// The key, if one is set.
pub fn load(dir: &Path) -> Result<Option<String>, String> {
    let path = dir.join(FILE);
    match fs::read_to_string(&path) {
        Ok(s) => {
            let key = s.trim();
            Ok((!key.is_empty()).then(|| key.to_string()))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("read {}: {e}", path.display())),
    }
}

/// Set the key, or (`None`, or blank) remove it.
pub fn store(dir: &Path, key: Option<&str>) -> Result<(), String> {
    let path = dir.join(FILE);
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => {
            if key.chars().any(char::is_whitespace) || !key.is_ascii() {
                return Err("that does not look like an API key (it has spaces or odd characters)".into());
            }
            fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
            fs::write(&path, key).map_err(|e| format!("write {}: {e}", path.display()))
        }
        None => match fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("remove {}: {e}", path.display())),
            _ => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_stored_trimmed_and_removed() {
        let dir = std::env::temp_dir().join(format!("empyrean-key-{}", uuid::Uuid::new_v4()));
        assert_eq!(load(&dir).unwrap(), None);
        store(&dir, Some("  sk-ant-test\n")).unwrap();
        assert_eq!(load(&dir).unwrap().as_deref(), Some("sk-ant-test"));
        assert!(store(&dir, Some("two words")).is_err());
        store(&dir, Some("")).unwrap();
        assert_eq!(load(&dir).unwrap(), None);
        store(&dir, None).unwrap(); // already gone: fine
        fs::remove_dir(&dir).unwrap();
    }
}
