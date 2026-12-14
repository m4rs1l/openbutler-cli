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

fn executor_name() -> std::ffi::OsString {
    #[cfg(windows)]
    {
        let mut name = std::ffi::OsString::from("openbutler-executor");
        name.push(".exe");
        name
    }
    #[cfg(not(windows))]
    {
        std::ffi::OsString::from("openbutler-executor")
    }
}

fn daemon_name() -> std::ffi::OsString {
    #[cfg(windows)]
    {
        let mut name = std::ffi::OsString::from("openbutlerd");
        name.push(".exe");
        name
    }
    #[cfg(not(windows))]
    {
        std::ffi::OsString::from("openbutlerd")
    }
}

/// The global bin directory every client installer shares: the
/// install prefix's `bin`, or `~/.openbutler/bin` when no prefix
/// was chosen. This is where install-time provisioning places the
/// executor; every client probes the same path.
pub(crate) fn global_bin_dir() -> std::path::PathBuf {
    if let Some(root) = std::env::var_os("OPENBUTLER_INSTALL_DIR").filter(|v| !v.is_empty()) {
        return std::path::PathBuf::from(root).join("bin");
    }
    crate::data_dir::home_dir().join(".openbutler").join("bin")
}

/// The executor executable by the shared discovery order:
/// `OPENBUTLER_EXECUTOR` first (dev and tests), then the standalone
/// binary beside this client, then the global bin directory, then
/// the legacy daemon binary beside this client. Pure over its
/// inputs so the order is pinned without touching the process env.
pub(crate) fn resolve_executor_exe_from(
    env_override: Option<std::ffi::OsString>,
    current_exe_dir: Option<&std::path::Path>,
    global_bin: &std::path::Path,
) -> Result<std::path::PathBuf, CliError> {
    if let Some(over) = env_override {
        let path = std::path::PathBuf::from(over);
        if path.is_file() {
            return Ok(path);
        }
        return Err(CliError::Start(format!(
            "OPENBUTLER_EXECUTOR points at {}, which is not a file.",
            path.display()
        )));
    }
    let name = executor_name();
    if let Some(dir) = current_exe_dir {
        let sibling = dir.join(&name);
        if sibling.is_file() {
            return Ok(sibling);
        }
    }
    let global = global_bin.join(&name);
    if global.is_file() {
        return Ok(global);
    }
    if let Some(dir) = current_exe_dir {
        let legacy = dir.join(daemon_name());
        if legacy.is_file() {
            return Ok(legacy);
        }
    }
    Err(CliError::Start(format!(
        "No executor executable sits next to this client or in {}. Install the host package first (install.sh / install.ps1), or connect to one with `openbutler connect <address> <user>`.",
        global_bin.display()
    )))
}

/// The executor executable for this process's real environment.
pub(crate) fn resolve_executor_exe() -> Result<std::path::PathBuf, CliError> {
    let dir = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|d| d.to_path_buf()));
    resolve_executor_exe_from(
        std::env::var_os("OPENBUTLER_EXECUTOR"),
        dir.as_deref(),
        &global_bin_dir(),
    )
}

/// The argument vector for one invocation of the executor binary:
/// the legacy daemon binary takes the `executor` mode argument,
/// the standalone binary takes the flag alone. One place so the
/// relay and the spawn can never disagree about the shape.
fn invocation_args(exe: &Path, flag: Option<&str>) -> Vec<std::ffi::OsString> {
    let mut args = Vec::new();
    if exe
        .file_stem()
        .map(|stem| stem == "openbutlerd")
        .unwrap_or(false)
    {
        args.push(std::ffi::OsString::from("executor"));
    }
    if let Some(flag) = flag {
        args.push(std::ffi::OsString::from(flag));
    }
    args
}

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

/// The shared start-of-command resolution: canonical data dir plus
/// the explicit exe when given, else the installed executor binary.
fn resolve_exe(
    data_dir: &Path,
    exe: Option<&Path>,
) -> Result<(std::path::PathBuf, std::path::PathBuf), CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let exe = match exe {
        Some(exe) => exe.to_owned(),
        None => resolve_executor_exe()?,
    };
    Ok((data_dir, exe))
}

