//! The command tree's enums: every verb and subverb, nothing else.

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
        /// Run in this workspace folder on this machine: tools execute
        /// here through the local executor. The daemon stamps the
        /// workspace record with this path and this machine as its
        /// origin; the executor validates the folder where the files
        /// live. The reserved value `none` binds no workspace (the
        /// container default); a folder literally named none stays
        /// reachable as `./none` or by absolute path.
        #[arg(long, value_name = "PATH", conflicts_with = "session")]
        workspace: Option<String>,
        /// Continue this existing session instead of starting a new
        /// chat; the session's bound workspace applies.
        #[arg(long, value_name = "ID")]
        session: Option<String>,
        /// Provider to stamp on the fresh chat (needs --model; the
        /// pair is the daemon's call, this client only carries it).
        #[arg(
            long,
            value_name = "ID",
            requires = "model",
            conflicts_with = "session"
        )]
        provider: Option<String>,
        /// Model to stamp on the fresh chat (needs --provider).
        #[arg(
            long,
            value_name = "ID",
            requires = "provider",
            conflicts_with = "session"
        )]
        model: Option<String>,
        /// Sandbox boundary to stamp on this chat (the daemon
        /// resolves and persists it; this client only carries the
        /// value). Works on a fresh chat and on a continued
        /// `--session` alike (it updates the stamp).
        #[arg(
            long,
            value_name = "MODE",
            value_parser = ["read-only", "workspace-write", "danger-full-access"]
        )]
        sandbox: Option<String>,
        /// Approval policy to stamp: on-request, never, or granular
        /// (pair with repeatable --approval-granular; granular alone
        /// defaults every category to true).
        #[arg(
            long,
            value_name = "POLICY",
            value_parser = ["on-request", "never", "granular"]
        )]
        approval: Option<String>,
        /// One granular approval category switch, repeatable:
        /// sandbox-approval|rules|mcp|request-permissions|skill-scripts
        /// =true|false (true surfaces the prompt, false auto-rejects
        /// it). Naming categories makes the policy granular.
        #[arg(
            long = "approval-granular",
            value_name = "CATEGORY=true|false",
            value_parser = crate::commands::run::parse_granular_entry
        )]
        approval_granular: Vec<String>,
        /// Who answers a surfaced prompt: user (you) or auto-review.
        #[arg(
            long,
            value_name = "REVIEWER",
            value_parser = ["user", "auto-review"]
        )]
        reviewer: Option<String>,
        /// Shorthand for --sandbox danger-full-access --approval
        /// never. Conflicts with --sandbox, --approval and
        /// --approval-granular (a parse error).
        #[arg(
            long,
            conflicts_with_all = ["sandbox", "approval", "approval_granular"]
        )]
        yolo: bool,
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
    /// Providers and readiness at a glance.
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

    /// Manage this machine's hosted MCP servers (bare: list).
    /// Daemon-scope definitions live under `openbutler daemon mcp`.
    Mcp {
        #[command(subcommand)]
        command: Option<LocalMcpCommand>,
    },
    /// Show or set this account's sandbox network (bare: show).
    Sandbox {
        #[command(subcommand)]
        command: Option<SandboxCommand>,
    },
    /// Manage providers: add, list, or remove one (bare: list).
    Providers {
        #[command(subcommand)]
        command: Option<ProvidersCommand>,
    },
    /// Add or remove one model on a provider's saved list.
    Models {
        #[command(subcommand)]
        command: ModelsCommand,
    },
    /// Manage provider API keys in the secret store.
    Keys {
        #[command(subcommand)]
        command: Option<KeysCommand>,
    },
    /// The sandbox and approval policy axes (bare: show, through
    /// the daemon's composed screen).
    Policy {
        /// The policy operation (bare `policy` shows).
        #[command(subcommand)]
        command: Option<PolicyCommand>,
    },
    /// Command-prefix rules for the approval gate (bare: list).
    Rules {
        /// The rules operation (bare `rules` lists).
        #[command(subcommand)]
        command: Option<RulesCommand>,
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

/// `openbutler providers` subcommands: one-shot provider management.
/// Keys travel through `--key` (repeatable) or `--key-stdin`, never as
/// a positional argument a shell history would keep.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ProvidersCommand {
    /// Add or update one provider in a single save.
    Add {
        /// The provider id.
        id: String,
        /// Endpoint URL, for a custom provider.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// The npm package that speaks this provider.
        #[arg(long, value_name = "PACKAGE")]
        npm: Option<String>,
        /// One API key; repeat for more. Without any key the save is a
        /// keyless upsert and stored credentials stay untouched.
        #[arg(long = "key", value_name = "KEY")]
        keys: Vec<String>,
        /// Also read keys from standard input, one per line.
        #[arg(long)]
        key_stdin: bool,
    },
    /// List providers (the handler applies limit and filter host-side).
    List {
        /// Rows to show; 50 by default.
        #[arg(long, value_name = "N", default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=1000))]
        limit: u32,
        /// Only providers whose id contains this text.
        #[arg(long, value_name = "TERM")]
        filter: Option<String>,
    },
    /// Remove a provider: its record, order slot and stored keys.
    Remove {
        /// The provider id `providers list` printed.
        id: String,
    },
}

