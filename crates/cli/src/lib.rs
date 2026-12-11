//! OpenButler command-line client.
//!
//! The CLI is a thin consumer: it derives the daemon endpoint, sends
//! envelopes from `openbutler-protocol`, and renders the state the daemon
//! computed. No rule, filter, or count is produced here.

//! the daemon through the same code these commands do, and neither crate owns the
// other.
pub use openbutler_client as client;
pub use openbutler_client::remote;
pub mod catalog;
pub mod commands;
pub mod data_dir;
pub mod machine_id;
pub mod settings;
pub mod ui;
pub mod uninstall;
pub mod visibility;

/// The surface's adapter over the client ring. Only a build that carries the
/// surface has anything to adapt.
#[cfg(feature = "tui")]
pub mod backend;

use commands::run;
use commands::session::EnsureDaemon;
#[cfg(feature = "tui")]
use std::io::IsTerminal;
use std::io::Write;

use clap::{FromArgMatches, Parser, error::ErrorKind};

/// The program name: the command tree's name and the identity line's
/// first word, from one constant.
const NAME: &str = "openbutler";

/// What `--version` prints after the program name, composed once so
/// the flag and the `client:` line can never drift apart.
pub const VERSION_IDENTITY: &str = concat!(env!("CARGO_PKG_VERSION"), " (cli)");

/// The parsed subcommand tree (`openbutler --help`).
#[derive(Debug, Parser)]
#[command(
    name = NAME,
    version = VERSION_IDENTITY,
    about = "Command-line client for the OpenButler daemon"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// List models that can call tools. `--filter`, `--limit`, `--provider`.
    #[arg(long = "list-models")]
    pub list_models: bool,
    /// Substring match on `provider/model` (with `--list-models`).
    #[arg(long, value_name = "TERM", requires = "list_models")]
    pub filter: Option<String>,
    /// Rows to show; 200 by default (with `--list-models`).
    #[arg(long, value_name = "N", requires = "list_models")]
    pub limit: Option<u32>,
    /// One provider id (with `--list-models`).
    #[arg(long, value_name = "ID", requires = "list_models")]
    pub provider: Option<String>,
}

/// The identity this client types about itself: exactly the string
/// `openbutler --version` prints, rendered by clap from the same name
/// and version constants the command tree uses - one composer, and no
/// rebuild of the command tree on the deep async path. The `info`
/// screen appends it as the `client:` line: this client names itself,
/// never shared code.
pub fn identity() -> String {
    clap::Command::new(NAME)
        .version(VERSION_IDENTITY)
        .render_version()
        .trim_end()
        .to_owned()
}

/// `openbutler backup` subcommands. Bare `backup` creates a snapshot.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum BackupCommand {
    /// List the host's snapshots, newest first.
    List,
    /// Delete one snapshot by id.
    Delete {
        /// The snapshot id `list` printed.
        id: String,
    },
    /// Restore one snapshot (the host restarts on the restored state).
    Restore {
        /// The snapshot id `list` printed.
        id: String,
    },
    /// The automatic snapshot schedule.
    Schedule {
        /// enable | disable | status
        action: String,
        /// Snapshot interval in seconds (enable only; the daemon default when omitted).
        #[arg(long, value_name = "SECONDS")]
        every: Option<u64>,
    },
}

/// `openbutler events` subcommands (cli-main.ts L1585-1610).
#[derive(Debug, Clone, clap::Subcommand)]
pub enum EventsCommand {
    /// Move a retryable event back to pending.
    Retry {
        /// The event id `events` printed.
        event_id: String,
    },
    /// Delete settled events older than a window (preview without `--yes`).
    Prune {
        /// A window like 30d, 12h, 90m, or 2w.
        #[arg(long, value_name = "DURATION")]
        older_than: String,
        /// Actually delete (preview otherwise).
        #[arg(long)]
        yes: bool,
    },
}

/// `openbutler sessions` subcommands (cli-main.ts L1465).
#[derive(Debug, Clone, clap::Subcommand)]
pub enum SessionsCommand {
    /// Delete saved sessions older than a window (preview without `--yes`).
    Prune {
        /// A window like 30d, 12h, 90m, or 2w.
        #[arg(long, value_name = "DURATION")]
        older_than: String,
        /// Actually delete (preview otherwise).
        #[arg(long)]
        yes: bool,
    },
    /// Search saved transcripts for keywords.
    Search {
        /// Two to four distinctive keywords, not a sentence.
        query: String,
        /// Maximum matches to return.
        #[arg(long)]
        limit: Option<i64>,
        /// Matches to skip, for paging.
        #[arg(long)]
        offset: Option<i64>,
        /// Also search text that came from tool output.
        #[arg(long)]
        include_outputs: bool,
        /// Print the raw answer instead of the screen.
        #[arg(long)]
        json: bool,
    },
}

/// `openbutler actions` subcommands.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ActionsCommand {
    /// Delete terminal actions older than a window (preview without `--yes`).
    Prune {
        /// A window like 30d, 12h, 90m, or 2w.
        #[arg(long, value_name = "DURATION")]
        older_than: String,
        /// Actually delete (preview otherwise).
        #[arg(long)]
        yes: bool,
    },
}