/// Start with an explicit daemon executable — the test seam (`main`
/// goes through [`start`]'s resolution).
pub async fn start_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    let (data_dir, exe) = resolve_exe(data_dir, exe)?;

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
    let (data_dir, exe) = resolve_exe(data_dir, exe)?;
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
    let (data_dir, exe) = resolve_exe(data_dir, exe)?;
    let (code, stdout, stderr) = relay(&exe, &data_dir, "--shutdown").await?;
    match code {
        Some(0) | Some(2) => Ok(stdout.trim().to_owned()),
        _ => Err(CliError::Answer(fallback_error(&stdout, &stderr))),
    }
}

/// `openbutler executor enable` — register the serve for sign-in on
/// this machine (the binary owns the registration and its sentence).
pub async fn enable(data_dir: &Path) -> Result<String, CliError> {
    enable_with(data_dir, None).await
}

/// Enable with an explicit executor executable (the test seam).
pub async fn enable_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    relay_flag(data_dir, exe, "--enable").await
}

/// `openbutler executor disable` — remove the sign-in registration.
pub async fn disable(data_dir: &Path) -> Result<String, CliError> {
    disable_with(data_dir, None).await
}

/// Disable with an explicit executor executable (the test seam).
pub async fn disable_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    relay_flag(data_dir, exe, "--disable").await
}

/// `openbutler executor update` — the binary fetches, verifies and
/// swaps itself; this client only relays (packaging spec section 8).
pub async fn update(data_dir: &Path) -> Result<String, CliError> {
    update_with(data_dir, None).await
}

/// Update with an explicit executor executable (the test seam).
pub async fn update_with(data_dir: &Path, exe: Option<&Path>) -> Result<String, CliError> {
    relay_flag(data_dir, exe, "--update").await
}

/// One verb relayed to the executor binary: its stdout is the
/// answer, its stderr the fallback — this client computes nothing.
async fn relay_flag(data_dir: &Path, exe: Option<&Path>, flag: &str) -> Result<String, CliError> {
    let exe = match exe {
        Some(exe) => exe.to_owned(),
        None => resolve_executor_exe()?,
    };
    let (code, stdout, stderr) = relay(&exe, data_dir, flag).await?;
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
    relay_argv_timeout(exe, data_dir, invocation_args(exe, Some(flag)), timeout).await
}

/// One executor-binary round trip with an explicit argv (the
/// `mcp` definition verbs): (exit code, stdout, stderr) under the
/// same relay timeout discipline as the lifecycle flags.
pub(crate) async fn relay_argv(
    exe: &Path,
    data_dir: &Path,
    args: &[String],
) -> Result<(Option<i32>, String, String), CliError> {
    let argv: Vec<std::ffi::OsString> = args.iter().map(std::ffi::OsString::from).collect();
    relay_argv_timeout(exe, data_dir, argv, RELAY_TIMEOUT).await
}

