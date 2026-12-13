//! Spawning the host: foreground runs, detached starts, the
//! readiness probe and the boot-failure diagnosis.

use std::path::Path;
use std::time::Duration;

use super::wire::{call_on, decode_status};
use crate::CliError;
use crate::client::ClientError;
use crate::commands::{call_request, status_request};

/// Poll interval while waiting for the host to leave the endpoint (the
/// source polls `status` at 250 ms in `requireBackgroundHost`).
pub(crate) const POLL: Duration = Duration::from_millis(250);

/// The source's shutdown window; after it the source would verify the
/// process identity before terminating, which this build cannot do.
pub(crate) const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Boot deadline before a silent child is killed (the source's
/// `DAEMON_START_TIMEOUT_MS`).
pub(crate) const START_TIMEOUT: Duration = Duration::from_secs(20);

/// Backoffs between spawn attempts when a child dies transiently (the
/// source's `STARTUP_RETRY_BACKOFF_MS`: under memory pressure the first
/// spawn can lose an allocation while a retry succeeds).
pub(crate) const STARTUP_RETRY_BACKOFF_MS: [u64; 2] = [750, 2_000];

/// A child that died during boot: the message is shown, and `retryable`
/// is the source's transient/deterministic verdict.
pub(crate) struct StartupFailure {
    pub(crate) message: String,
    pub(crate) retryable: bool,
}

/// `openbutler daemon run` — the host in the foreground.
///
/// Source: `runDaemonProcess` (daemon.ts L607, read 2026-11-24). In this
/// split-binary stack the host is its own executable: the CLI runs it with
/// inherited stdio and hands back its exit status. The start lock, the
/// listener validation and the serve loop all stay daemon-side, so a
/// second foreground host gets the daemon's own refusal sentence on stderr
/// and this process exits with the daemon's code.
pub async fn run_foreground(
    data_dir: &Path,
    listen: Option<String>,
    no_listen: bool,
) -> Result<i32, CliError> {
    let exe = resolve_daemon_exe()?;
    ensure_supervise(data_dir, &exe).await?;
    run_foreground_with(data_dir, &exe, listen, no_listen).await
}

/// Foreground run with an explicit executable (the test seam).
pub async fn run_foreground_with(
    data_dir: &Path,
    exe: &Path,
    listen: Option<String>,
    no_listen: bool,
) -> Result<i32, CliError> {
    use std::process::Stdio;
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let mut command = std::process::Command::new(exe);
    command.arg("run");
    // The child must resolve the same data directory this CLI resolved.
    command.env("OPENBUTLER_DATA_DIR", &data_dir);
    if let Some(spec) = listen {
        command.arg("--listen").arg(spec);
    }
    if no_listen {
        command.arg("--no-listen");
    }
    command
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    let status = command.status().map_err(|error| {
        CliError::Start(format!(
            "Could not start the background host {}: {error}",
            exe.display()
        ))
    })?;
    // A signal-terminated child has no code; the failure class is exit 1.
    Ok(status.code().unwrap_or(1))
}

/// `openbutler daemon start` — spawn the host (or report the one that
/// is already answering) and wait until its endpoint responds.
///
/// Divergences from the source, deliberate and listed: the
/// `defaultModelReady` guard is a settings/key/catalog computation that
/// belongs daemon-side (the backend-owned rule) and this
/// build's status carries no model field yet, so start does not
/// pre-check; the `--listen` flag and its settings write land with their
/// own slices.
pub async fn start(
    data_dir: &Path,
    listen: Option<String>,
    no_listen: bool,
) -> Result<String, CliError> {
    // The connection rule decides what "start" can mean: a registered
    // host lives (and starts) on its own machine - this client only
    // points at it - so a local spawn would start the wrong thing.
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    if openbutler_client::remote::load_target(&data_dir).is_ok_and(|stored| stored.is_some()) {
        return Err(crate::commands::target::registration_refusal());
    }
    let exe = resolve_daemon_exe()?;
    // The control plane belongs to start on the standard layout: it
    // is the always-on parent the host lifecycle (and the agent
    // computer) hangs off, so a start that leaves it down is a start
    // that silently loses the sandbox lifecycle. Production entry
    // only - `start_with` stays the pure host-spawn seam tests drive.
    ensure_supervise(&data_dir, &exe).await?;
    start_with(&data_dir, &exe, listen, no_listen).await
}

/// Start with an explicit executable — the test seam for the spawn
/// paths (`main` goes through [`start`]'s resolution).
pub async fn start_with(
    data_dir: &Path,
    exe: &Path,
    listen: Option<String>,
    no_listen: bool,
) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let started = start_status(&data_dir, exe, listen, no_listen).await?;
    Ok(render_started(
        &started.status,
        started.saved.as_deref(),
        no_listen,
        started.was_running,
    ))
}

