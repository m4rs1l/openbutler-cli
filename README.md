# openbutler-cli

> [!WARNING]
> **Pre-release: not ready for use.** The OpenButler ecosystem is not
> ready yet. The product is not usable in its current state, and no
> feature is guaranteed to work. Work on a stable release is in
> progress, and it will be published soon.

The command-line client for OpenButler. It is one binary, `openbutler`, that
speaks the framed protocol owned by
[openbutler-protocol](https://github.com/m4rs1l/openbutler-protocol) to a host
started by [openbutler-daemon](https://github.com/m4rs1l/openbutler-daemon).

The split is deliberate: the host computes and decides, the client prints. A
command here turns into one request, and the screen it shows — tables, tones,
sentences — is composed by the host and carried back line by line. The client
applies its glyph palette and nothing else.

OpenButler as a product — and the one-command install that ships this
client with the daemon — lives in the
[umbrella repository](https://github.com/m4rs1l/openbutler).

## Install

Linux (x86_64 or arm64):

```sh
curl -fsSL https://raw.githubusercontent.com/m4rs1l/openbutler-cli/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/m4rs1l/openbutler-cli/main/install.ps1 | iex
```

The installer downloads the release archive for this platform, verifies it
against `SHA256SUMS`, installs `openbutler` into `~/.openbutler/bin`
(`%USERPROFILE%\.openbutler\bin`), checks the installed binary, and writes a
marker so a second run is a no-op. `--version`, `--prefix`, `--no-modify-path`
and `--quiet` behave as they do in the host installer. Installing the host into
the same prefix puts `openbutlerd` beside the client, which is where the client
looks for it.

## Requirements

- Rust 1.99.1 (pinned by `rust-toolchain.toml`; rustfmt and clippy included).
- A running host. `openbutler daemon start` spawns the `openbutlerd` binary that
  sits next to this one, so an install ships both.
- Node.js on the host machine: the daemon runs the model sidecar with it.
  The CLI itself needs no network stack beyond TCP to a remote host.

## Build

```sh
cargo build --release
./target/release/openbutler --version
```

`openbutlerd` is built from the daemon repository; put the two binaries in the
same directory and the client finds its host.

## Quick start

Local host, first run:

```sh
openbutler daemon start                 # starts openbutlerd next to this binary
openbutler user add <username>              # the account remote devices sign in with
openbutler status
openbutler run "say hello"              # one request, streamed, exits
openbutler tui                          # interactive session
```

Remote host (the daemon must be started with `--listen <tailnet-ip>:<port>`,
and the listener refuses to open until an admin account exists):

```sh
openbutler connect <host>:<port> <username>   # password prompted, masked
openbutler status                             # now answers from that host
openbutler connect --forget                   # back to the local host
```

## Commands

| Command | What it does |
|---|---|
| `info [status]` | The host's report: build, state, session, attached clients |
| `sessions [search "<keywords>"] [prune --older-than <window>]` | Saved sessions, transcript search, or retention |
| `run <request>` | One request, streamed to the terminal |
| `tui` | Interactive session |
| `daemon start\|stop\|restart\|status\|run` | This machine's host process |
| `daemon enable\|uninstall` | The login entry that starts the host at sign-in |
| `stop`, `restart` | Short spellings for the daemon lifecycle commands |
| `uninstall [--purge] [--dry-run] [--force]` | Remove the program; the data stays unless `--purge` |
| `approve [<n>]` | List auto-review denials or retry one exactly once |
| `usage` | Recorded token use and cost |
| `log [--follow] [--level …] [--event …]` | The host's structured log: newest 20, filters, live view |
| `audit [--actor …] [--action …]` | The append-only audit chain, read-only |
| `notifications [read <id>\|--all]` | The inbox: host-composed lines with the unread count, or mark read |
| `events`, `actions` | The durable ledgers, with `retry` and `prune` |
| `config` | Providers, default model, readiness |
| `setup` | First-run wizard (interactive) |
| `user list \| add <name> [--role …] \| remove <name> \| disable <name> \| enable <name>` | The host's account directory and its lifecycle (admin surface) |
| `device list \| revoke <id>` | This account's own device sessions, and the door out of one |
| `connect <host:port>` | Register a host for this client; `--forget` drops it |
| `login [username]`, `logout` | Sign in with the password, or revoke the session on the host |
| `--list-models [--filter <term>] [--limit <n>] [--provider <id>]` | Models a tool-using turn can run on |
| `skills` | The global Agent Skills table |
| `mcp [list\|add\|remove]` | The global MCP server manager |
| `keys [add <provider>\|list\|remove <provider>]` | Provider API keys in the host's secret store |
| `policy [show\|set …]` | The sandbox and approval policy axes (show; set the account seed, a session stamp, or the host seed) |
| `rules [list\|add … -- TOKENS…\|remove <id>]` | Command-prefix rules for the approval gate |
| `about` | Version, shell, runtime and configuration paths |

Two rules decide where a command goes:

- `openbutler daemon …` always talks to **this machine's** host, because it
  manages that process.
- Everything else follows the stored backend: after `connect`, commands answer
  from that host. There is no silent fallback — a stored backend that fails to
  authenticate is an error, never a quiet question to the local socket.

## Where things live

- **Data directory**: `OPENBUTLER_DATA_DIR` when set, otherwise the platform
  default (`%LOCALAPPDATA%\openbutlerd` on Windows,
  `~/Library/Application Support/openbutlerd` on macOS,
  `$XDG_DATA_HOME/openbutlerd` on Linux). Relative overrides resolve to
  a canonical absolute path before a host child is started. The name is shared
  with the host on purpose: both resolve the same directory by the same rule.
- **Stored backend**: `backend.json` (host, port, username, device — no secret)
  and `credential.json` (the session token, written private). Both live in the
  client's data directory. The token is the client's own identity; the host
  never reads these files.

## Status

Pre-release: the wire is protocol version 2 and consumers pin a git
revision. The surface grows one slice at a time; every command above is
pinned by end-to-end tests against a contract-shaped fake host.

## License

MIT. See [LICENSE](LICENSE).
