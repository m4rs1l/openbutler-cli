//! `openbutler daemon <subcommand>` — host lifecycle over the local pipe.
//!
//! `status` shares the render authority with `openbutler info` (one
//! report, two spellings). `stop` fires the host's own `stop` action —
//! it acks before shutting down — and then waits for the endpoint to go
//! away. Nothing here terminates a process: this build keeps no pid
//! record, so identity can never be verified, and the timeout answer is
//! the source's refusal sentence saying exactly that.

use std::path::Path;
use std::time::Duration;

use crate::client::ClientError;
use crate::{CliError, commands};

/// Poll interval while waiting for the host to leave the endpoint (the
/// source polls `status` at 250 ms in `requireBackgroundHost`).
const POLL: Duration = Duration::from_millis(250);
/// The source's shutdown window; after it the source would verify the
/// process identity before terminating, which this build cannot do.
const STOP_TIMEOUT: Duration = Duration::from_secs(30);
/// Boot deadline before a silent child is killed (the source's
/// `DAEMON_START_TIMEOUT_MS`).
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// Backoffs between spawn attempts when a child dies transiently (the
/// source's `STARTUP_RETRY_BACKOFF_MS`: under memory pressure the first
/// spawn can lose an allocation while a retry succeeds).
const STARTUP_RETRY_BACKOFF_MS: [u64; 2] = [750, 2_000];

/// A child that died during boot: the message is shown, and `retryable`
/// is the source's transient/deterministic verdict.
struct StartupFailure {
    message: String,
    retryable: bool,
}

/// `openbutler daemon status` — the host's report, as `info` renders it.
pub async fn status(data_dir: &Path) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    commands::info::run(&data_dir, false).await
}

/// `openbutler daemon stop` — graceful stop, then wait for the endpoint.
///
/// The target follows the connection rule: the registered host when
/// there is one, this machine's host otherwise. Not running is a normal
/// answer (exit 0), a running host is asked to stop and polled until its
/// endpoint disappears, and a host that is still there after the window
/// fails with the source's refusal: there is no pid record to verify an
/// identity against, so it is never terminated blindly.
pub async fn stop(data_dir: &Path) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    let registered =
        openbutler_client::remote::load_target(&data_dir).is_ok_and(|stored| stored.is_some());
    let mut client = match crate::client::Client::connect(&data_dir).await {
        Ok(client) => client,
        Err(ClientError::Unreachable { .. }) => {
            if registered {
                return control_plane_stop(&data_dir).await;
            }
            return Ok("Background host is not running.".to_owned());
        }
        Err(error) => return Err(CliError::Client(error)),
    };
    let target = client.endpoint().to_owned();
    let pid =
        decode_status(super::call_request(&mut client, super::status_request("status")).await?)?
            .pid;
    // The host acks `stop` before it begins shutting down, so the reply
    // is read while the endpoint is still alive. A refusal is held: like
    // the source, it is only reported if the host is still there when
    // the window expires (a racing restart already answered the need).
    let ack = call_on(&mut client, "stop", None).await;
    drop(client);
    let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
    loop {
        tokio::time::sleep(POLL).await;
        match crate::client::Client::connect(&data_dir).await {
            Ok(alive) => {
                drop(alive);
            }
            Err(ClientError::Unreachable { .. }) => {
                return Ok(stop_sentence(registered, &target));
            }
            Err(error) => return Err(CliError::Client(error)),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(match ack {
                Err(error) => error,
                Ok(_) => CliError::Stop(format!(
                    "OpenButler host process {pid} did not stop. Its process identity cannot be verified, so it was not terminated."
                )),
            });
        }
    }
}

/// `openbutler daemon restart` — recycle the host.
///
/// The target follows the connection rule: a registered host is asked to
/// come back over the wire (the host relaunches itself before the ack),
/// a local host that answers is recycled the same way, and a local host
/// that is not running is started - there is nothing to stop. A
/// registered host that is down is its supervisor's job, not this
/// client's.
pub async fn restart(data_dir: &Path) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    match crate::client::Client::connect(&data_dir).await {
        Ok(client) => {
            drop(client);
            restart_with(&data_dir).await
        }
        Err(ClientError::Unreachable { .. }) => {
            if openbutler_client::remote::load_target(&data_dir)
                .is_ok_and(|stored| stored.is_some())
            {
                return control_plane_restart(&data_dir).await;
            }
            let exe = resolve_daemon_exe()?;
            let started = start_status(&data_dir, &exe, None, false).await?;
            Ok(render_restarted(started.status.pid))
        }
        Err(error) => Err(CliError::Client(error)),
    }
}