/// What a successful start found: the report, the listener this run
/// persisted, and whether the host was already answering.
pub(crate) struct Started {
    pub(crate) status: openbutler_protocol::DaemonStatus,
    pub(crate) saved: Option<String>,
    pub(crate) was_running: bool,
}

pub(crate) async fn start_status(
    data_dir: &Path,
    exe: &Path,
    listen: Option<String>,
    no_listen: bool,
) -> Result<Started, CliError> {
    // One connection carries the whole start: the probe and the write.
    // The source could probe and write without a host (its files were the
    // CLI's); here both are the daemon's, so a single socket does the run.
    let connected = match crate::client::Client::connect_local(data_dir).await {
        Ok(client) => Some(client),
        Err(ClientError::Unreachable { .. }) => None,
        Err(error) => return Err(CliError::Client(error)),
    };
    if let Some(mut client) = connected {
        let status = decode_status(call_request(&mut client, status_request("status")).await?)?;
        let saved = persist_listen_on(&mut client, listen.as_deref(), no_listen).await?;
        return Ok(Started {
            status,
            saved,
            was_running: true,
        });
    }
    std::fs::create_dir_all(data_dir).map_err(|error| {
        CliError::Start(format!(
            "Could not prepare the data directory {}: {error}",
            data_dir.display()
        ))
    })?;

    let mut attempt_index = 0usize;
    loop {
        match spawn_and_wait(data_dir, exe, listen.as_deref(), no_listen).await {
            Ok(()) => break,
            Err(failure) => {
                // The source retries only a transient failure while a
                // backoff remains; anything else is the owner's answer.
                let backoff = STARTUP_RETRY_BACKOFF_MS.get(attempt_index).copied();
                match backoff {
                    Some(milliseconds) if failure.retryable => {
                        tokio::time::sleep(Duration::from_millis(milliseconds)).await;
                        attempt_index += 1;
                    }
                    _ => return Err(CliError::Start(failure.message)),
                }
            }
        }
    }
    // The source re-reads status after readiness; a host that answered
    // the probe answers this too. The cold-start flags reached the child
    // directly, and the same value is now the saved preference so every
    // later boot binds it as well (the source persisted before spawning;
    // the write is the daemon's here, so it lands once the host answers).
    let mut client = crate::client::Client::connect_local(data_dir).await?;
    let status = decode_status(call_request(&mut client, status_request("status")).await?)?;
    let saved = persist_listen_on(&mut client, listen.as_deref(), no_listen).await?;
    Ok(Started {
        status,
        saved,
        was_running: false,
    })
}

