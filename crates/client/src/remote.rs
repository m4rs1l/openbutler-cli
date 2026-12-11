//! The client's storage: which host this client points to, who it signs in
//! as, and the session it signed in with — three files, deliberately apart.
//!
//! `backend.json` is the protocol-shaped target (host, port, device) and
//! carries no secret, so it can be read, copied and printed. `account.json`
//! names the username `login` presents — an identity, never a credential.
//! `credential.json` holds the session token and is written private.
//! Splitting them is what lets the target be inspectable without exposing
//! the credential, and leaves room for an OS keychain to hold only the
//! third file. Registration (target) outlives sessions; signing out removes
//! the credential only.
//!
//! The client owns all three: the daemon never reads them, and the token is
//! the client's own identity, not the host's state.

use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use openbutler_protocol::{AccountFile, BackendTarget};
use serde::{Deserialize, Serialize};

/// One stored backend: the target, plus the session that authenticates it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredBackend {
    /// Where this client points.
    pub target: BackendTarget,
    /// The session the host issued at sign-in.
    pub session: StoredSession,
}

/// The credential file: the session token, and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredSession {
    /// The session id `device list` prints.
    pub session_id: String,
    /// The token every connection presents as `auth`.
    pub token: String,
    /// When the host stops accepting it (informational: the host decides).
    pub expires_at: String,
}

/// The target file's name inside the client's data directory.
pub const BACKEND_FILE: &str = "backend.json";
/// The account file's name inside the client's data directory.
pub const ACCOUNT_FILE: &str = "account.json";
/// The credential file's name inside the client's data directory.
pub const CREDENTIAL_FILE: &str = "credential.json";

/// Refusal when a backend is registered but no session is stored: the
/// routing must stay remote (the owner pointed this client at that host),
/// and the only way forward is a sign-in, never a silent local fallback.
pub const REGISTERED_SIGNED_OUT: &str =
    "This client is registered but signed out. Run openbutler login.";

fn backend_path(data_dir: &Path) -> PathBuf {
    data_dir.join(BACKEND_FILE)
}

fn account_path(data_dir: &Path) -> PathBuf {
    data_dir.join(ACCOUNT_FILE)
}

fn credential_path(data_dir: &Path) -> PathBuf {
    data_dir.join(CREDENTIAL_FILE)
}

/// Reads the stored target only: registration, independent of any session.
///
/// `Ok(None)` means this client has never registered a host (a local-only
/// install). A file that exists but cannot be used is an error, never a
/// silent fallback: answering from a different host than the owner believes
/// is worse than a clear refusal that names the file.
pub fn load_target(data_dir: &Path) -> Result<Option<BackendTarget>, String> {
    let target_path = backend_path(data_dir);
    let raw = match fs::read_to_string(&target_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(cannot_read(&target_path, &error.to_string())),
    };
    let mut target: BackendTarget = serde_json::from_str(&raw)
        .map_err(|error| cannot_read(&target_path, &error.to_string()))?;
    // A bracketed host on disk (`[::1]`) is the same machine as the bare
    // form the parser stores today: normalize once at the read edge so
    // every comparison downstream sees one spelling.
    target.host = crate::client::normalize_host(&target.host).to_owned();
    Ok(Some(target))
}

