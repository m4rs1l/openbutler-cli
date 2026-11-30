//! The client's own settings: what the surface remembers between runs.
//!
//! The host owns the chat; the terminal's look is the client's business, so the
//! theme lives here and not in the daemon's configuration. One small JSON file
//! beside the daemon's data, written atomically: a half-written settings file
//! would cost the operator their choice on the next start.

use std::fs;
use std::path::{Path, PathBuf};

use crate::data_dir;

/// The file the surface reads and writes.
pub fn settings_path() -> PathBuf {
    data_dir::data_dir().join("client.json")
}

/// The theme the last run chose, if the file names one.
pub fn load_theme(path: &Path) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let theme = value.get("theme")?.as_str()?.trim();
    if theme.is_empty() {
        None
    } else {
        Some(theme.to_owned())
    }
}

/// Writes the theme, keeping every other key the file holds.
pub fn save_theme(path: &Path, theme: &str) -> std::io::Result<()> {
    let mut value = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .unwrap_or_else(|| serde_json::json!({}));
    if !value.is_object() {
        value = serde_json::json!({});
    }
    if let Some(map) = value.as_object_mut() {
        map.insert(
            "theme".to_owned(),
            serde_json::Value::String(theme.to_owned()),
        );
    }
    let body = serde_json::to_vec_pretty(&value)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // Written beside the target and renamed: a reader sees the old file or the
    // new one, never half of either.
    let staging = path.with_extension("json.tmp");
    fs::write(&staging, body)?;
    fs::rename(&staging, path)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]

    use super::{load_theme, save_theme};

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("openbutler-client-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir.join("client.json")
    }

    /// A theme written once is the theme the next run reads.
    #[test]
    fn a_saved_theme_is_read_back() {
        let path = scratch("roundtrip");
        assert_eq!(load_theme(&path), None, "nothing chosen yet");
        save_theme(&path, "light").expect("the write");
        assert_eq!(load_theme(&path).as_deref(), Some("light"));
    }

    /// Writing one key keeps the others: the file is not the theme's alone.
    #[test]
    fn saving_a_theme_keeps_other_keys() {
        let path = scratch("merge");
        std::fs::write(&path, r#"{"theme":"dark","other":7}"#).expect("a seeded file");
        save_theme(&path, "system").expect("the write");
        let text = std::fs::read_to_string(&path).expect("the file");
        assert!(text.contains("\"system\""), "{text}");
        assert!(text.contains("\"other\""), "{text}");
    }

    /// A file that is not settings at all is replaced, not crashed on.
    #[test]
    fn a_broken_file_is_replaced() {
        let path = scratch("broken");
        std::fs::write(&path, "not json").expect("a seeded file");
        assert_eq!(load_theme(&path), None);
        save_theme(&path, "dark").expect("the write");
        assert_eq!(load_theme(&path).as_deref(), Some("dark"));
    }
}
