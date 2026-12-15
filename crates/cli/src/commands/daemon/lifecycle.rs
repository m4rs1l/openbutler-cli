//! The lifecycle verbs: status, stop, restart, enable, uninstall
//! and update, over the local pipe.

use std::path::Path;

use super::spawn::{POLL, STOP_TIMEOUT, resolve_daemon_exe, start_status};
use crate::CliError;
use crate::commands::rpc::{call_on, decode_status};
use crate::commands::session::EnsureDaemon;
use crate::commands::{self, call_request, status_request};
use openbutler_client::ClientError;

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
    let mut client = match openbutler_client::Client::connect(&data_dir).await {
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
    let pid = decode_status(call_request(&mut client, status_request("status")).await?)?.pid;
    // The host acks `stop` before it begins shutting down, so the reply
    // is read while the endpoint is still alive. A refusal is held: like
    // the source, it is only reported if the host is still there when
    // the window expires (a racing restart already answered the need).
    let ack = call_on(&mut client, "stop", None).await;
    drop(client);
    let deadline = tokio::time::Instant::now() + STOP_TIMEOUT;
    loop {
        tokio::time::sleep(POLL).await;
        match openbutler_client::Client::connect(&data_dir).await {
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
    match openbutler_client::Client::connect(&data_dir).await {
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
    let mut plane = match openbutler_client::Client::connect_control_plane(data_dir).await {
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
    let Ok(mut plane) = openbutler_client::Client::connect_control_plane(data_dir).await else {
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
    let mut client = openbutler_client::Client::connect(&data_dir).await?;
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
        match openbutler_client::Client::connect(&data_dir).await {
            Ok(mut revived) => {
                let pid = decode_status(
                    call_request(&mut revived, status_request("restart-probe")).await?,
                )?
                .pid;
                return Ok(format!(
                    "Stopping active runs and saving sessions…\n{}",
                    render_restarted(pid)
                ));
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
    let result = commands::ask_with(
        data_dir,
        "status",
        (
            "clientVersion",
            serde_json::json!(env!("CARGO_PKG_VERSION")),
        ),
    )
    .await?;
    crate::visibility::persist(data_dir, &result);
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
pub async fn enable(data_dir: &Path, ensure: &dyn EnsureDaemon) -> Result<String, CliError> {
    let result = ask_live(data_dir, "daemon.enable", ensure).await?;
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
    if openbutler_client::Client::connect_local(data_dir)
        .await
        .is_ok()
    {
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

/// `openbutler update` - one synchronized call: the host checks the
/// signed manifest now, stages the whole newer set if there is one, hands
/// the swap to its apply helper and answers with its own sentence (the
/// host-side pipeline chosen deliberately - the operator never reaches
/// for a shell; this client replaces no binary itself).
pub async fn update(data_dir: &Path, ensure: &dyn EnsureDaemon) -> Result<String, CliError> {
    let result = ask_live(data_dir, "daemon.update", ensure).await?;
    sentence_of(result, "daemon.update")
}

/// The host must answer this one: the connection rule decides first - a
/// registered host that is down is reported (never started over), an
/// unregistered machine's host is brought up, and a local-only verb keeps
/// its on-this-machine refusal.
async fn ask_live(
    data_dir: &Path,
    action: &str,
    ensure: &dyn EnsureDaemon,
) -> Result<serde_json::Value, CliError> {
    let _ = crate::commands::session::connect_for(data_dir, action, ensure).await?;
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