/// Reads the stored account: `account.json` when present, otherwise the
/// username a legacy `backend.json` still carries (read-side migration —
/// the old record keeps loading and the name is taken from it once).
pub fn load_account(data_dir: &Path) -> Result<Option<AccountFile>, String> {
    let account_path = account_path(data_dir);
    match fs::read_to_string(&account_path) {
        Ok(raw) => {
            let account: AccountFile = serde_json::from_str(&raw)
                .map_err(|error| cannot_read(&account_path, &error.to_string()))?;
            Ok(Some(account))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => legacy_account(data_dir),
        Err(error) => Err(cannot_read(&account_path, &error.to_string())),
    }
}

/// The username a legacy `backend.json` (which stored the account inline)
/// still carries; `None` when there is no account anywhere.
fn legacy_account(data_dir: &Path) -> Result<Option<AccountFile>, String> {
    let target_path = backend_path(data_dir);
    let Ok(raw) = fs::read_to_string(&target_path) else {
        return Ok(None);
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return Ok(None);
    };
    match value.get("username").and_then(serde_json::Value::as_str) {
        Some(username) if !username.is_empty() => Ok(Some(AccountFile::new(
            username,
            value
                .get("savedAt")
                .and_then(serde_json::Value::as_str)
                .unwrap_or(""),
        ))),
        _ => Ok(None),
    }
}

/// Reads the stored session token only.
pub fn load_session(data_dir: &Path) -> Result<Option<StoredSession>, String> {
    let credential_path = credential_path(data_dir);
    let raw = match fs::read_to_string(&credential_path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(cannot_read(&credential_path, &error.to_string())),
    };
    let session: StoredSession = serde_json::from_str(&raw)
        .map_err(|error| cannot_read(&credential_path, &error.to_string()))?;
    Ok(Some(session))
}

/// Reads target and session together: `Ok(None)` when never registered,
/// [`REGISTERED_SIGNED_OUT`] as an error when registered but signed out.
pub fn load(data_dir: &Path) -> Result<Option<StoredBackend>, String> {
    let Some(target) = load_target(data_dir)? else {
        return Ok(None);
    };
    let Some(session) = load_session(data_dir)? else {
        return Err(REGISTERED_SIGNED_OUT.to_owned());
    };
    Ok(Some(StoredBackend { target, session }))
}

/// Writes the target file (no secret: plain write on purpose).
pub fn save_target(data_dir: &Path, target: &BackendTarget) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|error| error.to_string())?;
    let target_json = serde_json::to_string_pretty(target).map_err(|error| error.to_string())?;
    fs::write(backend_path(data_dir), format!("{target_json}\n"))
        .map_err(|error| format!("cannot write {}: {error}", backend_path(data_dir).display()))
}

/// Writes the account file (an identity, never a credential: plain write).
pub fn save_account(data_dir: &Path, account: &AccountFile) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|error| error.to_string())?;
    let account_json = serde_json::to_string_pretty(account).map_err(|error| error.to_string())?;
    fs::write(account_path(data_dir), format!("{account_json}\n"))
        .map_err(|error| format!("cannot write {}: {error}", account_path(data_dir).display()))
}

/// Writes the credential file, private (`0600` on unix, the per-user
/// data-directory ACL on Windows).
pub fn save_session(data_dir: &Path, session: &StoredSession) -> Result<(), String> {
    fs::create_dir_all(data_dir).map_err(|error| error.to_string())?;
    let session_json = serde_json::to_string_pretty(session).map_err(|error| error.to_string())?;
    write_private(
        &credential_path(data_dir),
        format!("{session_json}\n").as_bytes(),
    )
    .map_err(|error| {
        format!(
            "cannot write {}: {error}",
            credential_path(data_dir).display()
        )
    })
}

/// Writes target and credential together (the fixture path tests use).
pub fn save(
    data_dir: &Path,
    target: &BackendTarget,
    session: &StoredSession,
) -> Result<(), String> {
    save_target(data_dir, target)?;
    save_session(data_dir, session)
}

/// Removes the credential only — a sign-out: the registration and the
/// account stay. `true` when a session was there.
pub fn clear_session(data_dir: &Path) -> Result<bool, String> {
    match fs::remove_file(credential_path(data_dir)) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!(
            "cannot remove {}: {error}",
            credential_path(data_dir).display()
        )),
    }
}

/// Removes every stored file — a full forget. `true` when anything was
/// there, so the caller can say whether it forgot something or there was
/// nothing to forget.
pub fn clear(data_dir: &Path) -> Result<bool, String> {
    let mut removed = false;
    for path in [
        backend_path(data_dir),
        account_path(data_dir),
        credential_path(data_dir),
    ] {
        match fs::remove_file(&path) {
            Ok(()) => removed = true,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(format!("cannot remove {}: {error}", path.display())),
        }
    }
    Ok(removed)
}

fn cannot_read(path: &Path, reason: &str) -> String {
    format!(
        "The stored backend at {} cannot be read: {reason}. Run `openbutler connect --forget` and sign in again.",
        path.display()
    )
}

/// Writes a credential file with the platform's private mode where it exists.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        write_private_unix(path, bytes)
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;

        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        let mut file = options.open(path)?;
        file.write_all(bytes)
    }
}

