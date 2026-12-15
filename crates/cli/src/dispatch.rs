//! One routed command: the dispatch from a parsed tree to its
//! verb's handler.

use crate::args::Command;
use crate::args::{
    ConfigCommand, DaemonCommand, DeviceCommand, ExecutorCommand, KeysCommand, McpCommand,
    ModelsCommand, NotificationsCommand, OnOff, PolicyCommand, ProvidersCommand, UserCommand,
};
use crate::commands;
use crate::commands::run;
use crate::commands::session::EnsureDaemon;
use crate::error::CliError;
use crate::uninstall;

/// The composition root's host bringer: the session gate's
/// `EnsureDaemon` port, wired to the daemon lifecycle's own start.
pub(crate) struct DaemonStarter;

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
/// The daemon-scope MCP request for one `daemon mcp` invocation:
/// the clap shape carried whole, decisions stay in the daemon.
fn daemon_mcp_request(command: McpCommand) -> commands::mcp::McpRequest {
    match command {
        McpCommand::List { account } => commands::mcp::McpRequest::List { account },
        McpCommand::Add {
            id,
            account,
            command,
            args,
            env,
            cwd,
            url,
            transport,
            headers,
            oauth,
            oauth_scopes,
            oauth_client_id_env,
            oauth_client_secret_env,
        } => commands::mcp::McpRequest::Add(Box::new(commands::mcp::AddArgs {
            account,
            id,
            command,
            args,
            env,
            cwd,
            url,
            transport,
            headers,
            oauth,
            oauth_scopes,
            oauth_client_id_env,
            oauth_client_secret_env,
        })),
        McpCommand::Auth {
            id,
            account,
            callback_url,
        } => commands::mcp::McpRequest::Auth {
            account,
            id,
            callback_url,
        },
        McpCommand::Remove { id, account } => commands::mcp::McpRequest::Remove { account, id },
    }
}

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
            DaemonCommand::Mcp { command } => {
                commands::mcp::run(data_dir, daemon_mcp_request(command), ensure).await
            }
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
                &mut std::io::stdout(),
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
        Command::Providers { command } => match command {
            Some(ProvidersCommand::Add {
                id,
                url,
                npm,
                keys,
                key_stdin,
            }) => commands::providers::add(data_dir, id, url, npm, keys, key_stdin, ensure).await,
            Some(ProvidersCommand::Remove { id }) => {
                commands::providers::remove(data_dir, id, ensure).await
            }
            Some(ProvidersCommand::List { limit, filter }) => {
                commands::providers::list(data_dir, limit, filter, ensure).await
            }
            None => {
                commands::providers::list(
                    data_dir,
                    commands::providers::DEFAULT_LIMIT,
                    None,
                    ensure,
                )
                .await
            }
        },
        Command::Models { command } => match command {
            ModelsCommand::Add { provider, model } => {
                commands::models::add(data_dir, provider, model, ensure).await
            }
            ModelsCommand::Remove { provider, model } => {
                commands::models::remove(data_dir, provider, model, ensure).await
            }
        },

        Command::Mcp { command } => commands::local_mcp::run(data_dir, command).await,
        Command::Sandbox { command } => commands::sandbox::run(data_dir, command, ensure).await,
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
        Command::Policy { command } => match command {
            Some(PolicyCommand::Set {
                sandbox,
                approval,
                approval_granular,
                reviewer,
                review_timeout,
                approval_timeout,
                review_model,
                session,
                host,
            }) => {
                commands::policy::set(
                    data_dir,
                    commands::policy::SetArgs {
                        sandbox,
                        approval,
                        approval_granular,
                        reviewer,
                        review_timeout,
                        approval_timeout,
                        review_model,
                        session,
                        host,
                    },
                    ensure,
                )
                .await
            }
            None | Some(PolicyCommand::Show) => commands::policy::show(data_dir, ensure).await,
        },
        Command::Rules { command } => commands::rules::run(data_dir, command, ensure).await,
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
        Command::Run {
            request,
            workspace,
            session,
            provider,
            model,
            sandbox,
            approval,
            approval_granular,
            reviewer,
            yolo,
        } => {
            let axes = run::run_policy_axes(
                sandbox.as_deref(),
                approval.as_deref(),
                &approval_granular,
                reviewer.as_deref(),
                yolo,
            )
            .map_err(CliError::Answer)?;
            let mut out = Vec::new();
            let mut err = Vec::new();
            let options = run::RunOptions {
                workspace_root: workspace.map(std::path::PathBuf::from),
                session_id: session,
                provider_id: provider,
                model_id: model,
                sandbox_mode: axes.sandbox_mode,
                approval_policy: axes.approval_policy,
                approvals_reviewer: axes.approvals_reviewer,
                ..run::RunOptions::new(request)
            };
            run::run(data_dir, options, &mut out, &mut err).await?;
            let mut text = String::from_utf8_lossy(&out).into_owned();
            if !err.is_empty() {
                text.push_str(&String::from_utf8_lossy(&err));
            }
            Ok(text)
        }
    }
}
