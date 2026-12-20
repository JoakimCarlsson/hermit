//! Entry point of the `hermit-mcp` server.

use std::process::ExitCode;

use hermit_mcp::config::{self, Command};

/// Parses the command line and serves MCP; exit status 2 for usage errors, 1 for runtime errors.
#[tokio::main]
async fn main() -> ExitCode {
    match config::parse(std::env::args().skip(1)) {
        Ok(Command::Help) => {
            print!("{}", config::USAGE);
            ExitCode::SUCCESS
        }
        Ok(Command::Version) => {
            println!("hermit-mcp {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        Ok(Command::Replay(dir)) => match hermit_agent::write_replay(&dir) {
            Ok(path) => {
                println!("{}", path.display());
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("hermit-mcp: cannot replay {}: {error}", dir.display());
                ExitCode::FAILURE
            }
        },
        Ok(Command::Serve(config)) => match hermit_mcp::run(config).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("hermit-mcp: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("hermit-mcp: {error}\nTry --help.");
            ExitCode::from(2)
        }
    }
}
