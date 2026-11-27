//! `devtool`: the browser extension dev server and its release helpers.

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(name = "devtool", version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Builds the extension, sideloads it into an isolated browser and hot swaps every rebuild
    /// into it.
    Dev(devtool::DevArgs),
    /// Packs the Chrome production build into a signed `.crx`.
    Crx,
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    let outcome = match Cli::parse().command {
        Command::Dev(args) => Box::pin(devtool::run_dev(args)).await,
        Command::Crx => devtool::crx::run().await,
    };
    match outcome {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            devtool::log_event(&format!("Fatal: {error}"));
            std::process::ExitCode::FAILURE
        }
    }
}
