//! `openbutler executor start|status|stop` — the origin executor's
//! lifecycle from the client side (faz8b task1).
//!
//! The CLI spawns and relays; every sentence and every decision is the
//! daemon binary's (`openbutlerd executor --status|--shutdown` answers
//! with its own copy and exit class) — this module only carries the
//! bytes, the spawn, and the readiness wait (the backend-owned rule:
//! the client computes nothing).

use std::path::Path;
use std::process::Stdio;

use crate::CliError;

/// How long `start` waits for the spawned serve to report running.
const READY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// How long one executor control round trip may take before it is
/// abandoned (and the child killed). The daemon's own control answers
/// sit well inside it (its shutdown waits at most 5 s for the serve to
/// die); the bound exists so a hung child cannot outlive every caller
/// deadline built on top of this relay.
const RELAY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// `openbutler executor start` — spawn the serve (or repeat the daemon
/// binary's refusal when one already runs) and wait until its status
/// answers running.
pub async fn start(data_dir: &Path) -> Result<String, CliError> {
    start_with(data_dir, None).await
}

/// Start with an explicit daemon executable — the test seam (`main`
/// goes through [`start`]'s resolution).
pub async fn start_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let exe = match exe {
        Some(exe) => exe.to_owned(),
        None => super::daemon::resolve_daemon_exe()?,
    };

    // One executor per data dir: the daemon binary itself decides —
    // its sentence, its exit class — so ask before spawning.
    let (code, stdout, stderr) = relay(&exe, &data_dir, "--status").await?;
    match code {
        Some(0) => {
            return Err(CliError::Answer(stdout.trim().to_owned()));
        }
        Some(2) => {}
        _ => {
            return Err(CliError::Answer(fallback_error(&stdout, &stderr)));
        }
    }

    spawn_serve(&exe, &data_dir)?;

    // Readiness is the daemon binary's own answer, never a guess from
    // a file's existence: poll `--status` until it reports running.
    let deadline = tokio::time::Instant::now() + READY_TIMEOUT;
    loop {
        let (code, stdout, _) = relay(&exe, &data_dir, "--status").await?;
        if code == Some(0) {
            return Ok(render_started(stdout.trim()));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(CliError::Start(format!(
                "The origin executor did not become ready. Its log: {}",
                data_dir.join("executor.log").display()
            )));
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// `openbutler executor status` — the daemon binary's sentence, carried
/// verbatim; exit0 (running) and exit2 (not running) are both answers,
/// anything else is a failure with its own words.
pub async fn status(data_dir: &Path) -> Result<String, CliError> {
    status_with(data_dir, None).await
}

/// Status with an explicit daemon executable — the test seam.
pub async fn status_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let exe = match exe {
        Some(exe) => exe.to_owned(),
        None => super::daemon::resolve_daemon_exe()?,
    };
    let (code, stdout, stderr) = relay(&exe, &data_dir, "--status").await?;
    match code {
        Some(0) | Some(2) => Ok(stdout.trim().to_owned()),
        _ => Err(CliError::Answer(fallback_error(&stdout, &stderr))),
    }
}

/// `openbutler executor stop` — the daemon binary signals and reports;
/// exit0 (stopped) and exit2 (was not running) are both answers.
pub async fn stop(data_dir: &Path) -> Result<String, CliError> {
    stop_with(data_dir, None).await
}

/// Stop with an explicit daemon executable — the test seam.
pub async fn stop_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let exe = match exe {
        Some(exe) => exe.to_owned(),
        None => super::daemon::resolve_daemon_exe()?,
    };
    let (code, stdout, stderr) = relay(&exe, &data_dir, "--shutdown").await?;
    match code {
        Some(0) | Some(2) => Ok(stdout.trim().to_owned()),
        _ => Err(CliError::Answer(fallback_error(&stdout, &stderr))),
    }
}

