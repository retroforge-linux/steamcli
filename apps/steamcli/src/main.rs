mod cli;
mod commands;
mod format;

use clap::Parser;
use cli::{Cli, Command};
use commands::Output;
use std::io::Write;

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    init_logging(cli.verbose);
    let out = Output { json: cli.json };
    let result = match &cli.command {
        Command::Login(args) => commands::login::run(args, out).await,
        Command::Logout => commands::account::logout(out).await,
        Command::Whoami => commands::account::whoami(out).await,
        Command::Apps(cmd) => commands::apps::run(cmd, out).await,
    };
    let code = match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e:#}");
            exit_code(&e)
        }
    };
    let _ = std::io::stdout().flush();
    // Exit now: a terminal prompt may still be blocked reading stdin, and the
    // runtime would wait for it on shutdown.
    std::process::exit(code);
}

fn init_logging(verbose: u8) {
    let default = match verbose {
        0 => "warn",
        1 => "info",
        _ => "debug",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .with_target(false)
        .init();
}

/// 130 for a cancelled login (like a shell's Ctrl-C), 1 for other errors.
fn exit_code(e: &anyhow::Error) -> i32 {
    match e.downcast_ref::<steamcli_core::Error>() {
        Some(steamcli_core::Error::Cancelled) => 130,
        _ => 1,
    }
}