/// The dead-host door: the control plane at its pinned default answers
/// while the host itself is down. `stop` with `restart: true` is the
/// same wire rule the host's own stop arm follows - the plane stops and
/// starts the host, then hands the pid back.
async fn control_plane_restart(data_dir: &Path) -> Result<String, CliError> {
    let mut plane = match crate::client::Client::connect_control_plane(data_dir).await {
        Ok(plane) => plane,
        // The restart advice belongs to a command that has not tried
        // yet; this one already did, so the sentence names both dead
        // doors and the real recovery instead of looping back here.
        Err(ClientError::Unreachable { endpoint, .. }) => {
            return Err(CliError::Stop(format!(
                "The host is not answering and its control plane at {endpoint} is unreachable. Start the host on its machine, then try again."
            )));
        }
        Err(error) => return Err(CliError::Client(error)),
    };
    let answer = call_on(
        &mut plane,
        "stop",
        Some(("restart", serde_json::Value::Bool(true))),
    )
    .await?;
    Ok(plane_sentence(&answer))
}

/// The stop path through the same door: the plane reports a down host
/// with the ordinary sentence and a stopped host with its own - in its
/// own words, never the restart renderer's.
async fn control_plane_stop(data_dir: &Path) -> Result<String, CliError> {
    let Ok(mut plane) = crate::client::Client::connect_control_plane(data_dir).await else {
        return Ok("Background host is not running.".to_owned());
    };
    let status = match call_on(&mut plane, "status", None).await {
        Ok(status) => status,
        Err(_) => return Ok("Background host is not running.".to_owned()),
    };
    if status["running"] != serde_json::Value::Bool(true) {
        return Ok("Background host is not running.".to_owned());
    }
    let answer = call_on(&mut plane, "stop", None).await?;
    Ok(answer["sentence"]
        .as_str()
        .unwrap_or("The host stopped.")
        .to_owned())
}

/// What the control plane answered, in the client's own lifecycle words
/// when the plane carried a pid back.
fn plane_sentence(answer: &serde_json::Value) -> String {
    if let Some(pid) = answer["pid"].as_u64() {
        return render_restarted(pid as u32);
    }
    answer["sentence"]
        .as_str()
        .unwrap_or("The host restarted.")
        .to_owned()
}

/// The recycle flow for a host that answers: one connection carries the
/// restart ask, and the endpoint is polled until the replacement - which
/// the host spawns for itself before the ack - answers again.
pub async fn restart_with(data_dir: &Path) -> Result<String, CliError> {
    let data_dir = crate::data_dir::canonical_absolute(data_dir);
    // The source's first line goes out before the stop (cli-main.ts L1675).
    println!("Stopping active runs and saving sessions…");
    let mut client = crate::client::Client::connect(&data_dir).await?;
    let ack = call_on(
        &mut client,
        "stop",
        Some(("restart", serde_json::Value::Bool(true))),
    )
    .await;
    drop(client);
    let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
    loop {
        tokio::time::sleep(POLL).await;
        match crate::client::Client::connect(&data_dir).await {
            Ok(mut revived) => {
                let pid = decode_status(
                    super::call_request(&mut revived, super::status_request("restart-probe"))
                        .await?,
                )?
                .pid;
                return Ok(render_restarted(pid));
            }
            Err(ClientError::Unreachable { .. }) if tokio::time::Instant::now() < deadline => {}
            Err(ClientError::Unreachable { .. }) => {
                return Err(match ack {
                    Err(error) => error,
                    Ok(_) => CliError::Stop(
                        "The host stopped but did not come back; start it with `openbutler daemon start`."
                            .to_owned(),
                    ),
                });
            }
            Err(error) => return Err(CliError::Client(error)),
        }
    }
}