/// `openbutler models` subcommands: edit one provider's saved model
/// list. There is no default model anywhere; a session names its own.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum ModelsCommand {
    /// Add one model id to a provider's saved list.
    Add {
        /// The provider id.
        provider: String,
        /// The model id to add.
        model: String,
    },
    /// Remove one model id from a provider's saved list.
    Remove {
        /// The provider id.
        provider: String,
        /// The model id to remove.
        model: String,
    },
}

/// `openbutler mcp` subcommands: one-shot server management.
/// Definitions are per-account on the daemon; writes are
/// trusted-local (the daemon's exposure decides), reads open.
#[derive(Debug, Clone, clap::Subcommand)]
// The clap tree owns the variant shape; the parse runs once per
// invocation, so boxing the large Add payload buys nothing.
#[expect(
    clippy::large_enum_variant,
    reason = "clap owns the shape and the value is dropped after one dispatch"
)]
pub enum McpCommand {
    /// List one account's MCP servers (the caller's own by default).
    List {
        /// Account username whose set to list.
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
    },
    /// Add one MCP server definition.
    #[command(group(clap::ArgGroup::new("server_kind").args(["command", "url"]).required(true)))]
    Add {
        /// Server id (letters, digits, underscores, dashes).
        id: String,
        /// Target account username (required for writes by a
        /// machine-trusted caller; the caller's own account otherwise).
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
        /// Stdio transport: executable command (for example `npx`).
        #[arg(long, value_name = "COMMAND", conflicts_with = "url")]
        command: Option<String>,
        /// One argument for the command (repeatable).
        #[arg(
            long = "arg",
            value_name = "ARG",
            requires = "command",
            allow_hyphen_values = true
        )]
        args: Vec<String>,
        /// One env reference NAME=VAR (repeatable; values never
        /// travel, the daemon resolves host variable names at spawn).
        #[arg(long = "env", value_name = "NAME=VAR", requires = "command")]
        env: Vec<String>,
        /// Working directory for a stdio server.
        #[arg(long, value_name = "PATH", requires = "command")]
        cwd: Option<String>,
        /// HTTP-family transport: endpoint URL.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// HTTP-family transport kind (with --url).
        #[arg(long, value_name = "KIND", value_parser = ["http", "sse"], requires = "url")]
        transport: Option<String>,
        /// One header reference NAME=VAR (repeatable).
        #[arg(long = "header", value_name = "NAME=VAR", requires = "url")]
        headers: Vec<String>,
        /// Ask the daemon to authorize this HTTP server via OAuth
        /// 2.1 (`mcp auth` runs the flow; the daemon holds tokens).
        #[arg(long, requires = "url")]
        oauth: bool,
        /// One OAuth scope to request (repeatable; empty means the
        /// server's advertised set).
        #[arg(long = "oauth-scope", value_name = "SCOPE", requires = "oauth")]
        oauth_scopes: Vec<String>,
        /// Pre-registered OAuth client id, as a host environment
        /// variable name (the value never travels).
        #[arg(long = "oauth-client-id-env", value_name = "VAR", requires = "oauth")]
        oauth_client_id_env: Option<String>,
        /// Pre-registered OAuth client secret, as a host environment
        /// variable name (the value never travels).
        #[arg(
            long = "oauth-client-secret-env",
            value_name = "VAR",
            requires = "oauth"
        )]
        oauth_client_secret_env: Option<String>,
    },
    /// Authorize one HTTP MCP server through OAuth: prints the
    /// authorization link, or finishes the flow from the callback
    /// URL pasted back after approving in a browser.
    Auth {
        /// Server id with an `oauth` block in its definition.
        id: String,
        /// Target account username (the caller's own by default).
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
        /// The full callback address the browser landed on after
        /// approval (finishes the flow).
        #[arg(long = "callback-url", value_name = "URL")]
        callback_url: Option<String>,
    },
    /// Remove one MCP server definition.
    Remove {
        /// Server id `mcp list` printed.
        id: String,
        /// Target account username.
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
    },
}