/// The S1 command set; the tree grows with each slice.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum Command {
    /// Which host this client is attached to: up or not, since when,
    /// through which door, and which client this is.
    #[command(alias = "status")]
    Info {
        /// Print the host's answer as JSON, capability keys included.
        #[arg(long)]
        json: bool,
    },
    /// Who this connection is: one line from the host; `--full` adds
    /// the keys and this client's own registration and session.
    Whoami {
        /// Add the keys, the registered target, and the session expiry.
        #[arg(long)]
        full: bool,
    },
    /// List saved sessions, or prune the ones older than a window.
    Sessions {
        #[command(subcommand)]
        command: Option<SessionsCommand>,
    },
    /// Send one request to the agent, print its answer, exit.
    Run {
        /// The request text for the agent.
        #[arg(value_name = "REQUEST")]
        request: String,
    },
    /// Control the background host: start, status, stop, restart, run it in the foreground, update, or manage the sign-in startup.
    Daemon {
        #[command(subcommand)]
        command: Option<DaemonCommand>,
    },
    /// The origin executor's background service: spawn it, report it, or stop it.
    Executor {
        #[command(subcommand)]
        command: Option<ExecutorCommand>,
    },
    /// Stop the background host (same as `openbutler daemon stop`).
    Stop,
    /// Restart the background host (same as `openbutler daemon restart`).
    Restart,
    /// Remove the installed program; the data stays unless --purge.
    Uninstall {
        /// Remove the data directory too: memories, sessions, settings.
        #[arg(long)]
        purge: bool,
        /// Report what would go, change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Skip the confirmation prompt (a terminal is required without it).
        #[arg(long)]
        force: bool,
    },
    /// List recent auto-review denials; `approve <n>` retries one exactly once.
    Approve {
        /// The number `openbutler approve` printed.
        #[arg(value_name = "N")]
        index: Option<u32>,
    },
    /// Models a tool-using turn can run on (bare `--list-models`).
    #[command(hide = true)]
    ListModels {
        /// One provider id.
        #[arg(long, value_name = "ID")]
        provider: Option<String>,
        /// Substring match on `provider/model`.
        #[arg(long, value_name = "TERM")]
        filter: Option<String>,
        /// Rows to show; 200 by default.
        #[arg(long, value_name = "N")]
        limit: Option<u32>,
    },
    /// Read the host's log: newest first, with filters and --follow.
    Log {
        /// Change a level instead of reading: error | warn | info | debug | trace.
        #[arg(
            long,
            value_name = "LEVEL",
            conflicts_with_all = ["level", "follow", "limit", "code", "since", "until", "event", "session", "oldest"]
        )]
        set_level: Option<String>,
        /// Only records of this level (error | warn | info | debug | trace).
        #[arg(long)]
        level: Option<String>,
        /// Exact event name, e.g. door.first_event_timeout.
        #[arg(long)]
        event: Option<String>,
        /// Only records carrying this session id.
        #[arg(long)]
        session: Option<String>,
        /// Only records with this code, e.g. FirstEventTimeout.
        #[arg(long)]
        code: Option<String>,
        /// Only records of this category (door, host, sidecar, provider);
        /// with --set-level, the category whose threshold moves.
        #[arg(long)]
        category: Option<String>,
        /// Earliest record, RFC 3339.
        #[arg(long)]
        since: Option<String>,
        /// Latest record, RFC 3339.
        #[arg(long)]
        until: Option<String>,
        /// How many records to show (the newest first; default 20).
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=1000))]
        limit: u32,
        /// Keep printing new records until interrupted.
        #[arg(long)]
        follow: bool,
        /// Print the oldest matches first (the default is newest first).
        #[arg(long)]
        oldest: bool,
    },
    /// Read the audit chain: who did what, newest first (append-only).
    Audit {
        /// Exact audit event, e.g. audit.key_changed (sent as `event`).
        #[arg(long)]
        action: Option<String>,
        /// Who acted: a device session id, `local`, or a username.
        #[arg(long)]
        actor: Option<String>,
        /// How it ended: ok | denied | failed.
        #[arg(long)]
        result: Option<String>,
        /// Earliest record, RFC 3339.
        #[arg(long)]
        since: Option<String>,
        /// Latest record, RFC 3339.
        #[arg(long)]
        until: Option<String>,
        /// How many records to show (the newest first; default 20).
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=1000))]
        limit: u32,
        /// Print the oldest matches first (the default is newest first).
        #[arg(long)]
        oldest: bool,
    },
    /// The notification inbox: list what the host has, or mark it read.
    Notifications {
        /// Mark instead of listing: one id, or --all for the whole inbox.
        #[command(subcommand)]
        action: Option<NotificationsCommand>,
        /// Only unread notifications.
        #[arg(long)]
        unread: bool,
        /// How many rows to show (the newest first; default 20).
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=200))]
        limit: u32,
        /// Only this kind, e.g. update.available.
        #[arg(long)]
        kind: Option<String>,
        /// Print the whole answer as JSON instead of the composed lines.
        #[arg(long)]
        json: bool,
    },
    /// Manage the host's user accounts: list, add, remove, disable, enable.
    User {
        /// The account operation to run.
        #[command(subcommand)]
        action: UserCommand,
    },
    /// Show recorded token use and cost.
    Usage {
        /// Window length in days.
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u32).range(1..=3650))]
        days: u32,
        /// Only rows of this session id.
        #[arg(long)]
        session: Option<String>,
        /// Only rows of this provider/model (a bare provider also works).
        #[arg(long)]
        model: Option<String>,
        /// Print raw JSON instead of the table.
        #[arg(long)]
        json: bool,
    },
    /// Read the recorded background events (retry and prune included).
    Events {
        #[command(subcommand)]
        command: Option<EventsCommand>,
    },
    /// Read the tool calls the agent has run, with their outcomes.
    Actions {
        #[command(subcommand)]
        command: Option<ActionsCommand>,
    },
    /// First-run setup wizard (interactive).
    Setup,
    /// Providers, the default model, and readiness at a glance.
    Config {
        /// `config update on|off` flips the patch retrieval switch.
        #[command(subcommand)]
        command: Option<ConfigCommand>,
    },
    /// Version, shell, runtime and the configuration paths.
    About,

    /// Snapshot the host data directory into a timestamped backup.
    Backup {
        #[command(subcommand)]
        command: Option<BackupCommand>,
        /// Print raw JSON instead of the table (create only).
        #[arg(long)]
        json: bool,
    },

    /// List the global Agent Skills this machine offers.
    Skills,

    /// Manage the Model Context Protocol servers this client uses.
    Mcp {
        /// list | add | remove (bare: the interactive menu).
        action: Option<String>,
    },
    /// Manage provider API keys in the secret store.
    Keys {
        #[command(subcommand)]
        command: Option<KeysCommand>,
    },
    /// The approval rules: mode, timeouts, reviewer model.
    Permissions {
        /// workspace | auto-review | full-access (bare: show the current one).
        mode: Option<String>,
        /// Auto-review verdict timeout in seconds (5-600).
        #[arg(long, value_name = "SECONDS")]
        review_timeout: Option<u64>,
        /// Tool-approval timeout in seconds (5-600).
        #[arg(long, value_name = "SECONDS")]
        approval_timeout: Option<u64>,
        /// Reviewer model `<provider>/<model>`, or `none` for the main model.
        #[arg(long, value_name = "PROVIDER/MODEL")]
        review_model: Option<String>,
    },
    /// The agent computer (per-account docker containers): enable,
    /// disable or remove the feature (bare: the status screen).
    AgentComputer {
        /// enable | disable | remove (bare: show the status screen).
        op: Option<String>,
    },
    /// Register a host with this client; add a username to sign in at once.
    Connect {
        /// The host and port, e.g. 100.64.0.5:8317 (the pinned default door).
        target: Option<String>,
        /// The account username: with it, connect signs in immediately;
        /// without it, connect only registers the host.
        username: Option<String>,
        /// Forget the saved connection instead of registering.
        #[arg(long)]
        forget: bool,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Sign in to the registered host (the stored account unless named).
    Login {
        /// The account username; defaults to the stored account.
        username: Option<String>,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Sign out of the host: revoke the session there and drop the local copy.
    Logout {
        /// Also drop the registration and the stored account (full forget).
        #[arg(long)]
        forget: bool,
    },
    /// This account's device sessions: who signed in, and the door out of one.
    Device {
        #[command(subcommand)]
        command: DeviceCommand,
    },
}

/// `openbutler config` subcommands; bare `config` prints the report.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ConfigCommand {
    /// Flip the patch-update retrieval switch (on by default).
    Update {
        /// on = retrieve patch releases, off = never check.
        state: OnOff,
    },
}

