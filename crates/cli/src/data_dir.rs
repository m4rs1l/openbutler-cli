//! Data directory resolution — the CLI's copy of the daemon's two-rung
//! rule (`crate::config::data_dir` in openbutler-daemon): the environment
//! first, the platform convention second, nothing else consulted.
//!
//! It lives here because cross-repo code sharing stops at the contract:
//! `openbutler-protocol` stays pure path math and takes the directory as
//! input. The pin tests keep this copy honest against the recorded
//! platform vectors.

use std::path::{Component, Path, PathBuf};

/// Resolves the data directory: `OPENBUTLER_DATA_DIR` when set, otherwise
/// the platform default.
pub fn data_dir() -> PathBuf {
    let dir = std::env::var_os("OPENBUTLER_DATA_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(default_data_dir);
    canonical_absolute(&dir)
}

/// Whether this CLI invocation uses the standard data directory (no
/// `OPENBUTLER_DATA_DIR` override): the layout where the host owns
/// its sign-in provisioning and the control plane belongs to start.
pub(crate) fn standard_layout() -> bool {
    std::env::var_os("OPENBUTLER_DATA_DIR").is_none_or(|value| value.is_empty())
}

/// Produces a stable absolute path, canonicalizing every existing prefix.
pub fn canonical_absolute(path: &Path) -> PathBuf {
    let Ok(absolute) = std::path::absolute(path) else {
        return path.to_path_buf();
    };
    if let Ok(canonical) = absolute.canonicalize() {
        return without_windows_prefix(&canonical);
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(part) => {
                let candidate = resolved.join(part);
                resolved = without_windows_prefix(&candidate.canonicalize().unwrap_or(candidate));
            }
            Component::Prefix(_) | Component::RootDir => {
                resolved.push(component.as_os_str());
            }
        }
    }
    without_windows_prefix(&resolved)
}

#[cfg(windows)]
fn without_windows_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

#[cfg(not(windows))]
fn without_windows_prefix(path: &Path) -> PathBuf {
    path.to_path_buf()
}

fn default_data_dir() -> PathBuf {
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"));
        base.join("openbutlerd")
    }
    #[cfg(target_os = "macos")]
    {
        home_dir()
            .join("Library")
            .join("Application Support")
            .join("openbutlerd")
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join(".local").join("share"));
        base.join("openbutlerd")
    }
}

pub(crate) fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::{canonical_absolute, default_data_dir};
    use std::path::Path;

    #[test]
    fn the_default_data_directory_is_named_for_the_binary() {
        // Must match the daemon's own default: a sibling legacy
        // registration directory is never adopted by accident.
        assert_eq!(
            default_data_dir().file_name(),
            Some(std::ffi::OsStr::new("openbutlerd"))
        );
    }

    #[test]
    fn relative_and_missing_paths_resolve_to_one_absolute_directory() {
        let cwd = std::env::current_dir().unwrap();
        let resolved = canonical_absolute(Path::new("."));
        assert!(resolved.is_absolute());
        assert_eq!(resolved, canonical_absolute(&cwd));

        let missing =
            canonical_absolute(&cwd).join(format!("ob-cli-missing-{}", uuid::Uuid::new_v4()));
        let requested = missing.join("nested").join("..").join("data");
        assert_eq!(canonical_absolute(&requested), missing.join("data"));
        assert!(
            !missing.exists(),
            "resolution must not create the directory"
        );
    }

    #[cfg(windows)]
    #[test]
    fn canonical_paths_use_the_normal_windows_spelling() {
        let resolved = canonical_absolute(Path::new("."));
        assert!(resolved.is_absolute());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_child_keeps_the_canonical_parent() {
        let dir = std::env::temp_dir().join(format!("ob-cli-canonical-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::remove_dir_all(&dir);
        let real = dir.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let real = std::fs::canonicalize(&real).unwrap();
        let link = dir.join("link");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert_eq!(
            canonical_absolute(&link.join("missing")),
            real.join("missing")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
