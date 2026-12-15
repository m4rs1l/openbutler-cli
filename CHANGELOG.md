# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.0.28] - 2026-12-15

### Added

- Bare-surface workspace selection: `openbutler --workspace <path>`
  binds that folder for fresh chats, `--workspace none` binds
  nothing (the container default), and with no flag the surface
  binds the directory it was launched from. `run --workspace none`
  carries the same no-bind meaning.

### Fixed

- Approval prompts re-ask on empty or unrecognized answers instead
  of silently denying; only an explicit n/no (or EOF) denies.

## [0.0.27] - 2026-12-14

### Added

- `openbutler sandbox network|allowlist` commands: the account's
  sandbox egress mode (off / restricted / open) and its domain
  allowlist, managed against the daemon.
- Local `openbutler mcp` definitions (stdio and http:// / https://
  origin servers) written through the executor binary; daemon
  definitions moved under `openbutler daemon mcp` (the plain
  `mcp` surface is unreleased, so nothing breaks).

### Fixed

- The nested `daemon mcp` command tree no longer overflows the
  Windows main-thread stack in debug builds: the process stack
  is reserved at link time (`/STACK:8388608`) instead.
- Machine identity is claimed by exclusive create, matching the
  daemon and executor, so concurrent first use cannot split an
  origin.

## [0.0.26] - 2026-12-13

### Fixed

- TUI surface: a refused patch is now atomic. Delta indices are
  validated against the state the patch would produce before any
  mutation, so a patch carrying both an append and an unreceived
  delta no longer consumes the append index it never delivered.
- Help visibility: `config` no longer hides itself when only its
  `update` switch is gated away. Its bare screen is gated on
  `status.read` at the root, so a key holder who lacks
  `settings.manage` still sees `config` (without the switch) in
  help, instead of losing the row entirely.

### Changed

- Embedder-facing surfaces: command handlers that dial through the
  session gate now take an `EnsureDaemon` port parameter
  (`execute()` keeps its signature as a wrapper),
  `SecretPrompt` now requires `Send`, and `commands::target` /
  `commands::signin` moved to `commands::session`.
- The `openbutler_cli::client` / `::remote` re-exports are gone;
  name `openbutler_client` directly. Release bundles embed the
  standalone executor from the openbutler-executor repository's
  releases instead of the daemon's.

## [0.0.24] - 2026-12-11

### Added

- `openbutler backup` gains subcommands: `list` shows the host's
  snapshots, `delete <id>` removes one, `restore <id>` restarts the
  host on the named snapshot (host-local verbs, like the other
  machine acts), and `schedule enable|disable|status` drives the
  automatic snapshot switch (`--every <seconds>` on enable). Bare
  `backup` still creates one snapshot.
## [0.0.25] - 2026-12-12

### Added

- Executor discovery and verbs: `executor start|status|stop` resolve
  the standalone `openbutler-executor` binary (env override, sibling,
  global bin directory, legacy daemon fallback), `enable|disable`
  manage its sign-in registration, and `update` relays its
  checksum-verified self-update. Attach declares this machine's
  origin id, and a successful login start the executor best-effort
  and says so.

### Fixed

- `executor start|status|stop` relay calls are now bounded: a hung
  `openbutlerd executor` control child is killed after 15 s and
  reported instead of blocking the CLI (and the readiness wait built
  on it) forever.

- TUI surface: a text delta for an index inside a windowed snapshot's
  unreceived gap (past the entries actually held, below the next
  append index) is now refused instead of being emitted and silently
  dropped by a board that has no such row. Received ranges are tracked
  separately from the append index.

- A bracketed IPv6 listen address (`[::1]:8317`) now registers,
  stores and dials as the same host as bare `::1`: the parser
  normalizes the brackets away, stored targets normalize on load,
  and `host:port` composition re-brackets literals in one place.
  Previously `connect [::1]:8317` missed the local-door bootstrap
  (the bracketed host never read as this machine) and could drop a
  live session as if the target had moved.

- Help visibility: a parent command (`daemon`, `executor`, `sessions`,
  `config`) whose every subcommand is hidden for the held capabilities
  now hides itself too. Clap's automatic `help` subcommand was counted
  as a visible child, which made the parent-hiding unreachable.

- TUI batcher: a text run's flush deadline is now fixed when the run
  opens. It was re-armed from the latest delta on every frame, so a
  steady token stream postponed painting indefinitely instead of
  flushing every 24 ms as intended.

## [0.0.23] - 2026-12-11


### Changed