/// The source's two closing lines (cli-main.ts L1677, L1683).
fn render_restarted(pid: u32) -> String {
    format!("Background host restarted (pid {pid}).\nOpen sessions reconnect automatically.")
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
    ensure_supervise(&data_dir, exe).await?;
    let mut command = std::process::Command::new(exe);
    command.arg("run");
    // The child must resolve the same data directory this CLI resolved.
    // On the standard layout the env stays unset: the host resolves
    // the same default itself, and its boot-time provisioning (the
    // sign-in entry) fires — forcing the env would read as a custom
    // operator layout and suppress it.
    if !standard_layout() {
        command.env("OPENBUTLER_DATA_DIR", &data_dir);
    }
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
struct Started {
    status: openbutler_protocol::DaemonStatus,
    saved: Option<String>,
    was_running: bool,
}

async fn start_status(
    data_dir: &Path,
    exe: &Path,
    listen: Option<String>,
    no_listen: bool,
) -> Result<Started, CliError> {
    // The control plane belongs to start on the standard layout: it
    // is the always-on parent the host lifecycle (and the agent
    // computer) hangs off, so a start that leaves it down is a start
    // that silently loses the sandbox lifecycle.
    ensure_supervise(data_dir, exe).await?;
    // One connection carries the whole start: the probe and the write.
    // The source could probe and write without a host (its files were the
    // CLI's); here both are the daemon's, so a single socket does the run.
    let connected = match crate::client::Client::connect_local(data_dir).await {
        Ok(client) => Some(client),
        Err(ClientError::Unreachable { .. }) => None,
        Err(error) => return Err(CliError::Client(error)),
    };
    if let Some(mut client) = connected {
        let status = decode_status(
            super::call_request(&mut client, super::status_request("status")).await?,
        )?;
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
    let status =
        decode_status(super::call_request(&mut client, super::status_request("status")).await?)?;
    let saved = persist_listen_on(&mut client, listen.as_deref(), no_listen).await?;
    Ok(Started {
        status,
        saved,
        was_running: false,
    })
}

/// One request on an open connection, answered as the daemon's payload.
async fn call_on(
    client: &mut crate::client::Client,
    action: &str,
    payload: Option<(&str, serde_json::Value)>,
) -> Result<serde_json::Value, CliError> {
    let fields: Vec<(&str, serde_json::Value)> = payload.into_iter().collect();
    call_fields(client, action, fields).await
}

/// One request with any number of payload fields (the envelope flattens
/// them), answered as the daemon's payload.
pub(crate) async fn call_fields(
    client: &mut crate::client::Client,
    action: &str,
    fields: Vec<(&str, serde_json::Value)>,
) -> Result<serde_json::Value, CliError> {
    let mut request =
        openbutler_protocol::DaemonRequest::new(uuid::Uuid::new_v4().to_string(), action);
    for (key, value) in fields {
        request.payload.insert(key.to_owned(), value);
    }
    // `call_request` carries the catalog gate: one place refuses a name
    // the contract does not declare.
    super::call_request(client, request).await
}

/// Refuses a name neither this build nor the host declares. The pin is
/// the offline first answer; a fresh host catalog beats it, so a stale
/// pin never refuses an action the host actually declares (the
/// `config update` incident: the daemon had it, the frozen catalog did
/// not). With no cache the pin decides - offline help keeps working.
pub(crate) fn require_declared(action: &str) -> Result<(), CliError> {
    require_declared_at(&crate::data_dir::data_dir(), action)
}

/// The same gate against an explicit data dir (the cache lives there).
pub(crate) fn require_declared_at(data_dir: &Path, action: &str) -> Result<(), CliError> {
    if openbutler_protocol::is_known(action) {
        return Ok(());
    }
    if crate::catalog::host_declares(data_dir, action) {
        return Ok(());
    }
    Err(CliError::Answer(format!("Unknown action: {action}.")))
}

fn decode_status(result: serde_json::Value) -> Result<openbutler_protocol::DaemonStatus, CliError> {
    serde_json::from_value(result).map_err(|source| CliError::Decode {
        action: "status",
        source,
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

fn spawn_supervise(data_dir: &Path, exe: &Path) -> Result<(), CliError> {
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

async fn spawn_and_wait(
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
    command.arg("run");
    // Standard layout: no env (see run_foreground_with) — the host
    // resolves the same default and its boot provisioning fires.
    // A custom data dir is the operator's own layout and travels
    // explicitly, as before.
    if !standard_layout() {
        command.env("OPENBUTLER_DATA_DIR", &data_dir);
    }
    command.current_dir(&data_dir);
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
fn render_started(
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
async fn status_report(data_dir: &Path) -> Result<openbutler_protocol::DaemonStatus, CliError> {
    // The version this client carries rides along: the host computes the
    // skew sentence from its own build, and every client hears the same line.
    let result = commands::ask_with(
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

/// Registers the login entry that starts the host at sign-in.
///
/// The machine change is the host's (`daemon.enable`): this client asks
/// over the local pipe and prints the sentence the host answers. A quiet
/// pipe means the host is down, so it is started first - the entry being
/// registered is exactly the process that should be running anyway.
pub async fn enable(data_dir: &Path) -> Result<String, CliError> {
    let result = ask_live(data_dir, "daemon.enable").await?;
    sentence_of(result, "daemon.enable")
}

/// Removes the login entry. Idempotent: nothing to remove is still success,
/// and an entry that belongs to another command is refused by the host's
/// own guard, unchanged.
/// `openbutler daemon uninstall` - this machine's removal, in the owner's
/// order: the host must be stopped first, the control plane removes the
/// login entry and goes down with it, then the program files go (the data
/// only with `--purge`). Never starts a host to remove it.
pub async fn uninstall(data_dir: &Path, purge: bool) -> Result<String, CliError> {
    if crate::client::Client::connect_local(data_dir).await.is_ok() {
        return Err(CliError::Answer(
            "The host is still running; stop it first: openbutler daemon stop.".to_owned(),
        ));
    }
    let result = crate::uninstall::plane_uninstall(data_dir).await?;
    let sentence = sentence_of(result, "daemon.disable")?;
    let mut lines = vec![sentence];
    lines.extend(crate::uninstall::remove_files(data_dir, purge)?);
    Ok(lines.join("\n"))
}

/// `openbutler daemon update` - one synchronized call: the host checks
/// the release index now, stages a newer patch if there is one, applies
/// it to itself and answers with its own sentence (the host-side pipeline
/// chosen deliberately - the operator never reaches for a shell).
pub async fn update(data_dir: &Path) -> Result<String, CliError> {
    let result = ask_live(data_dir, "daemon.update").await?;
    sentence_of(result, "daemon.update")
}

/// The host must answer this one: the connection rule decides first - a
/// registered host that is down is reported (never started over), an
/// unregistered machine's host is brought up, and a local-only verb keeps
/// its on-this-machine refusal.
async fn ask_live(data_dir: &Path, action: &str) -> Result<serde_json::Value, CliError> {
    let _ = crate::commands::target::connect_for(data_dir, action).await?;
    commands::ask(data_dir, action).await
}

/// The host's `{sentence}` answer, decoded to the line the client prints.
fn sentence_of(result: serde_json::Value, action: &str) -> Result<String, CliError> {
    match result.get("sentence").and_then(|value| value.as_str()) {
        Some(sentence) => Ok(sentence.to_owned()),
        None => Err(CliError::Answer(format!(
            "{action} did not carry a sentence."
        ))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod catalog_tests {
    use super::require_declared_at;

    #[test]
    fn a_declared_action_is_let_through() {
        require_declared_at(std::path::Path::new("."), "session.search")
            .expect("session.search is in the contract");
        require_declared_at(std::path::Path::new("."), "status")
            .expect("status is in the contract");
    }

    #[test]
    fn a_typo_is_refused_before_the_dial() {
        let error = require_declared_at(std::path::Path::new("."), "session.serach")
            .expect_err("a typo must not go out");
        assert!(
            error.to_string().contains("Unknown action: session.serach"),
            "the sentence names the unknown action plainly: {error}"
        );
    }

    /// The live catalog beats a stale pin: an action this build's frozen
    /// catalog does not know, but the host declares (cached from
    /// `about.report`), goes out. Without the cache the pin decides.
    #[test]
    fn the_host_catalog_beats_a_stale_pin() {
        let dir = std::env::temp_dir().join(format!("ob-catalog-gate-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let fetched_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        std::fs::write(
            dir.join("catalog.json"),
            format!(r#"{{"v":1,"fetchedAt":{fetched_at},"actions":["host.only.action"]}}"#),
        )
        .unwrap();

        assert!(
            require_declared_at(&dir, "host.only.action").is_ok(),
            "the host declares it: the pin's silence is not a refusal"
        );
        assert!(
            require_declared_at(&dir, "session.serach").is_err(),
            "neither side knows it"
        );
        assert!(
            require_declared_at(std::path::Path::new("."), "host.only.action").is_err(),
            "no cache: the pin decides"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// The stop answer names its target: a registered host says where it
/// stood, the local one keeps the source's sentence.
fn stop_sentence(registered: bool, target: &str) -> String {
    if registered {
        format!("Stopped the host on {target}.")
    } else {
        "Background host stopped.".to_owned()
    }
}

#[cfg(test)]
mod stop_sentence_tests {
    use super::stop_sentence;

    /// The two targets read differently, and the local sentence stays
    /// byte-stable (the source's wording, pinned by the e2e too).
    #[test]
    fn the_stop_answer_names_its_target() {
        assert_eq!(
            stop_sentence(false, r"\\.\pipe\openbutler-abc"),
            "Background host stopped."
        );
        assert_eq!(
            stop_sentence(
                true,
                &format!("100.64.0.5:{}", openbutler_protocol::DEFAULT_LISTEN_PORT)
            ),
            format!(
                "Stopped the host on 100.64.0.5:{}.",
                openbutler_protocol::DEFAULT_LISTEN_PORT
            )
        );
    }
}

#[cfg(test)]
mod plane_sentence_tests {
    use super::plane_sentence;
    use serde_json::json;

    /// A pid from the plane renders in the client's own lifecycle words;
    /// a sentence without one is passed through.
    #[test]
    fn the_control_plane_answer_renders_in_client_words() {
        assert_eq!(
            plane_sentence(&json!({ "pid": 4242, "sentence": "ignored" })),
            "Background host restarted (pid 4242).\nOpen sessions reconnect automatically."
        );
        assert_eq!(
            plane_sentence(&json!({ "sentence": "The host is not running." })),
            "The host is not running."
        );
        assert_eq!(plane_sentence(&json!({})), "The host restarted.");
    }
}
