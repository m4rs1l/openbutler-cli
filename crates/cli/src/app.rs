//! The composition root: parse through the visibility tree, run
//! one command, print, and pick the exit code.

use crate::args::Cli;
use crate::args::Command;
use crate::args::DaemonCommand;
#[cfg(feature = "tui")]
use crate::backend;
use crate::commands;
use crate::commands::run;
use crate::data_dir;
use crate::dispatch::execute;
use crate::error::CliError;
#[cfg(feature = "tui")]
use crate::settings;
use crate::visibility;
use clap::FromArgMatches;
use clap::error::ErrorKind;
#[cfg(feature = "tui")]
use std::io::IsTerminal;
use std::io::Write;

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
    let _surface_workspace = surface_workspace(cli.workspace);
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
            return run_surface(_surface_workspace);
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
                let mut out = std::io::stdout();
                let mut err = std::io::stderr();
                run::run(
                    &data_dir::data_dir(),
                    run::RunOptions {
                        workspace_root: workspace.map(std::path::PathBuf::from),
                        session_id: session,
                        provider_id: provider,
                        model_id: model,
                        sandbox_mode: axes.sandbox_mode,
                        approval_policy: axes.approval_policy,
                        approvals_reviewer: axes.approvals_reviewer,
                        ..run::RunOptions::new(request)
                    },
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
/// The bare surface's workspace resolution: an explicit path binds
/// that folder on this machine, the reserved `none` binds nothing
/// (the container default), and absent means the directory the
/// surface was launched from. `run` keeps its explicit-only rule;
/// this is the interactive surface's convenience default.
fn surface_workspace(flag: Option<String>) -> Option<String> {
    match flag {
        Some(value) if value == "none" => None,
        Some(path) => Some(crate::commands::run::absolute_string(std::path::Path::new(
            &path,
        ))),
        None => std::env::current_dir()
            .ok()
            .map(|cwd| cwd.display().to_string()),
    }
}

#[cfg(feature = "tui")]
fn run_surface(workspace_root: Option<String>) -> std::process::ExitCode {
    let data_dir = data_dir::data_dir();
    let session = match openbutler_tui::session::Session::open(move || {
        let workspace_root = workspace_root.clone();
        async move { backend::ClientBackend::connect(&data_dir, workspace_root).await }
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