- `openbutler daemon start` (and foreground `run`) on the standard
  layout now ensures the control plane is answering before the host:
  when it is not, the sibling `openbutlerd supervise` is spawned
  detached and awaited, and a plane that cannot start refuses the
  start loudly instead of leaving the sandbox lifecycle unreachable.
  transport of the data directory is unchanged (the child still
  resolves the CLI's canonical dir via env); the plane probe gate is
  the standard-layout rule, so a custom `OPENBUTLER_DATA_DIR` keeps
  the operator-layout behavior (their plane, never ours to spawn).
  The feature itself is driven by
  `openbutler agent-computer enable | disable | remove` (bare shows
  the status screen with the agent computer row).

## [0.0.21] - 2026-12-10

### Changed

- `openbutler daemon install` is renamed to `openbutler daemon enable`:
  `install` reads as "fetch and set up the program" (apt, brew), while
  the command only writes the sign-in entry - `enable` is the service
  manager's word for exactly that, and it completes the family the
  rest of the verbs already speak (`start`, `stop`, `restart`,
  `status`). `openbutler daemon uninstall` keeps its name: it is a
  full teardown (login entry, then the program files, data only with
  `--purge`), and it now asks the host's renamed wire action
  `daemon.disable`. No alias carries the old subcommand.

### Added

- `whoami` answers who this connection is in one line - the account
  (or the machine on the pipe), its role, and the door - composed by
  the host behind the `self` key. `--full` adds the keys the host
  reports plus this client's own registration and session expiry.

### Fixed

- A registered target on this machine is reached through the machine's
  own pipe when this client holds no session: the local operator's
  identity carries authority there (the way a local socket does in
  every host product), so a fresh install creates its first account
  without a sign-in loop. A remote target keeps the sign-in refusal -
  never an answer from a different host than the owner registered -
  and `approve` now resolves its connection through the same router
  as every other verb, so one state means one sentence.

### Removed

- `admin create` is gone: account creation is one surface. `user add
  <name> [--role …] [--password-stdin]` owns it, and on an empty host
  its first row becomes the admin whatever role is asked for. The host
  answers before any password is asked (a dead host costs no prompt),
  and the password still leaves only after both prompts agree.

### Fixed

- `notifications read all` marks the whole inbox: the word a hand types
  maps to the same wire shape as `--all` instead of looking up a
  notification nobody ever created.
- `mcp add` / `mcp remove` follow the single connection rule by their
  own subcommand exposure: a registered backend is refused before any
  dial and before the first question, never after the daemon turns the
  command away.

### Changed

- `status` is now `info` (the old name stays as an alias): the screen
  answers host, state, session and attached clients, and this client
  types its own `client:` identity line after the host's lines - shared
  code never hardcodes a client type into the host's rows. A registered
  host that does not answer, or a local host that is not running,
  renders a calm `state:` line with the start command instead of an
  error (exit 0); the wire action stays `status`, so older hosts keep
  answering this request.
- `openbutler daemon uninstall` now stops at a running host ("stop it
  first"), asks this machine's control plane to remove the login entry
  (the plane takes itself down with it), and only then removes the
  program files - it never starts a host to remove it. `--purge` takes
  the data directory too.

### Added

- `openbutler login` signs this registered client in (the stored account
  unless named) and `openbutler logout` revokes the session on the host
  and drops the local copy, keeping the registration and the account for
  the next sign-in.
- `openbutler device list` shows this account's own device sessions and
  `openbutler device revoke <id>` revokes one of them - the stolen-token
  recovery a user runs from any device they still hold. The host
  composes every line; the client only sends the ask (the host refuses
  another account's sessions on the `self` key).

### Changed

- `openbutler connect <host:port>` now only registers: the host must
  answer (the WebSocket upgrade is the proof) and no credential is
  involved; with a username it still signs in at once. An expired or
  missing session no longer sends the owner back through connect - a
  terminal is prompted for the password once and the command retries.

## [0.0.20] - 2026-12-05

### Fixed

- One sentence for a host that does not answer: the registered-host
  refusal is shared by the connection rule and by every verb that dials
  the stored backend directly, so the surface no longer says two
  different things about the same dead host.

## [0.0.19] - 2026-12-04

### Fixed

- `daemon update` asks the connection rule like every other verb: a
  registered host that is down is reported truthfully instead of the
  registration story, because `ask_live` kept its own copy of
  registered-or-start.

## [0.0.18] - 2026-12-04

### Fixed

- Every command now asks one place where to go: `commands::target`
  reads the protocol's own exposure table instead of each verb keeping
  its own `if registered ... start` copy. The copies were the bug -
  `user add`, `log`, `audit`, `notifications` and `backup` all tried to
  start a local host when the registered remote host was merely not
  answering; now a registered host that is down gets one truthful
  sentence and nothing starts anywhere. The registration refusal itself
  has one owner too.

## [0.0.17] - 2026-12-04

### Added

- When a registered host does not answer, `stop` and `restart` now ask
  the control plane at its pinned default instead of giving up: the
  restart travels the catalog-declared `stop` with `restart: true`, a
  stopped host is reported in the plane's own words, and the plain
  not-running sentences stay byte-stable.

## [0.0.16] - 2026-12-04

### Fixed

- A refused remote endpoint no longer names the client's own data directory
  next to the remote address; only a local pipe reports it.

## [0.0.15] - 2026-12-04

### Added

- `openbutler log --oldest` and `openbutler audit --oldest` ask for the
  oldest matches first; the default stays the host's newest-first
  answer, and the flag rides as the payload's `order` field.

### Changed

- Lifecycle commands follow the connection rule: `stop` and `restart`
  dial the registered host when there is one and the local pipe
  otherwise, and their answers name the target ("Stopped the host on
  <address>." vs the local sentence). `restart` asks the host to
  relaunch itself and waits for the endpoint to answer again - no local
  executable hunt anywhere in the flow - a registered host that is down
  points at its own supervisor, `start` with a registration points at
  `connect --forget`, and the resolve errors name the two real remedies.

### Changed

- The command help reads in plain language: lifecycle, log, audit,
  events, actions, config and connect say what a person would do, the
  stale `mcp` browser line is gone, and internal phrasing (query
  surface, ledger, backend, render) is out.
- `status` states this build's action list in its request and prints
  only what the host composed: the client-side action-name dump is gone
  (the host compares both catalogs and answers with its own advice).

## [0.0.14] - 2026-12-03

### Changed

- Compatibility is decided from facts, never from version numbers:
  `status` fetches the host's declared action catalog on the same
  connection and names the actions this build does not know ("daemon
  declares N action(s) this build does not know: ..."). The skew line
  stays informational (the daemon sends both builds), and
  `require_declared` consults the fresh host catalog before the pinned
  one, so a stale pin no longer refuses an action the host declares -
  with no cache the pin still decides (offline help keeps working).
  Unknown-action refusals now read "Unknown action: <name>.".

## [0.0.13] - 2026-12-03

### Added

- `openbutler status --json`: the host's raw answer (its lines, the
  notification count and the account's capability keys) as pretty JSON,
  and both status paths now state the client's version so the host can
  compute the skew sentence.


### Fixed

- Every `status` request states the client version: the connect screen and
  the stop/start/pid paths went through a single builder (`status_request`),
  so no status path can silently lose the host's skew line; a source scan
  refuses a bare `status` request built outside the builder.
- `config update on|off` reaches the host: the CLI's protocol pin was left
  behind when the action was introduced, so `require_declared` refused it
  before dialing. Three gates now keep this class out: the pin itself moved,
  the real wire call is pinned end to end (`cli_e2e`), and both repos run a
  `pinsync` CI job that fails whenever the CLI's pin trails the daemon's
  (the 2026-12-02 incident).
- `config update` joins the visibility table: `settings.manage` decides the
  nested row, and a new `hide_children("config")` pass stops the parent's
  `status.read` from masking it (pinned both ways: hidden for member keys,
  visible with the manage key).

## [0.0.12] - 2026-12-02

### Added

- `openbutler user …`: the account surface over the wire — `list` (the
  host's directory as JSON, no verifier ever in the answer), `add` (role
  defaults to `member`; the password is prompted twice or piped through
  `--password-stdin`, never passed as an argument), `remove`, `disable`,
  `enable`, each printing the sentence the host composed. The protocol
  pin moves to `d87baff` (capability keys, user actions, the audit user
  field and the notification surface).
- `openbutler connect … --password-stdin`: the sign-in password read from
  the first line of stdin instead of the terminal prompt - the same
  collection `admin create` and `user add` keep, so a scripted client can
  sign in without a tty. The terminal prompt stays the default and the
  refusal message now names the piped path.
- Capability-aware help: `--help` renders from one parse tree where the
  rows the acting account's keys do not cover are hidden (the
  Discord-style rule - no refusal sentence, no row at all). The keys come
  from the host (`status.capabilities`) and are remembered on every
  successful ask as `visibility.json`; without a cache the full tree is
  printed, so offline help never depends on a reachable daemon, and a
  hidden branch still parses into the dispatch gate's own refusal.
- A pin on the TUI's command surface: every `Command` variant's action
  resolves through the protocol catalog into the approved member seed,
  and the mapping match is exhaustive - a new variant fails to build
  until its row decides what it means for a member.
- `openbutler daemon update`: the operator-owned half of the patch
  pipeline. It applies the staged release the background check
  prepared - stop the host, keep the previous binary as `.old`, put the
  staged one in place, start again - and a failure at any point puts
  `.old` back. With nothing staged it says so and changes nothing.
- `openbutler config update on|off`: the patch retrieval switch over the
  wire (`settings.set-update`) - the host saves it and reloads its live
  copy, the next background check honours it, and the sentence reports
  the state the host confirmed.

## [0.0.11] - 2026-12-01

### Added

- `openbutler notifications`: the inbox's read surface. A bare command
  prints the host's unread count followed by its composed lines (newest
  20; `--unread`, `--limit`, `--kind`, `--json`), and
  `notifications read <id> | --all` marks through
  `notifications.mark-read`. The client asks and prints; the host
  stores, filters, counts and composes. The wire field is
  `notificationId` - the envelope flattens payload keys, and `id`,
  `action` and `version` belong to it.

### Changed

- `openbutler backup` follows the client's backend discovery: with a
  stored backend it asks that backend (the data lives with the daemon
  wherever the daemon is) and surfaces the dial's own failure; only with
  no stored backend does it target this machine's daemon, starting a
  quiet one first. The local-only framing is gone - `admin.backup` is a
  remote action in the protocol (f5ccb79).

## [0.0.10] - 2026-12-01

### Changed

- The bare command is the interactive surface. `openbutler` on a terminal
  opens the session itself — a Claude Code-style inline screen: a welcome
  box, a `>` composer, `● Tool(args)` lines with a `⎿` result branch,
  numbered approval and question boxes, and one status row
  (`? for shortcuts`, or `✻ Working… (esc to interrupt)` while a turn
  runs). On a pipe it still prints usage and exits 2, so a script or a CI
  job never ends up inside a terminal.
- The `tui` subcommand is gone: there is one surface, not two.
- `openbutler daemon install` and `daemon uninstall` ask the host to write
  the login entry; the client never writes the registry or systemd itself.
- CI lints, tests and verifies on macOS, and the release lane ships darwin
  archives.
- `openbutler uninstall` also strips the fish profile line the installer
  added.

### Added

- The screen is mock-fed while the look settles. State, layout and keys
  live in `app::{model, frame, run}`; a frame is a pure function of
  `(state, width)`, so the shape is pinned by tests and a preview test
  instead of by running the binary, and changing the look changes one
  file.
- `openbutler log`: the log system's query surface. The bare command shows
  the newest 20 records; `--event`, `--session`, `--level`, `--code`,
  `--category`, `--since` and `--until` filter; `--follow` polls the host
  every 500 ms; `--set-level` moves the runtime threshold through the host.
- `openbutler audit`: the audit chain's read surface. The bare command
  shows the newest 20 records, `--actor`, `--action`, `--since`, `--until`
  and `--result` filter, and the output is the host's own JSONL. The
  command never writes.
- `openbutler backup`: asks the host for a data-directory snapshot of its
  own (`--json` for the raw answer).

### Removed

- The legacy `logs` command. `openbutler log` owns the whole log surface
  (`--follow` covers the tail), and a test pins that `logs` no longer
  parses.

### Fixed

- `uuid` is declared where the remote client uses it, so Linux builds
  resolve it.
- Every end-to-end endpoint derives from one canonical data directory,
  unix scratch paths stay inside `sun_path`, and the failing-start fixture
  no longer assumes `/bin/false` exists (the macOS CI failures).
- Data directory and credential handling stabilize before a session opens.\n- The greeting tests derive the version from the crate instead of pinning\n  a literal, so a version bump no longer breaks them.",

## [0.0.9] - 2026-11-28

### Fixed

- `openbutler run` names its binding when it answers an approval or a
  question. Those two requests carried no `workspaceKey` although the host
  gates every session-bound action on it, so approving a tool call answered
  "workspaceKey must be a non-empty string under 32768 bytes" and the turn
  was lost. The end-to-end harness now refuses any scripted send, approve
  or answer that omits the binding, which is how the gap surfaced.

## [0.0.8] - 2026-11-28

### Removed

- `openbutler web` and the `--web` flag on `daemon start` / `daemon install`.
  The daemon no longer serves a browser surface, so a client-side switch for
  it had nothing to switch on: the login entry now starts the host alone, and
  `daemon install` takes no argument. The protocol pin moves to the revision
  that drops the web status.

### Added

- `openbutler sessions search "<keywords>"`: asks the host to search the
  derived index and prints the screen the host composed, or the raw answer
  with `--json`. `--limit`, `--offset` and `--include-outputs` map straight
  to the request.

- `openbutler uninstall [--purge] [--dry-run] [--force]`: removes the program
  the installer laid down, its login entry and its PATH line. The data
  directory is kept unless `--purge`; a directory without the installer marker
  is never deleted, a login entry that belongs to another command is left
  alone, and a binary that holds its own directory open is removed by a watcher
  once the process exits.

- `openbutler daemon install [--web]` and `daemon uninstall`: the per-user
  login entry that starts the host at sign-in - the Run key on Windows, a
  systemd user unit on Linux. The entry runs `openbutlerd`, never the client,
  removal is idempotent, and an entry that already belongs to another command is
  refused rather than overwritten.

- `openbutler approve [<n>]`: the auto-review denials the host numbered, and
  the one-shot retry granted for one of them. The screen is the host's; the
  client sends the number and prints the answer.

- `openbutler --list-models [--filter <term>] [--limit <n>] [--provider <id>]`:
  the source's top-level flag set. The host composes the screen
  (`catalog.listToolModels`) and the client prints it, so the two can never
  disagree about which model can call a tool.

- Top-level `openbutler stop` and `openbutler restart`: the short
  spellings run the same flows as `daemon stop` and `daemon restart`.

- `setup` reads the host catalog: a provider picker (name, id, model count)
  with a custom-endpoint escape, then a model picker for the chosen provider,
  and the header prints the host paths instead of the client paths. A
  catalog provider saves its package (`npm`) and no URL.

- Component installers (`install.sh`, `install.ps1`): select the release for
  the platform, verify it against `SHA256SUMS`, unpack into
  `~/.openbutler/bin` (`%USERPROFILE%\.openbutler\bin`), run the installed
  binary to confirm it reports the requested version, and write a marker so a
  second run is a no-op. `--version`, `--prefix`, `--no-modify-path` and
  `--quiet` are supported; `--prefix` lets the new stack live beside a legacy
  install until the user is ready to switch.
- A release workflow: one tag publishes three platform archives
  (`openbutler-<version>-<target>`) with `SHA256SUMS`. The tag must equal the
  workspace version, and the built binary must answer `openbutler --version`
  before the release is created.
- `connect <host:port> <username>`: signs this client in to a host. The
  password is prompted (masked, terminal only) and never an argument, because
  argv is visible in the process list and lands in shell history. On success it
  stores `backend.json` (the target, no secret) and a private
  `credential.json` (the session), then prints the host's own status screen
  and one line about its own file. `--forget` drops both.
- `admin create <username>`: creates the admin account through the local host,
  asking for the password twice; the confirmation never leaves the terminal.
- A stored backend decides where later commands dial: `Client::connect`
  presents the stored session as the connection's first frame. `daemon
  start|stop|restart|run` keeps dialing the local endpoint, because those verbs
  are about this machine's process.
- `daemon start --web` passes `--web` to the spawned host, which then
  serves the browser UI; `openbutler web` prints its pair URL. A host that
  is already running is reported unchanged.
- `setup`'s Review block is the host's screen: the wizard asks
  `settings.setup.review` for the set it collected and prints the answered
  lines with its glyph palette. The body words and the "no provider
  configured" sentence moved to the daemon; the CLI keeps only the prompts
  it needs to collect the answers.
- `openbutler mcp [list|add|remove]`: the host's list screen, the source's
  interactive add/remove flows, and the "use an interactive terminal" line
  when there is none. The payload field is `command` because the envelope
  already owns `action` (a payload key of the same name fails to decode).
- `openbutler logs --level --event --json`: the filters travel to the host
  (`logs.tail`), which selects and formats the records.
- `openbutler sessions prune --older-than D [--yes]` — session retention
  through the host: the preview lists each record with its UTC date, id
  and size plus the source's preview sentence; `--yes` deletes and prints
  `Deleted N session file(s) (…).` with a `N file(s) could not be
  deleted.` tail. Every line arrives with the host's tone and this module
  only applies its glyph palette (`ui::toned`). `--older-than` is
  required by the parser (exit 2), and the daemon's duration refusal
  surfaces verbatim.
- `openbutler keys [add <provider>|list|remove <provider>]` — the provider
  key store through the daemon: the table with display tails, the two-line
  empty screen, masked key collection (the setup wizard's prompts, one
  authority) and a confirmed remove. Both write actions refuse without a
  terminal.
- `openbutler skills [--workspace PATH]` — the Agent Skill table (or the
  source's empty screen naming every scanned root) from the daemon's
  `skills.list`; discovery and frontmatter rules live in the host.

- `openbutler about` — version, shell, runtime and the configuration
  paths from the daemon's `about.report` (the CLI prints the answer and
  adds nothing but its own version).
- `openbutler events` / `openbutler actions` — the durable ledgers: a bare call prints the daemon's rows as pretty JSON (the source's dump shape), `events retry <id>` sends `{eventId}`, and `prune --older-than <d> [--yes]` asks `ledger.prune` and lays out its counts (preview without `--yes`, the source's re-run hint; `No <kind> records…` when nothing is old enough). Pins: the pretty-JSON dump, the retry payload, both prune renders and their payloads, and the empty note. Verified live: empty ledgers, a preview, an invalid duration, stop.
- `openbutler permissions [workspace|auto-review|full-access]
  [--review-timeout N] [--approval-timeout N] [--review-model P/M|none]` —
  one `permissions.manage` call carries every provided flag; the screen is
  the source's (four `kv` values, two explanations, one success line per
  flag, the restart note naming `openbutler daemon restart`). The
  auto-review history section is not ported — no verdicts are recorded in
  this build. Pins: the bare render (value byte 25, line count), the full
  payload (`{mode, reviewTimeoutSeconds, approvalTimeoutSeconds,
  reviewModel}`) with its success lines, and the refusal pass-through.
  Verified live: bare, set, invalid-value refusal, stop.
- `openbutler daemon token [create|list|revoke <id>]` — remote auth tokens
  (bare `token` lists). The source's four `create` lines, one `kv` row per
  token for `list` (or the source's empty note), `Token <id> revoked.` for
  `revoke`. The store is the daemon's (`auth-tokens.json`, salted hashes;
  the CLI never reads it) and the refusals are the daemon's sentences,
  rendered verbatim. Pins: the four `create` lines (value byte 25, the
  `ui.kv` contract), list rows and the empty note, the revoke payload
  (`{tokenId}`) and the refusal pass-through. Verified live against a real
  host: create, list, revoke, list-again, stop.
- `openbutler daemon run [--listen HOST:PORT | --no-listen]` — the host in
  the foreground: the CLI runs the daemon executable with inherited stdio
  and hands back its exit status, so the start lock, the listener
  validation and the serve loop all stay daemon-side. Deliberate
  divergence: the source ran the host in-process; this stack's host is its
  own binary. Pins: the child's status is handed back (a real executable
  exiting 1), and a missing executable is the start sentence. Verified
  live: the foreground host answers `status`, stops on `daemon stop`, and
  the CLI exits 0 with the daemon's IPC line on stderr.
- `openbutler daemon restart` — the source's one restart flow: the stop
  half asks the host's `stop` with the source's `restart` flag over one
  connection (so every other client hears the restart wording), waits at
  250 ms for the endpoint, then starts again and prints the source's two
  closing lines. The flow tolerates a host that is not running and keeps
  the saved listener. Divergences, documented in the module: no separate
  web process in this build, so the source's browser-server lines have
  nothing to report. The listener hint now names the command this surface
  actually ships (`openbutler daemon restart`). Pins: the stop payload
  (`{"restart": true}`) against the fake daemon, the not-running
  tolerance, and the rendered closing lines.
- `openbutler tui` — the interactive session (ratatui + crossterm, slim
  first). Three parts with one job each: `tui::model` decides (pure —
  keys, intents, patch application), `tui::render` draws (pinned through
  ratatui's `TestBackend`), and `tui` owns the terminal and the socket.
  The screen opens on the saved-session list and never attaches or creates
  a chat by itself (the no-default-session ruling); a chat streams frames
  into the transcript, answers approvals with `y`/`n` and questions with
  the input line, and drops frames that belong to another chat. A
  non-terminal caller gets the refusal sentence before any terminal is
  touched. Pins: seven model tests (snapshot open, delta append + text
  continuation, approval keys, question answers and dismissal, the list
  never opening a chat, selection clamping), four render tests, the
  terminal guard and one end-to-end refusal through the command tree.
- `openbutler daemon start --listen HOST:PORT` / `--no-listen` — the
  remote listener preference. The write is the daemon's
  (`settings.set-listen`, validated by the rule the host binds by): a cold
  start passes the flag to the child and persists it once the host
  answers, a running host persists and says the source's line
  (`The saved listener applies on the next `openbutler daemon restart`.`, exit
  0). `--no-listen` clears it and prints the source's cleared note. Both
  halves pinned end to end against the fake daemon (payload + rendered
  lines).
- `openbutler config` — the manager screen, rendered entirely from the
  daemon's `config.report`: MCP servers, approval-mode
  label, the provider table (stored order, kind, keys, tool counts, the
  default row's model), the default pair with `(from usage)`, the
  reasoning line and readiness with the source's sentences. Divergences
  are documented in the module: the daemon starts
  the catalog download instead of blocking on it (a first run shows
  `unknown` plus a note), the no-default hint says `run`, MCP rows are
  id-sorted. Three unit pins (full screen byte for byte, empty machine,
  usage default + download note) and two end-to-end pins over the fake
  daemon (render, refusal sentence).
- A shared `ui` module (section bar, key/value line, markers, table — the
  `ui.ts` shapes, trailing `padEnd` included) is now the one render
  authority: `setup` moved onto it and `config` was built on it. Five
  pins.
- `openbutler setup` — the first-run wizard. Prompts collect the
  provider id, required URL, masked keys and a free-text default model;
  the review builds one `settings.setup` payload and the daemon writes
  both documents (backend-owned: the source's client-side file write is
  not ported). The terminal guard answers the source sentence when stdin
  is not a terminal (exit 1); cancel is Ctrl+D/EOF or the discard choice.
  Divergences are documented in the module:
  custom endpoints only, no npm prompt, plain numbered menus, closing
  hint says `run`. Five unit pins (transcript, refusals, discard/EOF,
  render helpers, guard) plus two end-to-end pins (guard exit over the
  real binary, payload against a contract-shaped fake daemon).
- CLI slice S1: `openbutler status` and `openbutler sessions` over the
  framed local pipe, consuming only what the daemon computes. The client
  derives the endpoint from `openbutler-protocol::endpoint` (one dial
  rule with the daemon), correlates response ids, and validates the
  envelope; renders format `DaemonStatus` and `SessionSummary` without
  deriving anything. Bare `openbutler` prints usage (exit 2) — unknown
  verbs never become prompts. Six end-to-end pins run against a
  contract-shaped fake daemon on the derived endpoint (success
  rendering, the running marker, empty list, verbatim refusals,
  correlation refusal, absent-daemon message).
- CLI slice S2: `openbutler run "<request>"` — the one-shot lane. A
  fresh connection attaches through the daemon's new-chat bootstrap
  (daemon `43be9f4`), the request goes out, and the reply streams as
  patch events arrive (header block, assistant deltas by absolute
  index, tool lines, notice tails); approval and question prompts are
  answered over the same socket while rendering continues. The start
  window (5 s) and stall window (10 min) keep the legacy one-shot
  semantics verbatim, including `session.stop` on stall, and both
  failure sentences are pinned. Three new end-to-end pins (nine total):
  byte-exact streaming stdout, the stall path, and the never-started
  path.
- CLI slice S3 (first part): `openbutler daemon status` (bare `daemon`
  defaults to it; shares the render authority with `status`) and
  `openbutler daemon stop` — the host's own `stop` action, then a 250 ms
  poll until the endpoint leaves; a missing host is a normal answer,
  and the 30 s timeout returns the source's identity-refusal sentence
  because this build keeps no pid record. Three new pins (twelve e2e
  total), including a fake that leaves the endpoint once its script is
  fulfilled.
- CLI slice S3: `openbutler daemon pair` mints through the host's
  `pair.create` and renders the source's three lines (code, local
  expiry clock via chrono, canonical redeem form). The redeem side
  (saved remote backends) is deferred as its own slice; the owner
  delegated the signature decision (2026-11-22). One new pin (thirteen
  e2e total), shape-pinning the timezone-dependent expiry line.
- CLI slice S3: `openbutler daemon start` — spawn-or-report over the
  pipe: an active host returns the start block untouched; otherwise the
  executable resolves (`OPENBUTLER_DAEMON` then the sibling layout),
  spawns `run` with `daemon.log` as output, and polls status at 250 ms
  against a 20 s deadline with a kill on timeout. Early death is
  diagnosed from the log tail (4000-byte window, source `readDaemonLogSince`
  semantics): OOM sentences retry with the source's 750/2000 ms backoff,
  deterministic faults (bind clash, panic, bad invocation) answer at
  once, empty tails point at the log file. Deliberate divergences are
  listed in the command doc: no model-readiness pre-check (backend-owned
  rule; readiness belongs in status) and no `--listen`/`--web` flags
  yet. Three new pins (sixteen e2e total): the active-host block, the
  death diagnosis, the missing-executable sentence.
- CLI slice S3: `openbutler logs` tails the machine log by seeking
  backwards (64 KB blocks until the newline count is covered — the
  source read the whole file), with `--lines` (clap range 1..=100000)
  and the source's `--file` override; a missing or unreadable file is
  the empty answer. The default file is the `daemon.log` that
  `daemon start` captures because this build's daemon writes no
  structured `logs/openbutler.log` yet — level/event/`--json`
  filtering is deferred with that daemon-side logger (documented).
  Three new pins (nineteen e2e total): CRLF tailing, the missing-file
  sentence, and clap's range rejection.
- CLI slice S3: `openbutler usage` — the recorded spend as the source
  renders it. The CLI opens the host's `state.db` read-only (the
  source's contract: asking costs nothing and changes nothing; busy
  timeout matches better-sqlite3's 5 s default) and ports
  `usage/report.ts` faithfully: buckets keyed by each row's own
  `tz_offset_min` (never this machine's clock), fresh-input split
  (`no_cache_tokens ?? input - cache`), the summary with first-wins
  busiest ties, UTC-walk streaks, cost-source classification, JS
  `toFixed` rounding (multiply/round/divide in f64 first), and the
  sparkline. `--days` is clap usage per the failure contract; a
  missing ledger file is no rows, not an error. Four new pins
  (twenty-three e2e total): the exact render with an offset-rollover
  row, the empty sentence, the session/model scope, and the `--json`
  envelope shape.

### Removed

- `openbutler workspace default [path]`: the default workspace is gone. A
  session that names no directory works in the daemon's per-session scratch,
  so there is nothing to choose.

### Changed

- The remote hop is a WebSocket. `connect` and every later command upgrade to
  the stored backend at `/ws` and then speak exactly the frames the local pipe
  speaks, so one protocol covers both doors and a browser-capable transport
  needs no second contract. The fake host in the connect suite upgrades too,
  which pins the client half of the same frames.

- The client refuses to send an action the protocol's catalog does not
  declare. A typo now fails at the call site with the name in the sentence,
  instead of costing a dial and an "unknown action" answer from the host.
  The protocol pin moves to the revision that declares the catalog.
- `openbutler skills` no longer takes `--workspace`: skills are global, so
  there is no directory to scan on request and no default to fall back to.
- `run` prints the answer, not a banner: the model/provider header and the
  "your request will be sent to ..." line are gone. Reasoning continuations
  are labelled by the host and are never printed into the answer.

- `run` prints only the answer. Tool rows and their results stay in the
  transcript: the one-shot lane no longer writes `Tool: <name>` and the raw
  result into stdout, so a run that calls a tool reads like an answer.
  Two answer rows — a preamble before a tool call, then the answer — each
  start on their own line instead of running together.

- The client resolves a connection in one place: a stored backend first, the
  local endpoint otherwise, with no silent fallback between them — a stored
  backend that fails to authenticate is an error, never a quiet question to the
  local socket.
- `openbutler --version` prints `openbutler <version> (cli)`, and the run
  lines in the README keep one command name per install.
- `daemon start` looks for the sibling `openbutlerd` (+ `.exe` on Windows);
  the package and the data directory keep their names, so existing data is
  untouched.
- `skills` prints the host table or its empty screen; the CLI no longer
  lays it out.
- `status` and `sessions` print the host's screens (`DaemonStatus.lines`,
  `SessionListAnswer.lines`); a host that predates the screen says so
  instead of printing nothing. The protocol's `ScreenLine`/`Tone` is the
  one line shape, and `ui::screen` is the one glyph palette.
- `about` and `config` print the host's finished lines; the CLI no longer
  lays out either screen (the config layout — sections, provider table,
  readiness block — left this crate for the host).
- `openbutler logs` and `openbutler permissions` no longer decide anything:
  the host reads the log file (`logs.tail`, absolute path, local-only) and
  composes the permissions screen (`lines` with tones). The client applies
  its glyph palette (`ui::screen`) and prints.
- The installed binary is `openbutler` (`[[bin]] name` — the package
  keeps the repo name), and the default data directory mirrors the
  daemon's `openbutler-daemon` rule: the CLI and the host resolve the
  same directory, and neither touches the legacy Node install's
  `openbutler` data.
- `openbutler usage` no longer reads `state.db`: the numbers live in the
  daemon's `usage.report` (the label, the summary, the day buckets and the
  rendered lines), and the command forwards the flags, prints the lines,
  and — with `--json` — the host's `{label, summary, days}` envelope
  unchanged. The CLI's `rusqlite` dependency went with the query.
- Protocol rev bumped to `2a4a4af` (`SessionRecordWindow`): the windowed
  `session.load` contract (tail window + `entriesFrom`/`totalEntries`,
  older pages through `session.entries-range`) closes the 32 MiB
  transcript gap on the daemon side, so the surface doc's gap list is
  empty.

### Removed

- `openbutler daemon token` and `openbutler daemon pair`. Remote clients
  sign in with the admin account (`openbutler connect <host:port> <username>`)
  and carry the session the host mints; minting and redeeming one-time
  credentials is gone with the token store.

### Fixed

- `run` and the TUI send the `message` object the daemon parses
  (`{text, images}`) instead of flat `text`/`images`, and `run` surfaces a
  refused send as the daemon sentence instead of waiting five seconds and
  reporting "the host did not start the run".

- The TUI grows a reasoning block as it streams. A text continuation was
  applied only to assistant entries, so the host's reasoning deltas were
  dropped and the thinking block stayed empty on screen for the whole run.

- The background host is spawned with this CLI's data directory. The child
  inherited the environment and resolved its own directory, so an overridden
  directory left the CLI probing an endpoint nothing was serving; the spawn
  now sets OPENBUTLER_DATA_DIR the way the foreground path already did.

- The framed client keeps every frame a socket read completes. One read can
  carry a burst (the host writes a response and the events behind it back to
  back); only the first frame was returned, so a run could lose its final
  state patch and wait out the idle deadline. The client now queues every
  frame it decoded.

[Unreleased]: https://github.com/m4rs1l/openbutler-cli/commits/main
[0.0.11]: https://github.com/m4rs1l/openbutler-cli/releases/tag/v0.0.11
[0.0.10]: https://github.com/m4rs1l/openbutler-cli/releases/tag/v0.0.10