/// One `openbutlerd executor [flag]` round trip against the data dir:
/// (exit code, stdout, stderr). The daemon binary owns the copy; this
/// only moves bytes. The child runs under `RELAY_TIMEOUT`: a control
/// child that never answers is killed when the bound expires instead
/// of blocking the caller (and the readiness loop above it) forever.
async fn relay(
    exe: &Path,
    data_dir: &Path,
    flag: &str,
) -> Result<(Option<i32>, String, String), CliError> {
    relay_with_timeout(exe, data_dir, flag, RELAY_TIMEOUT).await
}

async fn relay_with_timeout(
    exe: &Path,
    data_dir: &Path,
    flag: &str,
    timeout: std::time::Duration,
) -> Result<(Option<i32>, String, String), CliError> {
    let child = tokio::process::Command::new(exe)
        .arg("executor")
        .arg(flag)
        .env("OPENBUTLER_DATA_DIR", data_dir)
        .current_dir(data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| {
            CliError::Answer(format!("Could not run the executor control: {error}"))
        })?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| {
            CliError::Answer(format!(
                "The executor control did not answer within {} seconds.",
                timeout.as_secs()
            ))
        })?
        .map_err(|error| {
            CliError::Answer(format!("Could not run the executor control: {error}"))
        })?;
    Ok((
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

/// Spawns the serve detached, its own output in `executor.log` — the
/// same mechanics as the daemon's own start (own process group, no
/// console flash).
fn spawn_serve(exe: &Path, data_dir: &Path) -> Result<(), CliError> {
    let log_path = data_dir.join("executor.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| {
            CliError::Start(format!(
                "Could not open the executor log {}: {error}",
                log_path.display()
            ))
        })?;
    let stderr_handle = log.try_clone().map_err(|error| {
        CliError::Start(format!(
            "Could not open the executor log {}: {error}",
            log_path.display()
        ))
    })?;

    let mut command = std::process::Command::new(exe);
    command
        .arg("executor")
        .env("OPENBUTLER_DATA_DIR", data_dir)
        .current_dir(data_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr_handle));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: a signal aimed at the CLI must not
        // take the executor down with it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console flash from a background service.
        command.creation_flags(0x0800_0000);
    }
    command.spawn().map_err(|error| {
        CliError::Start(format!("Could not start the origin executor: {error}"))
    })?;
    Ok(())
}

/// The failure copy when the relayed child answers with neither of its
/// two exit codes: its own stderr first, its stdout as the fallback.
fn fallback_error(stdout: &str, stderr: &str) -> String {
    let stderr = stderr.trim();
    if !stderr.is_empty() {
        return stderr.to_owned();
    }
    let stdout = stdout.trim();
    if !stdout.is_empty() {
        return stdout.to_owned();
    }
    "The origin executor control did not answer.".to_owned()
}

/// What a successful start reports: the daemon binary's own running
/// line, plus the stop hint this client owns (its verb).
fn render_started(running: &str) -> String {
    format!("{running}\nStop it with `openbutler executor stop`.")
}

#[cfg(all(test, unix))]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use std::time::Duration;

    use super::*;

    /// A control child that never answers must come back as a bounded
    /// error, not hang the caller: the relay kills it at the timeout.
    #[tokio::test]
    async fn a_hung_executor_control_is_bounded_by_the_relay_timeout() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "ob-relay-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("hung-control");
        std::fs::write(&script, "#!/bin/sh\nexec sleep 30\n").expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable script");

        let started = std::time::Instant::now();
        let result =
            relay_with_timeout(&script, &dir, "--status", Duration::from_millis(100)).await;
        let elapsed = started.elapsed();
        let _ = std::fs::remove_dir_all(&dir);

        match result {
            Ok(_) => panic!("a hung control child must not answer"),
            Err(error) => assert!(
                error.to_string().contains("did not answer within"),
                "{error}"
            ),
        }
        assert!(elapsed < Duration::from_secs(5), "relay took {elapsed:?}");
    }
}