/// Saves or clears the listener on an open connection and answers the
/// stored value (`None` when nothing was persisted this run).
async fn persist_listen_on(
    client: &mut crate::client::Client,
    listen: Option<&str>,
    clear: bool,
) -> Result<Option<String>, CliError> {
    if listen.is_none() && !clear {
        return Ok(None);
    }
    let payload = match listen {
        Some(spec) => serde_json::json!(spec),
        None => serde_json::Value::Null,
    };
    let result = call_on(client, "settings.set-listen", Some(("listen", payload))).await?;
    Ok(result
        .get("listen")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

/// Spawn the child with `daemon.log` as its output, then poll: an early
/// death is diagnosed with the log's own words, a silent child past the
/// deadline is killed so a retry never races a half-started process for
/// the endpoint.
/// Whether this CLI invocation uses the standard data directory (no
/// `OPENBUTLER_DATA_DIR` override): the layout where the host owns
/// its sign-in provisioning and the control plane belongs to start.
fn standard_layout() -> bool {
    std::env::var_os("OPENBUTLER_DATA_DIR").is_none_or(|value| value.is_empty())
}

/// The control plane is part of start on the standard layout: probe
/// it, spawn the sibling `supervise` when it is not answering, and
/// wait until it answers. A custom data dir is the operator's own
/// layout — their registration, their plane, never ours to spawn.
async fn ensure_supervise(data_dir: &Path, exe: &Path) -> Result<(), CliError> {
    if !standard_layout() {
        return Ok(());
    }
    if crate::client::Client::connect_local_plane(data_dir)
        .await
        .is_ok()
    {
        return Ok(());
    }
    spawn_supervise(data_dir, exe)?;
    for _ in 0..20 {
        if crate::client::Client::connect_local_plane(data_dir)
            .await
            .is_ok()
        {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(CliError::Start(
        "Could not start the control plane; the agent computer lifecycle needs it. \
         Start it on this machine with `openbutlerd supervise`, then try again."
            .to_owned(),
    ))
}

pub(crate) fn spawn_supervise(data_dir: &Path, exe: &Path) -> Result<(), CliError> {
    use std::process::Stdio;
    let log_path = data_dir.join("supervise.log");
    let open_log = || {
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
    };
    let log = open_log().map_err(|error| {
        CliError::Start(format!(
            "Could not open the control plane log {}: {error}",
            log_path.display()
        ))
    })?;
    let stderr_handle = log.try_clone().map_err(|error| {
        CliError::Start(format!(
            "Could not open the control plane log {}: {error}",
            log_path.display()
        ))
    })?;
    let mut command = std::process::Command::new(exe);
    command
        .arg("supervise")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr_handle));
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| CliError::Start(format!("Could not start the control plane: {error}")))
}

pub(crate) async fn spawn_and_wait(
    data_dir: &Path,
    exe: &Path,
    listen: Option<&str>,
    no_listen: bool,
) -> Result<(), StartupFailure> {
    use std::process::Stdio;

    let log_path = data_dir.join("daemon.log");
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|error| StartupFailure {
            message: format!(
                "Could not open the machine log {}: {error}",
                log_path.display()
            ),
            retryable: false,
        })?;
    let log_offset = log.metadata().map(|meta| meta.len()).unwrap_or(0);
    let stderr_handle = log.try_clone().map_err(|error| StartupFailure {
        message: format!(
            "Could not open the machine log {}: {error}",
            log_path.display()
        ),
        retryable: false,
    })?;

    let mut command = background_command(data_dir, exe, listen, no_listen);
    command
        .stdin(Stdio::null())
        .stdout(Stdio::from(log))
        .stderr(Stdio::from(stderr_handle));

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        // Its own process group: a signal aimed at the CLI must not take
        // the host down with it.
        command.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console flash from a background host (the source's windowsHide).
        command.creation_flags(0x0800_0000);
    }
    let mut child = command.spawn().map_err(|error| StartupFailure {
        message: format!("Could not start the background host: {error}"),
        retryable: false,
    })?;

    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    loop {
        if let Some(exit) = child.try_wait().map_err(|error| StartupFailure {
            message: format!("Could not watch the background host: {error}"),
            retryable: false,
        })? {
            let tail = log_tail(&log_path, log_offset);
            return Err(diagnose("host", exit.code(), &tail));
        }
        match status_report(data_dir).await {
            Ok(_) => return Ok(()),
            Err(CliError::Client(ClientError::Unreachable { .. })) => {}
            Err(error) => {
                return Err(StartupFailure {
                    message: error.to_string(),
                    retryable: false,
                });
            }
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let tail = log_tail(&log_path, log_offset);
            let mut message = format!(
                "The host did not become ready within {} seconds.",
                START_TIMEOUT.as_secs()
            );
            if !tail.is_empty() {
                message.push('\n');
                message.push_str(&tail);
            }
            return Err(StartupFailure {
                message,
                retryable: false,
            });
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The background child's command line: the host verb, the cold-start
/// preference, and the data directory this CLI resolved. The child inherits
/// the environment, so the explicit value is what keeps an overridden
/// directory authoritative - the same rule `run_foreground_with` follows.
fn background_command(
    data_dir: &Path,
    exe: &Path,
    listen: Option<&str>,
    no_listen: bool,
) -> std::process::Command {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let mut command = std::process::Command::new(exe);
    command
        .arg("run")
        .env("OPENBUTLER_DATA_DIR", &data_dir)
        .current_dir(&data_dir);
    // The cold-start preference goes straight to the child: the host's
    // write-only state is the daemon's, so the flag cannot be persisted
    // before the host exists.
    if let Some(spec) = listen {
        command.arg("--listen").arg(spec);
    } else if no_listen {
        command.arg("--no-listen");
    }
    command
}

/// The source's early-death diagnosis: an allocation failure names the
/// machine (and is retried), a fault that reproduces on every spawn is
/// answered at once, everything else retries with backoff.
fn diagnose(kind: &str, code: Option<i32>, tail: &str) -> StartupFailure {
    let exit_label = match code {
        Some(code) => format!("exit code {code}"),
        None => "unknown signal".to_owned(),
    };
    let tail_block = if tail.is_empty() {
        String::new()
    } else {
        format!("\n{tail}")
    };
    let lower = tail.to_ascii_lowercase();
    let out_of_memory = lower.contains("memory allocation of")
        || lower.contains("out of memory")
        || lower.contains("cannot allocate memory")
        || lower.contains("enomem")
        || code == Some(134);
    if out_of_memory {
        return StartupFailure {
            message: format!(
                "The {kind} exited before becoming ready ({exit_label}): the machine ran out of memory. \
                 Close other applications or enlarge the Windows pagefile, then start it again.{tail_block}"
            ),
            retryable: true,
        };
    }
    // Source patterns for a Node child, adapted for this one: module and
    // syntax faults cannot happen, a bind clash or a Rust panic can.
    let deterministic = [
        "address already in use",
        "socket address",
        "already running",
        "panicked at",
        "Usage:",
        "is not recognized",
    ]
    .iter()
    .any(|pattern| tail.contains(pattern));
    let hint = if tail.is_empty() {
        // The source's sentence, and now literally true: `logs` ships
        // in this CLI (it reads the very file the tail came from).
        "\nRead the machine log for the child's own message: openbutler logs --lines 40.".to_owned()
    } else {
        String::new()
    };
    StartupFailure {
        message: format!(
            "The {kind} exited before becoming ready ({exit_label}).{tail_block}{hint}"
        ),
        retryable: !deterministic,
    }
}

/// The source's `readDaemonLogSince`: at most the last 4000 bytes past
/// the spawn offset, trimmed, empty when the file cannot be read.
fn log_tail(path: &Path, offset: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let Ok(meta) = file.metadata() else {
        return String::new();
    };
    let size = meta.len();
    let start = offset.max(size.saturating_sub(4_000));
    let length = size - start;
    if length == 0 || file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buffer = Vec::new();
    if file.take(length).read_to_end(&mut buffer).is_err() {
        return String::new();
    }
    String::from_utf8_lossy(&buffer).trim().to_owned()
}

/// The daemon executable: `OPENBUTLER_DAEMON` first (dev and tests),
/// then the install layout where both binaries sit side by side.
pub(crate) fn resolve_daemon_exe() -> Result<std::path::PathBuf, CliError> {
    if let Some(over) = std::env::var_os("OPENBUTLER_DAEMON") {
        let path = std::path::PathBuf::from(over);
        if path.is_file() {
            return Ok(path);
        }
        return Err(CliError::Start(format!(
            "OPENBUTLER_DAEMON points at {}, which is not a file.",
            path.display()
        )));
    }
    if let Ok(current) = std::env::current_exe()
        && let Some(dir) = current.parent()
    {
        let name = std::ffi::OsString::from("openbutlerd");
        #[cfg(windows)]
        let name = {
            let mut name = name;
            name.push(".exe");
            name
        };
        let sibling = dir.join(name);
        if sibling.is_file() {
            return Ok(sibling);
        }
        return Err(CliError::Start(format!(
            "No host is running and no local daemon executable sits next to {} (looked for {}). \
             Install the host package first (install.sh / install.ps1), or connect to one with \
             `openbutler connect <address> <user>`.",
            current.display(),
            sibling.display()
        )));
    }
    Err(CliError::Start(
        "No host is running and no local daemon executable could be located. \
         Install the host package first (install.sh / install.ps1), or connect to one with \
         `openbutler connect <address> <user>`."
            .to_owned(),
    ))
}

/// The start block: the source's lines, plain (this CLI has no color
/// chrome); the `entry` line stays conditional on the daemon sending
/// one (this daemon answers `entry: null`).
pub(crate) fn render_started(
    status: &openbutler_protocol::DaemonStatus,
    listener: Option<&str>,
    cleared: bool,
    was_running: bool,
) -> String {
    let mut text = String::new();
    text.push_str("The machine custodian starts when a TUI turn arrives.");
    text.push_str(&format!("\nBackground host running (pid {}).", status.pid));
    if let Some(entry) = &status.entry {
        text.push_str(&format!("\n{:<14} {}", "entry:", entry));
    }
    // The source's positions (L1806-1810): the saved listener, the restart
    // note when the host was already up, then the cleared note.
    if let Some(spec) = listener {
        text.push_str(&format!(
            "\n{}",
            crate::ui::kv("Listener", &format!("{spec} (remote clients attach here)"))
        ));
        if was_running {
            // The source said `openbutler restart` (cli-main.ts L1808); this
            // surface has only the explicit `daemon restart`, so the hint
            // names a command that exists (a divergence, documented).
            text.push_str(&format!(
                "\n{}",
                crate::ui::info(
                    "The saved listener applies on the next `openbutler daemon restart`."
                )
            ));
        }
    }
    if cleared {
        text.push_str(&format!(
            "\n{}",
            crate::ui::info("Remote listener cleared; this host binds no listener.")
        ));
    }
    text.push_str(
        "\nIt stays alive after this terminal closes. Stop it with `openbutler daemon stop`.",
    );
    text
}

/// The host's status decoded (the render, the stop flow and the start
/// readiness probe all speak through this).
pub(crate) async fn status_report(
    data_dir: &Path,
) -> Result<openbutler_protocol::DaemonStatus, CliError> {
    // The version this client carries rides along: the host computes the
    // skew sentence from its own build, and every client hears the same line.
    let result = crate::commands::ask_with(
        data_dir,
        "status",
        (
            "clientVersion",
            serde_json::json!(env!("CARGO_PKG_VERSION")),
        ),
    )
    .await?;
    serde_json::from_value(result).map_err(|source| CliError::Decode {
        action: "status",
        source,
    })
}