#[cfg(unix)]
fn write_private_unix(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temporary = path.with_file_name(name);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut file = options.open(&temporary)?;
    let written = file
        .set_permissions(fs::Permissions::from_mode(0o600))
        .and_then(|_| file.write_all(bytes))
        .and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| fs::rename(&temporary, path));
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use openbutler_protocol::AccountFile;

    fn fresh_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ob-remote-{tag}-{}", uuid::Uuid::new_v4()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn target() -> BackendTarget {
        BackendTarget::new("100.64.0.5", 8317, "laptop", "2026-12-05T00:00:00.000Z")
    }

    fn session() -> StoredSession {
        StoredSession {
            session_id: "dev-TEST".to_owned(),
            token: "obt_test".to_owned(),
            expires_at: "2026-12-06T00:00:00.000Z".to_owned(),
        }
    }

    #[test]
    fn never_registered_reads_as_none_everywhere() {
        let dir = fresh_dir("empty");
        assert!(load_target(&dir).unwrap().is_none());
        assert!(load_session(&dir).unwrap().is_none());
        assert!(load_account(&dir).unwrap().is_none());
        assert!(load(&dir).unwrap().is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn registered_but_signed_out_routes_remote_and_refuses_with_login() {
        let dir = fresh_dir("signed-out");
        save_target(&dir, &target()).unwrap();
        // Target alone: routing sees the registration...
        assert!(load_target(&dir).unwrap().is_some());
        // ...but the pair refuses with the sign-in sentence, never a local
        // fallback and never a "cannot read" complaint about a file that
        // simply was never written.
        let error = load(&dir).unwrap_err();
        assert_eq!(error, REGISTERED_SIGNED_OUT);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn sign_out_removes_the_credential_only() {
        let dir = fresh_dir("signout");
        save_target(&dir, &target()).unwrap();
        save_account(&dir, &AccountFile::new("owner", "2026-12-05T00:00:00.000Z")).unwrap();
        save_session(&dir, &session()).unwrap();

        assert!(clear_session(&dir).unwrap());
        assert!(load_session(&dir).unwrap().is_none());
        assert!(load_target(&dir).unwrap().is_some());
        assert_eq!(
            load_account(&dir).unwrap().unwrap().username,
            "owner",
            "the account survives a sign-out"
        );
        assert!(!clear_session(&dir).unwrap(), "second sign-out is a no-op");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn forget_removes_all_three() {
        let dir = fresh_dir("forget");
        save_target(&dir, &target()).unwrap();
        save_account(&dir, &AccountFile::new("owner", "2026-12-05T00:00:00.000Z")).unwrap();
        save_session(&dir, &session()).unwrap();

        assert!(clear(&dir).unwrap());
        assert!(load_target(&dir).unwrap().is_none());
        assert!(load_account(&dir).unwrap().is_none());
        assert!(load_session(&dir).unwrap().is_none());
        assert!(!clear(&dir).unwrap(), "second forget is a no-op");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_legacy_backend_json_still_answers_with_its_username() {
        let dir = fresh_dir("legacy");
        let legacy = serde_json::json!({
            "version": 1,
            "host": "100.64.0.5",
            "port": 45280,
            "username": "olduser",
            "device": "laptop",
            "savedAt": "2026-11-27T09:00:00.000Z",
        });
        fs::write(backend_path(&dir), format!("{legacy}\n")).unwrap();

        let target = load_target(&dir).unwrap().expect("legacy target loads");
        assert_eq!(target.host, "100.64.0.5");
        let account = load_account(&dir)
            .unwrap()
            .expect("the legacy username is taken as the account");
        assert_eq!(account.username, "olduser");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bracketed_stored_host_loads_normalized() {
        let dir = fresh_dir("bracketed-host");
        let bracketed = BackendTarget::new("[::1]", 8317, "laptop", "2026-12-05T00:00:00.000Z");
        save_target(&dir, &bracketed).unwrap();
        let loaded = load_target(&dir).unwrap().expect("stored target loads");
        assert_eq!(loaded.host, "::1");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_written_account_wins_over_the_legacy_one() {
        let dir = fresh_dir("account-wins");
        let legacy = serde_json::json!({
            "version": 1,
            "host": "100.64.0.5",
            "port": 45280,
            "username": "olduser",
            "device": "laptop",
            "savedAt": "2026-11-27T09:00:00.000Z",
        });
        fs::write(backend_path(&dir), format!("{legacy}\n")).unwrap();
        save_account(
            &dir,
            &AccountFile::new("newuser", "2026-12-05T00:00:00.000Z"),
        )
        .unwrap();

        assert_eq!(
            load_account(&dir).unwrap().unwrap().username,
            "newuser",
            "account.json is authoritative once written"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