/// The two states of a switch on the command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum OnOff {
    On,
    Off,
}

/// `openbutler device` subcommands: this account's own sessions.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum DeviceCommand {
    /// List this account's device sessions.
    List,
    /// Revoke one device session by its id.
    Revoke {
        /// The session id printed by `openbutler device list`.
        id: String,
    },
}

/// `openbutler notifications` subcommands: the mark-read half.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum NotificationsCommand {
    /// Mark notifications read: one id, or --all for the whole inbox.
    Read {
        /// The notification id (notif-…); omit with --all.
        id: Option<String>,
        /// Mark every notification in the inbox.
        #[arg(long)]
        all: bool,
    },
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum UserCommand {
    /// List the accounts.
    List {
        /// The raw answer as JSON instead of the host's screen.
        #[arg(long)]
        json: bool,
    },
    /// Add an account under a role; the password is prompted, never an argument.
    Add {
        /// The username to create.
        username: String,
        /// The role to grant.
        #[arg(long, default_value = "member")]
        role: String,
        /// Read the password from the first line of stdin instead of prompting.
        #[arg(long)]
        password_stdin: bool,
    },
    /// Remove an account and its device sessions.
    Remove {
        /// The username to remove.
        username: String,
    },
    /// Sign an account off; its sessions are revoked.
    Disable {
        /// The username to disable.
        username: String,
    },
    /// Sign a disabled account back in.
    Enable {
        /// The username to enable.
        username: String,
    },
    /// Change this account's own password (old proof, new stored).
    Passwd,
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum KeysCommand {
    /// Add keys for a provider (masked prompts; needs a terminal).
    Add {
        /// The provider id.
        provider: String,
    },
    /// List providers and their stored key counts.
    List,
    /// Remove every key of a provider (confirmed; needs a terminal).
    Remove {
        /// The provider id.
        provider: String,
    },
}

/// `openbutler executor` subcommands (faz8b): the origin-side
/// background service's lifecycle. The verbs relay to the daemon
/// binary (`openbutlerd executor --status|--shutdown`) — this client
/// carries bytes, never decisions.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ExecutorCommand {
    /// Spawn the executor service for this data dir (or repeat the
    /// daemon's refusal when one already runs).
    Start,
    /// Report whether the executor service runs here.
    Status,
    /// Signal the executor service to stop.
    Stop,
    /// Register the executor to start at sign-in on this machine.
    Enable,
    /// Unregister the executor's sign-in entry on this machine.
    Disable,
    /// Update the executor binary in place (checksum-verified).
    Update,
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum DaemonCommand {
    /// Show the running host and its report.
    Status,
    /// Stop the background host gracefully.
    Stop,
    /// Restart the host: stop it, wait for it to go, start it again.
    Restart,
    /// Run the host in the foreground.
    Run {
        /// Remote listener for this run (`host:port`); not saved.
        #[arg(long, value_name = "HOST:PORT", conflicts_with = "no_listen")]
        listen: Option<String>,
        /// Refuse the saved listener for this run.
        #[arg(long)]
        no_listen: bool,
    },
    /// Start the background host (or report the running one).
    Start {
        /// Save the listener address (host:port) for every later start.
        #[arg(long, value_name = "HOST:PORT", conflicts_with = "no_listen")]
        listen: Option<String>,
        /// Refuse the saved listener for this run and clear it.
        #[arg(long)]
        no_listen: bool,
    },
    /// Start the host automatically at sign-in.
    Enable,
    /// Remove this machine's login entry and program files.
    Uninstall {
        /// Also remove the data directory (memories, sessions, settings).
        #[arg(long)]
        purge: bool,
    },
    /// Check for a newer release, install it, and restart the host.
    Update,
}

/// The composition root's host bringer: the session gate's
/// `EnsureDaemon` port, wired to the daemon lifecycle's own start.
struct DaemonStarter;

impl EnsureDaemon for DaemonStarter {
    fn ensure<'a>(
        &'a self,
        data_dir: &'a std::path::Path,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), CliError>> + Send + 'a>>
    {
        Box::pin(async move {
            commands::daemon::start(data_dir, None, false)
                .await
                .map(|_| ())
        })
    }
}

/// Runs one command and returns its rendered stdout text.
///
/// The data directory is a parameter (not a hidden env read) so tests can
/// point the same code at a fixture endpoint; `main` passes the real one.
pub async fn execute(command: Command, data_dir: &std::path::Path) -> Result<String, CliError> {
    execute_with(command, data_dir, &DaemonStarter).await
}

/// [`execute`] with the host-bring-up port named: `main` passes the
/// daemon lifecycle starter, tests pass a stub that never spawns.
pub(crate) async fn execute_with(
    command: Command,
    data_dir: &std::path::Path,
    ensure: &dyn EnsureDaemon,
) -> Result<String, CliError> {
    match command {
        Command::Info { json } => commands::info::run(data_dir, json).await,
        Command::Whoami { full } => commands::whoami::run(data_dir, full, ensure).await,
        Command::Sessions { command } => commands::sessions::run(data_dir, command, ensure).await,
        Command::Events { command } => commands::ledger::events(data_dir, command, ensure).await,
        Command::Actions { command } => commands::ledger::actions(data_dir, command, ensure).await,
        Command::Daemon { command } => match command.unwrap_or(DaemonCommand::Status) {
            DaemonCommand::Status => commands::daemon::status(data_dir).await,
            DaemonCommand::Stop => commands::daemon::stop(data_dir).await,
            DaemonCommand::Restart => commands::daemon::restart(data_dir).await,
            DaemonCommand::Run { listen, no_listen } => {
                commands::daemon::run_foreground(data_dir, listen, no_listen)
                    .await
                    .map(|_| String::new())
            }
            DaemonCommand::Start { listen, no_listen } => {
                commands::daemon::start(data_dir, listen, no_listen).await
            }
            DaemonCommand::Enable => commands::daemon::enable(data_dir, ensure).await,
            DaemonCommand::Uninstall { purge } => {
                commands::daemon::uninstall(data_dir, purge).await
            }
            DaemonCommand::Update => commands::daemon::update(data_dir, ensure).await,
        },
        Command::Executor { command } => match command.unwrap_or(ExecutorCommand::Status) {
            ExecutorCommand::Start => commands::executor::start(data_dir).await,
            ExecutorCommand::Status => commands::executor::status(data_dir).await,
            ExecutorCommand::Stop => commands::executor::stop(data_dir).await,
            ExecutorCommand::Enable => commands::executor::enable(data_dir).await,
            ExecutorCommand::Disable => commands::executor::disable(data_dir).await,
            ExecutorCommand::Update => commands::executor::update(data_dir).await,
        },
        Command::Stop => commands::daemon::stop(data_dir).await,
        Command::Uninstall {
            purge,
            dry_run,
            force,
        } => {
            uninstall::run(
                data_dir,
                uninstall::Options {
                    purge,
                    dry_run,
                    force,
                },
            )
            .await
        }
        Command::Approve { index } => commands::approve::run(data_dir, index, ensure).await,
        Command::ListModels {
            provider,
            filter,
            limit,
        } => commands::models::list(data_dir, provider, filter, limit, ensure).await,
        Command::Restart => commands::daemon::restart(data_dir).await,
        Command::Log {
            set_level,
            level,
            event,
            session,
            code,
            category,
            since,
            until,
            limit,
            follow,
            oldest,
        } => {
            commands::log::run(
                data_dir,
                commands::log::Args {
                    set_level,
                    level,
                    event,
                    session,
                    code,
                    category,
                    since,
                    until,
                    limit,
                    follow,
                    oldest,
                },
                ensure,
            )
            .await
        }
        Command::Audit {
            action,
            actor,
            result,
            since,
            until,
            limit,
            oldest,
        } => {
            commands::audit::run(
                data_dir,
                commands::audit::Args {
                    action,
                    actor,
                    result,
                    since,
                    until,
                    limit,
                    oldest,
                },
                ensure,
            )
            .await
        }
        Command::Notifications {
            action,
            unread,
            limit,
            kind,
            json,
        } => {
            let action = action.map(|action| match action {
                NotificationsCommand::Read { id, all } => {
                    commands::notifications::Action::Read { id, all }
                }
            });
            commands::notifications::run(
                data_dir,
                commands::notifications::Args {
                    action,
                    unread,
                    limit,
                    kind,
                    json,
                },
                ensure,
            )
            .await
        }
        Command::User { action } => {
            let (action, password_stdin) = match action {
                UserCommand::List { json } => (commands::user::Action::List { json }, false),
                UserCommand::Add {
                    username,
                    role,
                    password_stdin,
                } => (
                    commands::user::Action::Add { username, role },
                    password_stdin,
                ),
                UserCommand::Remove { username } => {
                    (commands::user::Action::Remove { username }, false)
                }
                UserCommand::Disable { username } => {
                    (commands::user::Action::Disable { username }, false)
                }
                UserCommand::Enable { username } => {
                    (commands::user::Action::Enable { username }, false)
                }
                UserCommand::Passwd => (commands::user::Action::Passwd, false),
            };
            commands::user::run(
                data_dir,
                commands::user::Args {
                    action,
                    password_stdin,
                },
                ensure,
            )
            .await
        }
        Command::Usage {
            days,
            session,
            model,
            json,
        } => commands::usage::run(data_dir, days, session, model, json, ensure).await,
        // The wizard writes to the real terminal as it goes; through this
        // buffered path the guard fires first, so a non-terminal caller
        // gets the refusal sentence and no prompts.
        Command::Setup => commands::setup::run(data_dir).await.map(|()| String::new()),

        Command::Mcp { action } => commands::mcp::run(data_dir, action, ensure).await,
        Command::Config { command } => match command {
            Some(ConfigCommand::Update { state }) => {
                commands::config::set_update(data_dir, matches!(state, OnOff::On)).await
            }
            None => commands::config::run(data_dir).await,
        },
        Command::About => commands::about::run(data_dir).await,
        Command::Backup { command, json } => {
            commands::backup::run(data_dir, json, command, ensure).await
        }

        Command::Skills => commands::skills::run(data_dir, ensure).await,
        Command::Keys { command } => {
            let request = match command {
                None | Some(KeysCommand::List) => commands::keys::KeysRequest::List,
                Some(KeysCommand::Add { provider }) => {
                    commands::keys::KeysRequest::Add { provider }
                }
                Some(KeysCommand::Remove { provider }) => {
                    commands::keys::KeysRequest::Remove { provider }
                }
            };
            commands::keys::run(data_dir, request, ensure).await
        }
        Command::Permissions {
            mode,
            review_timeout,
            approval_timeout,
            review_model,
        } => {
            commands::permissions::run(
                data_dir,
                mode,
                review_timeout,
                approval_timeout,
                review_model,
                ensure,
            )
            .await
        }
        Command::AgentComputer { op } => commands::agent_computer::run(data_dir, op, ensure).await,
        Command::Connect {
            target,
            username,
            forget,
            password_stdin,
        } => {
            commands::connect::run(
                data_dir,
                target,
                username,
                forget,
                password_stdin,
                &mut commands::prompt::TerminalPrompt,
            )
            .await
        }
        Command::Login {
            username,
            password_stdin,
        } => commands::login::run(data_dir, username, password_stdin).await,
        Command::Logout { forget } => commands::logout::run(data_dir, forget).await,
        Command::Device { command } => match command {
            DeviceCommand::List => commands::device::list(data_dir, ensure).await,
            DeviceCommand::Revoke { id } => commands::device::revoke(data_dir, &id, ensure).await,
        },
        // The buffered path (tests and callers without a terminal); the
        // binary streams a run straight to the real stdio.
        Command::Run { request } => {
            let mut out = Vec::new();
            let mut err = Vec::new();
            run::run(data_dir, run::RunOptions::new(request), &mut out, &mut err).await?;
            let mut text = String::from_utf8_lossy(&out).into_owned();
            if !err.is_empty() {
                text.push_str(&String::from_utf8_lossy(&err));
            }
            Ok(text)
        }
    }
}

/// A command failure: the message printed to stderr and the exit class.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The daemon did not answer (not running, wrong data dir, or a wire
    /// fault on the way).
    #[error("{0}")]
    Client(#[from] client::ClientError),
    /// The daemon refused or the payload did not fit its contract.
    #[error("{0}")]
    Answer(String),
    /// The payload did not decode into the contract type.
    #[error("{action} payload does not match the wire contract: {source}")]
    Decode {
        action: &'static str,
        #[source]
        source: serde_json::Error,
    },
    /// A run stopped before it produced anything (the two source
    /// deadline sentences, verbatim).
    #[error("{0}")]
    Run(String),
    /// The host stayed on the endpoint past the stop window; this build
    /// keeps no pid record, so its identity can never be verified and
    /// it is never terminated blindly (source refusal, verbatim).
    #[error("{0}")]
    Stop(String),
    /// The host could not be spawned or died during boot (diagnosed
    /// from the machine log's own words, source-style).
    #[error("{0}")]
    Start(String),
    /// The stored backend cannot be used (the message names the file and the
    /// remedy).
    #[error("{0}")]
    Backend(String),
}

/// Parses real arguments, runs one command, prints, and picks the exit code:
/// 0 success, 1 command/daemon failure, 2 usage (clap's own exit).
pub fn main_entry() -> std::process::ExitCode {
    // Help is the visibility surface: one tree (cached keys hide their
    // rows) parses every argument and renders both help paths, so a
    // member's `--help` never lists what its keys do not cover.
    let matches = {
        let tree = visibility::tree(&data_dir::data_dir());
        match tree.try_get_matches_from(std::env::args_os()) {
            Ok(matches) => matches,
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::DisplayHelp | ErrorKind::DisplayVersion
                ) =>
            {
                print!("{error}");
                return std::process::ExitCode::SUCCESS;
            }
            Err(error) => error.exit(),
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => error.exit(),
    };
    let command = if cli.list_models {
        if cli.command.is_some() {
            eprintln!("openbutler: --list-models does not combine with a command.");
            return std::process::ExitCode::from(2);
        }
        Some(Command::ListModels {
            provider: cli.provider,
            filter: cli.filter,
            limit: cli.limit,
        })
    } else {
        cli.command
    };
    let Some(command) = command else {
        // On a terminal, a build that carries the surface opens it; every other
        // build, and every pipe, prints usage and stops.
        #[cfg(feature = "tui")]
        if std::io::stdout().is_terminal() {
            return run_surface();
        }
        // Unknown or missing verbs never become a prompt: usage only.
        let mut help = Vec::new();
        let mut tree = visibility::tree(&data_dir::data_dir());
        let _ = tree.write_long_help(&mut help);
        let _ = std::io::stdout().write_all(&help);
        let _ = std::io::stdout().write_all(b"\n");
        return std::process::ExitCode::from(2);
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("openbutler: cannot start the async runtime: {error}");
            return std::process::ExitCode::from(1);
        }
    };
    let outcome: Result<i32, CliError> = runtime.block_on(async {
        match command {
            // A run streams live: stdout and stderr go straight through.
            Command::Run { request } => {
                let mut out = std::io::stdout();
                let mut err = std::io::stderr();
                run::run(
                    &data_dir::data_dir(),
                    run::RunOptions::new(request),
                    &mut out,
                    &mut err,
                )
                .await
                .map(|()| 0)
            }
            // The foreground host owns this process's exit status.
            Command::Daemon {
                command: Some(DaemonCommand::Run { listen, no_listen }),
            } => commands::daemon::run_foreground(&data_dir::data_dir(), listen, no_listen).await,
            // The wizard prompts on the real stdio itself; it must not be
            // wrapped in the buffered `println!` path.
            Command::Setup => commands::setup::run(&data_dir::data_dir())
                .await
                .map(|()| 0),
            // The manager prompts on the real stdio itself.
            Command::Mcp { action } => {
                commands::mcp::run(&data_dir::data_dir(), action, &DaemonStarter)
                    .await
                    .map(|text| {
                        if !text.is_empty() {
                            println!("{text}");
                        }
                        0
                    })
            }
            other => {
                let text = execute(other, &data_dir::data_dir()).await?;
                println!("{text}");
                Ok(0)
            }
        }
    });
    match outcome {
        Ok(0) => std::process::ExitCode::SUCCESS,
        Ok(code) => std::process::ExitCode::from(u8::try_from(code).unwrap_or(1)),
        Err(error) => {
            eprintln!("openbutler: {error}");
            std::process::ExitCode::from(1)
        }
    }
}

