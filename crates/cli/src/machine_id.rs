//! This machine's origin identity — the CLI's mirror of the daemon's
//! `config::machine_id` (`machine.json` in the shared data directory):
//! 32 hex characters, created on first use, stable for the life of
//! the install. The attach payload carries it as `originId` so a
//! workspace record stamps this machine as its origin.

use std::path::Path;

/// This machine's origin id: `machine.json` in the data directory,
/// created on first use and stable for the life of the install.
/// A corrupt file is regenerated and the old bytes survive as
/// `machine.json.bak` — the daemon's own `config::machine_id` does
/// exactly the same with the same file, so both sides always agree
/// on one identity per machine.
pub fn machine_id(data_dir: &Path) -> String {
    let path = data_dir.join("machine.json");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let valid = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| {
                value
                    .get("id")
                    .and_then(|id| id.as_str())
                    .map(str::to_owned)
            })
            .filter(|id| id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
        if let Some(id) = valid {
            return id;
        }
        let _ = std::fs::rename(&path, data_dir.join("machine.json.bak"));
    }
    let id = uuid::Uuid::new_v4().simple().to_string();
    let _ = std::fs::create_dir_all(data_dir);
    // Atomic temp-plus-rename: a concurrent first use (CLI and
    // executor racing to create the identity) can never observe a
    // torn file and regenerate a divergent id.
    let staging = data_dir.join("machine.json.tmp");
    if std::fs::write(&staging, serde_json::json!({ "id": id }).to_string()).is_ok() {
        let _ = std::fs::rename(&staging, &path);
    }
    id
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ob-cli-machine-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn machine_id_creates_once_and_is_stable() {
        let dir = temp_dir("stable");
        let first = super::machine_id(&dir);
        assert_eq!(first.len(), 32);
        assert!(first.bytes().all(|b| b.is_ascii_hexdigit()), "{first}");
        let second = super::machine_id(&dir);
        assert_eq!(first, second);
        let raw: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("machine.json")).unwrap())
                .expect("machine file parses");
        assert_eq!(raw["id"], first);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_machine_file_is_kept_as_bak_and_regenerated() {
        let dir = temp_dir("corrupt");
        std::fs::write(dir.join("machine.json"), "{nope").expect("corrupt fixture");
        let id = super::machine_id(&dir);
        assert_eq!(id.len(), 32);
        assert_eq!(
            std::fs::read_to_string(dir.join("machine.json.bak")).expect("bak kept"),
            "{nope"
        );
        assert_eq!(super::machine_id(&dir), id, "the regenerated id is stable");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
