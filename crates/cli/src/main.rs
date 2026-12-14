//! OpenButler command-line client: status, sessions, and (per slice) the
//! rest of the surface.

fn main() -> std::process::ExitCode {
    // Building the clap tree recurses through every subcommand enum
    // (daemon -> mcp -> add is three levels of derive-generated
    // builders on top of the root); on the 1 MiB default Windows
    // main-thread stack that overflows before the first argument is
    // even parsed. Run the entry on a thread with an explicit large
    // stack so the tree depth, not the platform default, is the
    // limit. A failed spawn falls back to calling inline.
    match std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(openbutler_cli::main_entry)
    {
        Ok(handle) => match handle.join() {
            Ok(code) => code,
            Err(_) => {
                eprintln!("openbutler: the command panicked");
                std::process::ExitCode::from(1)
            }
        },
        Err(_) => openbutler_cli::main_entry(),
    }
}