/// Opens the interactive surface on a terminal.
///
/// The host is dialled and a chat is bound *before* the terminal is touched. A
/// surface with no host is not a screen: there is nothing to show and nothing
/// to say, so the refusal is one line on stderr and a non-zero exit, exactly
/// like every other command that cannot reach its daemon.
#[cfg(feature = "tui")]
fn run_surface() -> std::process::ExitCode {
    let data_dir = data_dir::data_dir();
    let session = match openbutler_tui::session::Session::open(move || async move {
        backend::ClientBackend::connect(&data_dir).await
    }) {
        Ok(session) => session,
        Err(error) => {
            eprintln!("openbutler: {error}");
            return std::process::ExitCode::from(1);
        }
    };
    let path = settings::settings_path();
    let chosen = settings::load_theme(&path);
    let save = move |theme: &str| {
        if let Err(error) = settings::save_theme(&path, theme) {
            // A theme that cannot be remembered does not stop the session.
            eprintln!("openbutler: could not save the theme: {error}");
        }
    };
    let options = openbutler_tui::Options {
        theme: Some(chosen.unwrap_or_else(|| "dark".to_owned())),
        save_theme: Some(Box::new(save)),
    };
    match openbutler_tui::run_with(session, options) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("openbutler: {error}");
            std::process::ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod install_tests {
    use super::{
        BackupCommand, Cli, Command, DaemonCommand, DeviceCommand, NotificationsCommand,
        UserCommand,
    };
    use clap::Parser;

    /// The workspace forbids expect, tests included: a failed parse panics
    /// with the error instead.
    fn parse(arguments: &[&str]) -> Cli {
        match Cli::try_parse_from(arguments) {
            Ok(cli) => cli,
            Err(error) => panic!("parse failed: {error}"),
        }
    }

    /// The removal is pinned by absence: the old `admin` command must not
    /// parse — account creation is `user add` now, one surface.
    #[test]
    fn admin_command_is_gone() {
        use clap::Parser;
        let error = match Cli::try_parse_from(["openbutler", "admin", "create", "owner"]) {
            Ok(_) => panic!("`admin create` was removed; `user add` owns account creation"),
            Err(error) => error,
        };
        let text = error.to_string();
        assert!(text.contains("unrecognized subcommand"), "{text}");
    }

    /// The removal is pinned by absence: the old `logs` command must not
    /// parse, because `log` owns the whole log surface now.
    #[test]
    fn logs_command_is_gone() {
        use clap::Parser;
        let error = match Cli::try_parse_from(["openbutler", "logs"]) {
            Ok(_) => panic!("`logs` was removed; `log` owns the log surface now"),
            Err(error) => error,
        };
        let text = error.to_string();
        assert!(text.contains("unrecognized subcommand"), "{text}");
    }

    /// The `client:` line and `--version` are one string: identity is
    /// asked from clap itself, so the two can never drift apart.
    #[test]
    fn the_client_identity_is_what_version_prints() {
        let error = match Cli::try_parse_from(["openbutler", "--version"]) {
            Ok(_) => panic!("--version is not a command"),
            Err(error) => error,
        };
        assert_eq!(
            super::identity(),
            error.to_string().trim_end(),
            "identity is the exact string --version prints"
        );
    }

    /// The renamed verb and its kept alias parse to one command: the
    /// wire action stays `status`, only this client's spelling changed.
    #[test]
    fn info_parses_and_status_is_its_alias() {
        match parse(&["openbutler", "info"]).command {
            Some(Command::Info { json: false }) => {}
            _ => panic!("expected info"),
        }
        match parse(&["openbutler", "status"]).command {
            Some(Command::Info { json: false }) => {}
            _ => panic!("`status` must parse as the info alias"),
        }
        match parse(&["openbutler", "info", "--json"]).command {
            Some(Command::Info { json: true }) => {}
            _ => panic!("expected info --json"),
        }
    }

    #[test]
    fn logout_forget_and_user_passwd_parse() {
        match parse(&["openbutler", "logout"]).command {
            Some(Command::Logout { forget: false }) => {}
            _ => panic!("plain logout keeps the registration"),
        }
        match parse(&["openbutler", "logout", "--forget"]).command {
            Some(Command::Logout { forget: true }) => {}
            _ => panic!("--forget is a full forget"),
        }
        match parse(&["openbutler", "user", "passwd"]).command {
            Some(Command::User {
                action: UserCommand::Passwd,
            }) => {}
            _ => panic!("expected user passwd"),
        }
    }

    #[test]
    fn daemon_enable_parses() {
        match parse(&["openbutler", "daemon", "enable"]).command {
            Some(Command::Daemon {
                command: Some(DaemonCommand::Enable),
            }) => {}
            _ => panic!("expected daemon enable"),
        }
        match parse(&["openbutler", "daemon", "enable"]).command {
            Some(Command::Daemon {
                command: Some(DaemonCommand::Enable),
            }) => {}
            _ => panic!("expected daemon enable"),
        }
    }

    #[test]
    fn daemon_uninstall_is_its_own_subcommand() {
        match parse(&["openbutler", "daemon", "uninstall"]).command {
            Some(Command::Daemon {
                command: Some(DaemonCommand::Uninstall { purge: false }),
            }) => {}
            _ => panic!("expected daemon uninstall"),
        }
    }

    /// The device family parses both ways: the list, and a revoke that
    /// takes the id `device list` prints.
    #[test]
    fn device_list_and_revoke_parse() {
        match parse(&["openbutler", "device", "list"]).command {
            Some(Command::Device {
                command: DeviceCommand::List,
            }) => {}
            other => panic!("expected device list, got {other:?}"),
        }
        match parse(&["openbutler", "device", "revoke", "dev-ABC12345"]).command {
            Some(Command::Device {
                command: DeviceCommand::Revoke { id },
            }) => assert_eq!(id, "dev-ABC12345"),
            other => panic!("expected device revoke, got {other:?}"),
        }
    }

    /// `whoami` parses bare and with the full flag.
    #[test]
    fn whoami_parses_with_and_without_full() {
        match parse(&["openbutler", "whoami"]).command {
            Some(Command::Whoami { full: false }) => {}
            other => panic!("expected whoami, got {other:?}"),
        }
        match parse(&["openbutler", "whoami", "--full"]).command {
            Some(Command::Whoami { full: true }) => {}
            other => panic!("expected whoami --full, got {other:?}"),
        }
    }

    #[test]
    fn backup_takes_only_the_json_flag() {
        match parse(&["openbutler", "backup"]).command {
            Some(Command::Backup {
                command: None,
                json: false,
            }) => {}
            _ => panic!("expected a plain backup"),
        }
        match parse(&["openbutler", "backup", "--json"]).command {
            Some(Command::Backup {
                command: None,
                json: true,
            }) => {}
            _ => panic!("expected --json"),
        }
        match parse(&["openbutler", "backup", "list"]).command {
            Some(Command::Backup {
                command: Some(BackupCommand::List),
                ..
            }) => {}
            _ => panic!("expected backup list"),
        }
        match parse(&["openbutler", "backup", "delete", "20261211-053120-a3f9"]).command {
            Some(Command::Backup {
                command: Some(BackupCommand::Delete { id }),
                ..
            }) => assert_eq!(id, "20261211-053120-a3f9"),
            _ => panic!("expected backup delete with id"),
        }
        match parse(&[
            "openbutler",
            "backup",
            "schedule",
            "enable",
            "--every",
            "3600",
        ])
        .command
        {
            Some(Command::Backup {
                command: Some(BackupCommand::Schedule { action, every }),
                ..
            }) => {
                assert_eq!(action, "enable");
                assert_eq!(every, Some(3600));
            }
            _ => panic!("expected backup schedule enable --every 3600"),
        }
    }

    #[test]
    fn log_defaults_to_twenty_and_carries_every_filter() {
        match parse(&["openbutler", "log"]).command {
            Some(Command::Log {
                limit: 20,
                follow: false,
                oldest: false,
                set_level: None,
                level: None,
                event: None,
                session: None,
                code: None,
                category: None,
                since: None,
                until: None,
            }) => {}
            _ => panic!("a bare log asks for the newest 20"),
        }
        match parse(&[
            "openbutler",
            "log",
            "--level",
            "debug",
            "--event",
            "door.first_event_timeout",
            "--session",
            "ses-CAFEBABE1",
            "--code",
            "FirstEventTimeout",
            "--category",
            "door",
            "--since",
            "2026-11-30T10:00:00Z",
            "--until",
            "2026-11-30T11:00:00Z",
            "--limit",
            "50",
            "--follow",
        ])
        .command
        {
            Some(Command::Log {
                limit: 50,
                follow: true,
                ..
            }) => {}
            _ => panic!("every filter must parse"),
        }
    }

    #[test]
    fn oldest_flips_the_order_flag_on_both_commands() {
        match parse(&["openbutler", "log", "--oldest"]).command {
            Some(Command::Log { oldest: true, .. }) => {}
            _ => panic!("log --oldest must parse"),
        }
        match parse(&["openbutler", "audit", "--oldest"]).command {
            Some(Command::Audit { oldest: true, .. }) => {}
            _ => panic!("audit --oldest must parse"),
        }
    }

    #[test]
    fn audit_defaults_to_twenty_and_carries_its_filters() {
        match parse(&["openbutler", "audit"]).command {
            Some(Command::Audit {
                limit: 20,
                oldest: false,
                action: None,
                actor: None,
                result: None,
                since: None,
                until: None,
            }) => {}
            _ => panic!("a bare audit asks for the newest 20"),
        }
        match parse(&[
            "openbutler",
            "audit",
            "--action",
            "audit.key_changed",
            "--actor",
            "local",
            "--result",
            "denied",
            "--since",
            "2026-11-30T10:00:00Z",
            "--until",
            "2026-11-30T11:00:00Z",
            "--limit",
            "5",
        ])
        .command
        {
            Some(Command::Audit {
                limit: 5,
                action: Some(action),
                result: Some(result),
                ..
            }) => {
                assert_eq!(action, "audit.key_changed");
                assert_eq!(result, "denied");
            }
            _ => panic!("every audit filter must parse"),
        }
    }

    #[test]
    fn notifications_defaults_to_twenty_and_carries_its_filters() {
        match parse(&["openbutler", "notifications"]).command {
            Some(Command::Notifications {
                action: None,
                unread: false,
                limit: 20,
                kind: None,
                json: false,
            }) => {}
            _ => panic!("a bare notifications asks for the newest 20"),
        }
        match parse(&[
            "openbutler",
            "notifications",
            "--unread",
            "--kind",
            "update.available",
            "--limit",
            "5",
            "--json",
        ])
        .command
        {
            Some(Command::Notifications {
                action: None,
                unread: true,
                limit: 5,
                json: true,
                ..
            }) => {}
            _ => panic!("every list filter must parse"),
        }
        match parse(&["openbutler", "notifications", "read", "notif-aaaaaaaa"]).command {
            Some(Command::Notifications {
                action:
                    Some(NotificationsCommand::Read {
                        id: Some(id),
                        all: false,
                    }),
                ..
            }) => assert_eq!(id, "notif-aaaaaaaa"),
            _ => panic!("read with an id must parse"),
        }
        match parse(&["openbutler", "notifications", "read", "--all"]).command {
            Some(Command::Notifications {
                action:
                    Some(NotificationsCommand::Read {
                        id: None,
                        all: true,
                    }),
                ..
            }) => {}
            _ => panic!("read --all must parse"),
        }
    }

    #[test]
    fn user_subcommands_parse_with_role_defaults_and_password_pipe() {
        match parse(&["openbutler", "user", "list"]).command {
            Some(Command::User {
                action: UserCommand::List { json },
            }) => {
                assert!(!json, "the host's screen is the default");
            }
            _ => panic!("user list must parse"),
        }
        match parse(&["openbutler", "user", "list", "--json"]).command {
            Some(Command::User {
                action: UserCommand::List { json: true },
            }) => {}
            _ => panic!("user list --json must parse"),
        }
        match parse(&[
            "openbutler",
            "user",
            "add",
            "alice",
            "--role",
            "admin",
            "--password-stdin",
        ])
        .command
        {
            Some(Command::User {
                action:
                    UserCommand::Add {
                        username,
                        role,
                        password_stdin,
                    },
            }) => {
                assert_eq!(username, "alice");
                assert_eq!(role, "admin");
                assert!(password_stdin);
            }
            _ => panic!("user add with a role and the piped password must parse"),
        }
        match parse(&["openbutler", "user", "add", "bob"]).command {
            Some(Command::User {
                action:
                    UserCommand::Add {
                        role,
                        password_stdin,
                        ..
                    },
            }) => {
                assert_eq!(role, "member", "the role defaults to member");
                assert!(!password_stdin, "the terminal prompts by default");
            }
            _ => panic!("the role must default to member"),
        }
        for sub in ["remove", "disable", "enable"] {
            match parse(&["openbutler", "user", sub, "alice"]).command {
                Some(Command::User {
                    action:
                        UserCommand::Remove { username }
                        | UserCommand::Disable { username }
                        | UserCommand::Enable { username },
                }) => assert_eq!(username, "alice", "user {sub} carries its username"),
                _ => panic!("user {sub} must parse"),
            }
        }
    }

    #[test]
    fn log_set_level_moves_a_threshold_and_clashes_with_query_filters() {
        match parse(&[
            "openbutler",
            "log",
            "--set-level",
            "trace",
            "--category",
            "door",
        ])
        .command
        {
            Some(Command::Log {
                set_level: Some(level),
                category: Some(category),
                ..
            }) => {
                assert_eq!(level, "trace");
                assert_eq!(category, "door");
            }
            _ => panic!("expected set-level with a category"),
        }
        // Query-only flags cannot ride along: a level change is a different
        // operation, not a filtered query.
        assert!(
            Cli::try_parse_from(["openbutler", "log", "--set-level", "trace", "--follow"]).is_err(),
            "--set-level conflicts with --follow"
        );
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "log",
                "--set-level",
                "trace",
                "--level",
                "info"
            ])
            .is_err(),
            "--set-level conflicts with the query's --level"
        );
    }
}

