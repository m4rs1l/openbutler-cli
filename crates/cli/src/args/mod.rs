//! The argument tree: the clap schema (`Cli`, `Command` and the
//! subcommand enums) plus the identity line it prints.

mod command;

pub use command::{
    ActionsCommand, AllowlistCommand, BackupCommand, Command, ConfigCommand, DaemonCommand,
    DeviceCommand, EventsCommand, ExecutorCommand, KeysCommand, LocalMcpCommand, McpCommand,
    ModelsCommand, NotificationsCommand, OnOff, PolicyCommand, ProvidersCommand, RulesCommand,
    SandboxCommand, SessionsCommand, UserCommand,
};

use clap::Parser;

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
    /// Workspace folder for the bare surface's fresh chats: a path
    /// binds that folder on this machine, `none` binds nothing (the
    /// container default). Absent: the current directory.
    #[arg(long, value_name = "PATH|none")]
    pub workspace: Option<String>,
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

#[cfg(test)]
mod install_tests {
    use super::{
        AllowlistCommand, BackupCommand, Cli, Command, DaemonCommand, DeviceCommand,
        LocalMcpCommand, McpCommand, ModelsCommand, NotificationsCommand, PolicyCommand,
        ProvidersCommand, RulesCommand, SandboxCommand, UserCommand,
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

    /// The permissions command is gone by name: `policy` replaced it,
    /// so the old verb must not parse (pinned by absence, like `admin`).
    #[test]
    fn permissions_command_is_gone() {
        let error = match Cli::try_parse_from(["openbutler", "permissions", "full-access"]) {
            Ok(_) => panic!("`permissions` was removed; `policy` owns the axes now"),
            Err(error) => error,
        };
        let text = error.to_string();
        assert!(text.contains("unrecognized subcommand"), "{text}");
    }

    /// The wizard is gone by design: `setup` must not parse, because the
    /// one-shot `providers`/`models` commands own provider setup now.
    #[test]
    fn setup_command_is_gone() {
        use clap::Parser;
        let error = match Cli::try_parse_from(["openbutler", "setup"]) {
            Ok(_) => panic!("`setup` was removed; `providers add` owns provider setup"),
            Err(error) => error,
        };
        let text = error.to_string();
        assert!(text.contains("unrecognized subcommand"), "{text}");
    }

    /// The sandbox family parses: bare shows, a mode sets, the
    /// allowlist edits ride their own subcommands.
    #[test]
    fn sandbox_family_parses() {
        match parse(&["openbutler", "sandbox"]).command {
            Some(Command::Sandbox { command: None }) => {}
            _ => panic!("bare sandbox shows"),
        }
        match parse(&["openbutler", "sandbox", "network", "restricted"]).command {
            Some(Command::Sandbox {
                command:
                    Some(SandboxCommand::Network {
                        mode,
                        account: None,
                    }),
            }) => assert_eq!(mode.as_deref(), Some("restricted")),
            _ => panic!("sandbox network carries the mode"),
        }
        match parse(&[
            "openbutler",
            "sandbox",
            "allowlist",
            "add",
            "registry.npmjs.org",
        ])
        .command
        {
            Some(Command::Sandbox {
                command:
                    Some(SandboxCommand::Allowlist {
                        command: Some(AllowlistCommand::Add { domain }),
                        account: None,
                    }),
            }) => assert_eq!(domain, "registry.npmjs.org"),
            _ => panic!("sandbox allowlist add carries the domain"),
        }
        assert!(
            Cli::try_parse_from(["openbutler", "sandbox", "network", "wide-open"]).is_err(),
            "an unknown mode refuses at parse"
        );
    }

    /// The providers family parses every spelling: bare lists, add
    /// carries its keys as repeatable flags (or stdin), never positional.
    #[test]
    fn providers_family_parses() {
        match parse(&["openbutler", "providers"]).command {
            Some(Command::Providers { command: None }) => {}
            _ => panic!("bare providers lists"),
        }
        match parse(&["openbutler", "providers", "list"]).command {
            Some(Command::Providers {
                command:
                    Some(ProvidersCommand::List {
                        limit: 50,
                        filter: None,
                    }),
            }) => {}
            _ => panic!("providers list defaults to 50 rows, no filter"),
        }
        match parse(&[
            "openbutler",
            "providers",
            "list",
            "--limit",
            "5",
            "--filter",
            "ver",
        ])
        .command
        {
            Some(Command::Providers {
                command:
                    Some(ProvidersCommand::List {
                        limit: 5,
                        filter: Some(filter),
                    }),
            }) => assert_eq!(filter, "ver"),
            _ => panic!("providers list carries limit and filter"),
        }
        match parse(&[
            "openbutler",
            "providers",
            "add",
            "vercel",
            "--url",
            "http://h",
            "--npm",
            "@ai-sdk/vercel",
            "--key",
            "sk-one",
            "--key",
            "sk-two",
            "--key-stdin",
        ])
        .command
        {
            Some(Command::Providers {
                command:
                    Some(ProvidersCommand::Add {
                        id,
                        url,
                        npm,
                        keys,
                        key_stdin,
                    }),
            }) => {
                assert_eq!(id, "vercel");
                assert_eq!(url.as_deref(), Some("http://h"));
                assert_eq!(npm.as_deref(), Some("@ai-sdk/vercel"));
                assert_eq!(keys, ["sk-one", "sk-two"]);
                assert!(key_stdin);
            }
            _ => panic!("providers add carries url, npm and both key sources"),
        }
        match parse(&["openbutler", "providers", "remove", "vercel"]).command {
            Some(Command::Providers {
                command: Some(ProvidersCommand::Remove { id }),
            }) => assert_eq!(id, "vercel"),
            _ => panic!("providers remove carries the id"),
        }
    }

    #[test]
    fn models_family_parses() {
        match parse(&["openbutler", "models", "add", "vercel", "mimo-v2.6-flash"]).command {
            Some(Command::Models {
                command: ModelsCommand::Add { provider, model },
            }) => {
                assert_eq!(provider, "vercel");
                assert_eq!(model, "mimo-v2.6-flash");
            }
            _ => panic!("models add carries provider and model"),
        }
        match parse(&[
            "openbutler",
            "models",
            "remove",
            "vercel",
            "mimo-v2.6-flash",
        ])
        .command
        {
            Some(Command::Models {
                command: ModelsCommand::Remove { provider, model },
            }) => {
                assert_eq!(provider, "vercel");
                assert_eq!(model, "mimo-v2.6-flash");
            }
            _ => panic!("models remove carries provider and model"),
        }
    }

    /// The run pair is clap-enforced shape: both flags or neither, and
    /// never beside --session (a continued session keeps its own pair).
    #[test]
    fn run_provider_model_pair_rules() {
        match parse(&[
            "openbutler",
            "run",
            "hi",
            "--provider",
            "vercel",
            "--model",
            "mimo-v2.6-flash",
        ])
        .command
        {
            Some(Command::Run {
                provider: Some(provider),
                model: Some(model),
                ..
            }) => {
                assert_eq!(provider, "vercel");
                assert_eq!(model, "mimo-v2.6-flash");
            }
            _ => panic!("the pair parses together"),
        }
        assert!(
            Cli::try_parse_from(["openbutler", "run", "hi", "--provider", "vercel"]).is_err(),
            "--provider without --model must refuse at parse"
        );
        assert!(
            Cli::try_parse_from(["openbutler", "run", "hi", "--model", "m"]).is_err(),
            "--model without --provider must refuse at parse"
        );
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "run",
                "hi",
                "--session",
                "ses-1",
                "--provider",
                "vercel",
                "--model",
                "m",
            ])
            .is_err(),
            "the pair conflicts with --session"
        );
    }

    /// The run policy flags parse as closed shapes beside any
    /// session choice, and `--yolo` refuses beside the explicit axes.
    #[test]
    fn run_policy_flags_parse_and_yolo_conflicts() {
        match parse(&[
            "openbutler",
            "run",
            "hi",
            "--sandbox",
            "danger-full-access",
            "--approval",
            "granular",
            "--approval-granular",
            "rules=false",
            "--approval-granular",
            "mcp=true",
            "--reviewer",
            "auto-review",
        ])
        .command
        {
            Some(Command::Run {
                sandbox: Some(sandbox),
                approval: Some(approval),
                approval_granular,
                reviewer: Some(reviewer),
                yolo: false,
                ..
            }) => {
                assert_eq!(sandbox, "danger-full-access");
                assert_eq!(approval, "granular");
                assert_eq!(approval_granular, ["rules=false", "mcp=true"]);
                assert_eq!(reviewer, "auto-review");
            }
            other => panic!("the policy flags parse together, got {other:?}"),
        }
        // The axes never conflict with a continued session.
        match parse(&[
            "openbutler",
            "run",
            "hi",
            "--session",
            "ses-1",
            "--sandbox",
            "read-only",
        ])
        .command
        {
            Some(Command::Run {
                session: Some(session),
                sandbox: Some(sandbox),
                yolo: false,
                ..
            }) => {
                assert_eq!(session, "ses-1");
                assert_eq!(sandbox, "read-only");
            }
            other => panic!("axes ride a continued session, got {other:?}"),
        }
        match parse(&["openbutler", "run", "hi", "--session", "ses-1", "--yolo"]).command {
            Some(Command::Run {
                session: Some(session),
                yolo: true,
                ..
            }) => assert_eq!(session, "ses-1"),
            other => panic!("--yolo rides a continued session, got {other:?}"),
        }
        assert!(
            Cli::try_parse_from(["openbutler", "run", "hi", "--yolo", "--sandbox", "never"])
                .is_err(),
            "--yolo with --sandbox is a parse error"
        );
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "run",
                "hi",
                "--yolo",
                "--sandbox",
                "read-only"
            ])
            .is_err(),
            "--yolo with a real --sandbox value is a parse error"
        );
        assert!(
            Cli::try_parse_from(["openbutler", "run", "hi", "--yolo", "--approval", "never"])
                .is_err(),
            "--yolo with --approval is a parse error"
        );
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "run",
                "hi",
                "--yolo",
                "--approval-granular",
                "rules=false"
            ])
            .is_err(),
            "--yolo with --approval-granular is a parse error"
        );
        // Closed shapes: unknown values and malformed granular
        // entries refuse at parse, never reach a daemon.
        for arguments in [
            vec!["openbutler", "run", "hi", "--sandbox", "wide-open"],
            vec!["openbutler", "run", "hi", "--approval", "sometimes"],
            vec!["openbutler", "run", "hi", "--reviewer", "robot"],
            vec![
                "openbutler",
                "run",
                "hi",
                "--approval-granular",
                "other=true",
            ],
            vec![
                "openbutler",
                "run",
                "hi",
                "--approval-granular",
                "rules=yes",
            ],
            vec!["openbutler", "run", "hi", "--approval-granular", "rules"],
        ] {
            assert!(
                Cli::try_parse_from(arguments.clone()).is_err(),
                "{arguments:?} must refuse at parse"
            );
        }
    }

    /// The policy family parses: bare shows, set needs a value, and
    /// the routing flags refuse the shapes no payload can carry.
    #[test]
    fn policy_family_parses() {
        match parse(&["openbutler", "policy"]).command {
            Some(Command::Policy { command: None }) => {}
            _ => panic!("bare policy shows"),
        }
        match parse(&["openbutler", "policy", "show"]).command {
            Some(Command::Policy {
                command: Some(PolicyCommand::Show),
            }) => {}
            _ => panic!("policy show shows"),
        }
        match parse(&[
            "openbutler",
            "policy",
            "set",
            "--sandbox",
            "read-only",
            "--approval-granular",
            "rules=false",
            "--reviewer",
            "user",
        ])
        .command
        {
            Some(Command::Policy {
                command:
                    Some(PolicyCommand::Set {
                        sandbox: Some(sandbox),
                        approval: None,
                        approval_granular,
                        reviewer: Some(reviewer),
                        review_timeout: None,
                        approval_timeout: None,
                        review_model: None,
                        session: None,
                        host: false,
                    }),
            }) => {
                assert_eq!(sandbox, "read-only");
                assert_eq!(approval_granular, ["rules=false"]);
                assert_eq!(reviewer, "user");
            }
            _ => panic!("policy set carries the axes"),
        }
        match parse(&[
            "openbutler",
            "policy",
            "set",
            "--session",
            "ses-1",
            "--approval",
            "never",
        ])
        .command
        {
            Some(Command::Policy {
                command:
                    Some(PolicyCommand::Set {
                        session: Some(session),
                        approval: Some(approval),
                        ..
                    }),
            }) => {
                assert_eq!(session, "ses-1");
                assert_eq!(approval, "never");
            }
            _ => panic!("policy set --session carries the stamp target"),
        }
        match parse(&[
            "openbutler",
            "policy",
            "set",
            "--host",
            "--review-timeout",
            "45",
            "--review-model",
            "mock/model-x",
        ])
        .command
        {
            Some(Command::Policy {
                command:
                    Some(PolicyCommand::Set {
                        host: true,
                        review_timeout: Some(45),
                        review_model: Some(model),
                        ..
                    }),
            }) => assert_eq!(model, "mock/model-x"),
            _ => panic!("policy set --host carries the host-seed fields"),
        }
        // No value at all (the routing flags alone do not count).
        for arguments in [
            vec!["openbutler", "policy", "set"],
            vec!["openbutler", "policy", "set", "--session", "ses-1"],
            vec!["openbutler", "policy", "set", "--host"],
        ] {
            assert!(
                Cli::try_parse_from(arguments.clone()).is_err(),
                "{arguments:?} must refuse at parse: set needs a value"
            );
        }
        // A stamp cannot carry host-seed fields.
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "policy",
                "set",
                "--session",
                "ses-1",
                "--sandbox",
                "read-only",
                "--review-timeout",
                "45",
            ])
            .is_err(),
            "--review-timeout conflicts with --session"
        );
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "policy",
                "set",
                "--session",
                "ses-1",
                "--sandbox",
                "read-only",
                "--host",
            ])
            .is_err(),
            "--host conflicts with --session"
        );
    }

    /// The rules family parses: bare lists, add takes its tokens
    /// after `--` (hyphens included), remove takes the printed id.
    #[test]
    fn rules_family_parses() {
        match parse(&["openbutler", "rules"]).command {
            Some(Command::Rules { command: None }) => {}
            _ => panic!("bare rules lists"),
        }
        match parse(&["openbutler", "rules", "list", "--account", "alice"]).command {
            Some(Command::Rules {
                command:
                    Some(RulesCommand::List {
                        account: Some(account),
                    }),
            }) => assert_eq!(account, "alice"),
            _ => panic!("rules list carries the account"),
        }
        match parse(&[
            "openbutler",
            "rules",
            "add",
            "--decision",
            "prompt",
            "--justification",
            "ask first",
            "--",
            "git",
            "status",
        ])
        .command
        {
            Some(Command::Rules {
                command:
                    Some(RulesCommand::Add {
                        decision,
                        justification: Some(justification),
                        account: None,
                        tokens,
                    }),
            }) => {
                assert_eq!(decision, "prompt");
                assert_eq!(justification, "ask first");
                assert_eq!(tokens, ["git", "status"]);
            }
            _ => panic!("rules add carries decision, justification, tokens"),
        }
        match parse(&[
            "openbutler",
            "rules",
            "add",
            "--decision",
            "forbidden",
            "--",
            "rm",
            "-rf",
            "/",
        ])
        .command
        {
            Some(Command::Rules {
                command:
                    Some(RulesCommand::Add {
                        decision, tokens, ..
                    }),
            }) => {
                assert_eq!(decision, "forbidden");
                assert_eq!(tokens, ["rm", "-rf", "/"]);
            }
            _ => panic!("hyphen tokens ride after --"),
        }
        match parse(&["openbutler", "rules", "remove", "rule-1"]).command {
            Some(Command::Rules {
                command:
                    Some(RulesCommand::Remove {
                        rule_id,
                        account: None,
                    }),
            }) => assert_eq!(rule_id, "rule-1"),
            _ => panic!("rules remove carries the id"),
        }
        for arguments in [
            vec!["openbutler", "rules", "add", "--decision", "prompt"],
            vec!["openbutler", "rules", "add", "--", "git"],
            vec![
                "openbutler",
                "rules",
                "add",
                "--decision",
                "shrug",
                "--",
                "git",
            ],
            vec!["openbutler", "rules", "remove"],
        ] {
            assert!(
                Cli::try_parse_from(arguments.clone()).is_err(),
                "{arguments:?} must refuse at parse"
            );
        }
    }

    /// The mcp family parses one-shot shapes only: bare lists, add
    /// carries its transport inline, and the old interactive verb
    /// spellings do not survive as strings.
    #[test]
    fn mcp_family_parses() {
        // Bare plain mcp lists this machine's hosted servers.
        match parse(&["openbutler", "mcp"]).command {
            Some(Command::Mcp { command: None }) => {}
            _ => panic!("bare mcp lists the local machine's servers"),
        }
        // The daemon scope lives under the daemon prefix.
        match parse(&["openbutler", "daemon", "mcp", "list", "--account", "alice"]).command {
            Some(Command::Daemon {
                command:
                    Some(DaemonCommand::Mcp {
                        command:
                            McpCommand::List {
                                account: Some(account),
                            },
                    }),
            }) => assert_eq!(account, "alice"),
            _ => panic!("daemon mcp list carries the account"),
        }
        match parse(&[
            "openbutler",
            "daemon",
            "mcp",
            "add",
            "acme",
            "--account",
            "alice",
            "--command",
            "npx",
            "--arg",
            "-y",
            "--arg",
            "server",
            "--env",
            "TOKEN=HOST_TOKEN",
            "--cwd",
            "/tmp/work",
        ])
        .command
        {
            Some(Command::Daemon {
                command:
                    Some(DaemonCommand::Mcp {
                        command:
                            McpCommand::Add {
                                id,
                                account,
                                command,
                                args,
                                env,
                                cwd,
                                url,
                                ..
                            },
                    }),
            }) => {
                assert_eq!(id, "acme");
                assert_eq!(account.as_deref(), Some("alice"));
                assert_eq!(command.as_deref(), Some("npx"));
                assert_eq!(args, ["-y", "server"]);
                assert_eq!(env, ["TOKEN=HOST_TOKEN"]);
                assert_eq!(cwd.as_deref(), Some("/tmp/work"));
                assert!(url.is_none());
            }
            _ => panic!("daemon mcp add carries the stdio shape"),
        }
        match parse(&[
            "openbutler",
            "daemon",
            "mcp",
            "add",
            "remote1",
            "--url",
            "https://h/mcp",
            "--transport",
            "sse",
            "--header",
            "Authorization=HOST_AUTH",
        ])
        .command
        {
            Some(Command::Daemon {
                command:
                    Some(DaemonCommand::Mcp {
                        command:
                            McpCommand::Add {
                                url,
                                transport,
                                headers,
                                ..
                            },
                    }),
            }) => {
                assert_eq!(url.as_deref(), Some("https://h/mcp"));
                assert_eq!(transport.as_deref(), Some("sse"));
                assert_eq!(headers, ["Authorization=HOST_AUTH"]);
            }
            _ => panic!("daemon mcp add carries the http shape"),
        }
        match parse(&[
            "openbutler",
            "daemon",
            "mcp",
            "auth",
            "github",
            "--account",
            "alice",
        ])
        .command
        {
            Some(Command::Daemon {
                command:
                    Some(DaemonCommand::Mcp {
                        command:
                            McpCommand::Auth {
                                id,
                                account,
                                callback_url,
                            },
                    }),
            }) => {
                assert_eq!(id, "github");
                assert_eq!(account.as_deref(), Some("alice"));
                assert!(callback_url.is_none());
            }
            _ => panic!("daemon mcp auth begins a flow"),
        }
        match parse(&[
            "openbutler",
            "daemon",
            "mcp",
            "auth",
            "github",
            "--callback-url",
            "http://127.0.0.1:8319/oauth/callback?code=abc",
        ])
        .command
        {
            Some(Command::Daemon {
                command:
                    Some(DaemonCommand::Mcp {
                        command:
                            McpCommand::Auth {
                                id, callback_url, ..
                            },
                    }),
            }) => {
                assert_eq!(id, "github");
                assert_eq!(
                    callback_url.as_deref(),
                    Some("http://127.0.0.1:8319/oauth/callback?code=abc")
                );
            }
            _ => panic!("daemon mcp auth completes from the callback"),
        }
        match parse(&[
            "openbutler",
            "daemon",
            "mcp",
            "remove",
            "acme",
            "--account",
            "alice",
        ])
        .command
        {
            Some(Command::Daemon {
                command:
                    Some(DaemonCommand::Mcp {
                        command: McpCommand::Remove { id, account },
                    }),
            }) => {
                assert_eq!(id, "acme");
                assert_eq!(account.as_deref(), Some("alice"));
            }
            _ => panic!("daemon mcp remove carries id and account"),
        }
        // The local scope: stdio shape inline, --url parses (the run
        // refuses it with the daemon redirect, never a usage error).
        match parse(&[
            "openbutler",
            "mcp",
            "add",
            "echo",
            "--command",
            "node",
            "--arg",
            "-y",
            "--arg",
            "server.mjs",
            "--env",
            "TOKEN=HOST_TOKEN",
            "--cwd",
            "/tmp/work",
        ])
        .command
        {
            Some(Command::Mcp {
                command:
                    Some(LocalMcpCommand::Add {
                        id,
                        command,
                        args,
                        env,
                        cwd,
                        url,
                        headers,
                    }),
            }) => {
                assert_eq!(id, "echo");
                assert_eq!(command.as_deref(), Some("node"));
                assert_eq!(args, ["-y", "server.mjs"]);
                assert_eq!(env, ["TOKEN=HOST_TOKEN"]);
                assert_eq!(cwd.as_deref(), Some("/tmp/work"));
                assert!(url.is_none());
                assert!(headers.is_empty());
            }
            _ => panic!("local mcp add carries the stdio shape"),
        }
        match parse(&[
            "openbutler",
            "mcp",
            "add",
            "web",
            "--url",
            "http://192.168.1.50:3000/mcp",
            "--header",
            "Authorization=LAN_TOKEN",
        ])
        .command
        {
            Some(Command::Mcp {
                command:
                    Some(LocalMcpCommand::Add {
                        id, command, url, ..
                    }),
            }) => {
                assert_eq!(id, "web");
                assert!(command.is_none());
                assert_eq!(url.as_deref(), Some("http://192.168.1.50:3000/mcp"));
            }
            _ => panic!("local mcp add parses the http shape"),
        }
        match parse(&["openbutler", "mcp", "remove", "echo"]).command {
            Some(Command::Mcp {
                command: Some(LocalMcpCommand::Remove { id }),
            }) => assert_eq!(id, "echo"),
            _ => panic!("local mcp remove carries the id"),
        }
        // Neither transport is a usage error, and mixing them is too.
        assert!(
            Cli::try_parse_from(["openbutler", "daemon", "mcp", "add", "x"]).is_err(),
            "daemon add needs --command or --url"
        );
        assert!(
            Cli::try_parse_from([
                "openbutler",
                "daemon",
                "mcp",
                "add",
                "x",
                "--command",
                "npx",
                "--url",
                "https://h",
            ])
            .is_err(),
            "--command and --url conflict"
        );
        assert!(
            Cli::try_parse_from(["openbutler", "daemon", "mcp", "add", "x", "--arg", "-y"])
                .is_err(),
            "--arg requires --command"
        );
        assert!(
            Cli::try_parse_from(["openbutler", "daemon", "mcp", "frobnicate"]).is_err(),
            "unknown daemon mcp subcommands refuse at parse"
        );
        assert!(
            Cli::try_parse_from(["openbutler", "mcp", "frobnicate"]).is_err(),
            "unknown local mcp subcommands refuse at parse"
        );
    }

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