/// `openbutler mcp` subcommands: this machine's hosted MCP
/// servers. Definitions live on this machine and are written
/// through the executor binary — the daemon is never involved.
/// Daemon-scope definitions are `openbutler daemon mcp`.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum LocalMcpCommand {
    /// List this machine's hosted MCP servers (bare `openbutler mcp`).
    List,
    /// Add one hosted server definition on this machine.
    Add {
        /// Server id (letters, digits, underscores, dashes).
        id: String,
        /// Stdio transport: executable command (for example `npx`).
        #[arg(long, value_name = "COMMAND")]
        command: Option<String>,
        /// One argument for the command (repeatable).
        #[arg(long = "arg", value_name = "ARG", allow_hyphen_values = true)]
        args: Vec<String>,
        /// One env reference NAME=VAR (repeatable; values never
        /// travel, the executor resolves host variable names at spawn).
        #[arg(long = "env", value_name = "NAME=VAR")]
        env: Vec<String>,
        /// Working directory for the hosted server.
        #[arg(long, value_name = "PATH")]
        cwd: Option<String>,
        /// HTTP transport: the plain http:// address this machine
        /// dials for the hosted server (its headers resolve from
        /// this machine's environment at connect time).
        #[arg(long = "url", value_name = "URL")]
        url: Option<String>,
        /// One header reference NAME=VAR for the --url shape
        /// (repeatable; the value is this machine's variable name,
        /// resolved by the executor at connect time).
        #[arg(long = "header", value_name = "NAME=VAR", requires = "url")]
        headers: Vec<String>,
    },
    /// Remove one hosted server definition from this machine.
    Remove {
        /// Server id `mcp list` printed.
        id: String,
    },
}

/// `openbutler sandbox` subcommands: the account's sandbox
/// egress mode and domain allowlist, managed against the daemon.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum SandboxCommand {
    /// Show the sandbox network mode, or set it when one is named.
    Network {
        /// off, restricted, or open (omit to read the current mode).
        #[arg(value_parser = ["off", "restricted", "open"])]
        mode: Option<String>,
        /// Account username (a machine install naming another
        /// account; members manage their own sandbox).
        #[arg(long)]
        account: Option<String>,
    },
    /// Edit the sandbox egress allowlist.
    Allowlist {
        #[command(subcommand)]
        command: Option<AllowlistCommand>,
        /// Account username (machine installs only).
        #[arg(long)]
        account: Option<String>,
    },
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum AllowlistCommand {
    /// List the allowed domains (bare `sandbox allowlist`).
    List,
    /// Allow one domain (for example `registry.npmjs.org`).
    Add { domain: String },
    /// Remove one domain from the allowlist.
    Remove { domain: String },
}