#[cfg(test)]
mod uninstall_command_tests {
    use super::{Cli, Command};
    use clap::Parser;

    fn parse(arguments: &[&str]) -> Cli {
        match Cli::try_parse_from(arguments) {
            Ok(cli) => cli,
            Err(error) => panic!("parse failed: {error}"),
        }
    }

    #[test]
    fn uninstall_takes_its_three_flags() {
        match parse(&["openbutler", "uninstall", "--purge", "--dry-run", "--force"]).command {
            Some(Command::Uninstall {
                purge: true,
                dry_run: true,
                force: true,
            }) => {}
            _ => panic!("expected the three flags"),
        }
        match parse(&["openbutler", "uninstall"]).command {
            Some(Command::Uninstall {
                purge: false,
                dry_run: false,
                force: false,
            }) => {}
            _ => panic!("expected bare uninstall"),
        }
    }

    #[test]
    fn config_update_parses_both_switches() {
        use super::{ConfigCommand, OnOff};

        assert!(matches!(
            parse(&["openbutler", "config", "update", "on"]).command,
            Some(Command::Config {
                command: Some(ConfigCommand::Update { state: OnOff::On })
            })
        ));
        assert!(matches!(
            parse(&["openbutler", "config", "update", "off"]).command,
            Some(Command::Config {
                command: Some(ConfigCommand::Update { state: OnOff::Off })
            })
        ));
        // Bare `config` still prints the report.
        assert!(matches!(
            parse(&["openbutler", "config"]).command,
            Some(Command::Config { command: None })
        ));
        // An unknown word is clap's own usage error, not a switch.
        assert!(Cli::try_parse_from(["openbutler", "config", "update", "maybe"]).is_err());
    }
}