async fn relay_argv_timeout(
    exe: &Path,
    data_dir: &Path,
    argv: Vec<std::ffi::OsString>,
    timeout: std::time::Duration,
) -> Result<(Option<i32>, String, String), CliError> {
    let child = tokio::process::Command::new(exe)
        .args(&argv)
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
        .args(invocation_args(exe, None))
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn touch(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, b"x").expect("fixture file");
        path
    }

    fn exe_name(stem: &str) -> String {
        #[cfg(windows)]
        {
            format!("{stem}.exe")
        }
        #[cfg(not(windows))]
        {
            stem.to_owned()
        }
    }

    #[test]
    fn resolve_prefers_the_sibling_executor_over_global_and_legacy() {
        let root = std::env::temp_dir().join(format!("ob-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sibling_dir = root.join("sibling");
        let global_dir = root.join("global");
        std::fs::create_dir_all(&sibling_dir).unwrap();
        std::fs::create_dir_all(&global_dir).unwrap();
        let sibling = touch(&sibling_dir, &exe_name("openbutler-executor"));
        touch(&global_dir, &exe_name("openbutler-executor"));
        touch(&sibling_dir, &exe_name("openbutlerd"));
        let resolved = resolve_executor_exe_from(None, Some(&sibling_dir), &global_dir)
            .expect("sibling executor resolves");
        assert_eq!(resolved, sibling);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_falls_back_to_the_global_bin_then_legacy_daemon() {
        let root = std::env::temp_dir().join(format!("ob-resolve2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sibling_dir = root.join("sibling");
        let global_dir = root.join("global");
        std::fs::create_dir_all(&sibling_dir).unwrap();
        std::fs::create_dir_all(&global_dir).unwrap();
        let global = touch(&global_dir, &exe_name("openbutler-executor"));
        let resolved = resolve_executor_exe_from(None, Some(&sibling_dir), &global_dir)
            .expect("global executor resolves");
        assert_eq!(resolved, global);
        std::fs::remove_file(&global).unwrap();
        let legacy = touch(&sibling_dir, &exe_name("openbutlerd"));
        let resolved = resolve_executor_exe_from(None, Some(&sibling_dir), &global_dir)
            .expect("legacy daemon resolves");
        assert_eq!(resolved, legacy);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resolve_without_any_candidate_names_the_install() {
        let root = std::env::temp_dir().join(format!("ob-resolve3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let error =
            resolve_executor_exe_from(None, Some(&root), &root).expect_err("no candidate anywhere");
        assert!(
            format!("{error}").contains("Install the host package first"),
            "{error}"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn invocation_args_match_the_binary_shape() {
        use super::invocation_args;
        use std::ffi::OsString;
        let daemon_owned = exe_name("openbutlerd");
        let daemon = Path::new(&daemon_owned);
        assert_eq!(
            invocation_args(daemon, Some("--status")),
            vec![OsString::from("executor"), OsString::from("--status")]
        );
        assert_eq!(
            invocation_args(daemon, None),
            vec![OsString::from("executor")]
        );
        let standalone_owned = exe_name("openbutler-executor");
        let standalone = Path::new(&standalone_owned);
        assert_eq!(
            invocation_args(standalone, Some("--status")),
            vec![OsString::from("--status")]
        );
        assert!(invocation_args(standalone, None).is_empty());
    }

    /// A control child that never answers must come back as a bounded
    /// error, not hang the caller: the relay kills it at the timeout.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_hung_executor_control_is_bounded_by_the_relay_timeout() {
        use std::os::unix::fs::PermissionsExt;
        use std::time::Duration;

        let dir = std::env::temp_dir().join(format!(
            "ob-relay-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let script = dir.join("hung-control");
        std::fs::write(
            &script,
            "#!/bin/sh\nprintf '%s' $$ > hung.pid\nexec sleep 30\n",
        )
        .expect("script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("executable script");

        let started = std::time::Instant::now();
        let result =
            relay_with_timeout(&script, &dir, "--status", Duration::from_millis(100)).await;
        let elapsed = started.elapsed();
        let pid = std::fs::read_to_string(dir.join("hung.pid"))
            .expect("the script recorded its pid before sleeping")
            .trim()
            .to_owned();
        let _ = std::fs::remove_dir_all(&dir);

        match result {
            Ok(_) => panic!("a hung control child must not answer"),
            Err(error) => assert!(
                error.to_string().contains("did not answer within"),
                "{error}"
            ),
        }
        assert!(elapsed < Duration::from_secs(5), "relay took {elapsed:?}");
        // The bounded return is only half the contract: the child
        // itself must be dead, not abandoned to sleep on. A killed
        // child whose parent never waits lingers as a zombie, which
        // still answers `kill -0` - so the death check reads the
        // process state and treats Z as dead, like a reaped pid.
        let alive = |pid: &str| {
            std::process::Command::new("ps")
                .args(["-o", "stat=", "-p", pid])
                .output()
                .is_ok_and(|output| {
                    output.status.success()
                        && !String::from_utf8_lossy(&output.stdout)
                            .trim()
                            .starts_with('Z')
                })
        };
        let dead = (0..20).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            !alive(&pid)
        });
        assert!(dead, "hung control child {pid} survived the relay timeout");
    }
}