/// `openbutler policy` subcommands: the sandbox/approval axes.
/// Bare shows the composed effective state; `set` writes axes by
/// flag shape (account seed by default, `--session` for a stamp,
/// host seed with `--host`). The daemon decides every write; this
/// client only relays the action the flags name.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum PolicyCommand {
    /// Show the composed policy state (the bare `policy` screen).
    Show,
    /// Write policy values. Routing by flag shape: `--session <id>`
    /// stamps that session (axes only); `--host`, or any of
    /// --review-timeout / --approval-timeout / --review-model,
    /// writes the host seed; otherwise the axes write the account
    /// seed. At least one value flag is required.
    #[command(group(clap::ArgGroup::new("policy_set_values").args([
        "sandbox",
        "approval",
        "approval_granular",
        "reviewer",
        "review_timeout",
        "approval_timeout",
        "review_model"
    ]).multiple(true).required(true)))]
    Set {
        /// Sandbox boundary: read-only | workspace-write |
        /// danger-full-access.
        #[arg(
            long,
            value_name = "MODE",
            value_parser = ["read-only", "workspace-write", "danger-full-access"]
        )]
        sandbox: Option<String>,
        /// Approval policy: on-request | never | granular.
        #[arg(
            long,
            value_name = "POLICY",
            value_parser = ["on-request", "never", "granular"]
        )]
        approval: Option<String>,
        /// One granular approval category switch (repeatable), as on
        /// `run --approval-granular`.
        #[arg(
            long = "approval-granular",
            value_name = "CATEGORY=true|false",
            value_parser = crate::commands::run::parse_granular_entry
        )]
        approval_granular: Vec<String>,
        /// Who answers a surfaced prompt: user | auto-review.
        #[arg(
            long,
            value_name = "REVIEWER",
            value_parser = ["user", "auto-review"]
        )]
        reviewer: Option<String>,
        /// Auto-review verdict timeout in seconds (host seed; the
        /// daemon owns the range ladder).
        #[arg(long, value_name = "SECONDS", conflicts_with = "session")]
        review_timeout: Option<u64>,
        /// Tool-approval timeout in seconds (host seed).
        #[arg(long, value_name = "SECONDS", conflicts_with = "session")]
        approval_timeout: Option<u64>,
        /// Reviewer model `<provider>/<model>`, or `none` for the
        /// main model (host seed).
        #[arg(long, value_name = "PROVIDER/MODEL", conflicts_with = "session")]
        review_model: Option<String>,
        /// Write the stamp onto this session instead of a seed.
        #[arg(long, value_name = "ID", conflicts_with = "host")]
        session: Option<String>,
        /// Write the host seed (settings.set-policy). The daemon
        /// refuses callers without the settings capability in its
        /// own sentence; naming any host-seed timeout flag above
        /// also routes here.
        #[arg(long, conflicts_with = "session")]
        host: bool,
    },
}

/// `openbutler rules` subcommands: per-account command-prefix
/// rules, relayed to `rules.manage`. The daemon owns matching,
/// storage and every refusal sentence.
#[derive(Debug, Clone, clap::Subcommand)]
pub enum RulesCommand {
    /// List rules (bare `rules` lists).
    List {
        /// Account username whose rules to list (the caller's own
        /// by default; the daemon refuses naming another account
        /// unless the caller is the machine identity).
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
    },
    /// Add one command-prefix rule. The pattern is every token
    /// after `--`, in order: each token is one pattern position
    /// holding that literal (for example
    /// `rules add --decision prompt -- git status`).
    Add {
        /// What the gate does when the pattern matches: allow (run
        /// without asking), prompt (ask), or forbidden (refuse).
        #[arg(long, value_name = "DECISION", value_parser = ["allow", "prompt", "forbidden"])]
        decision: String,
        /// Why this rule exists; the daemon quotes it when a
        /// forbidden rule refuses a call.
        #[arg(long, value_name = "TEXT")]
        justification: Option<String>,
        /// Account username the rule belongs to (the caller's own
        /// by default; machine callers only, daemon-decided).
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
        /// The pattern tokens, after `--`: `git status` is the
        /// two positions `git`, `status`. Tokens may start with a
        /// hyphen (for example `-rf`).
        #[arg(value_name = "TOKENS", required = true, allow_hyphen_values = true)]
        tokens: Vec<String>,
    },
    /// Remove one rule by the id `rules list` printed.
    Remove {
        /// The rule id `rules list` printed.
        #[arg(value_name = "RULE_ID")]
        rule_id: String,
        /// Account username whose rule to remove (the caller's own
        /// by default; machine callers only, daemon-decided).
        #[arg(long, value_name = "USERNAME")]
        account: Option<String>,
    },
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
// The clap tree owns the variant shape; boxing the nested mcp
// payload would only move the size into an allocation per parse.
#[expect(
    clippy::large_enum_variant,
    reason = "clap owns the shape and the value is dropped after one dispatch"
)]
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
    /// Manage the daemon's per-account MCP servers.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
}
