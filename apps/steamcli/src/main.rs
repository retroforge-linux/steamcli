mod cli;
mod commands;
mod format;
mod progress;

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
        Command::Install(args) => {
            with_library(&cli, |l| commands::install::install(args, l, out)).await
        }
        Command::Update(args) => {
            with_library(&cli, |l| commands::install::update(args, l, out)).await
        }
        Command::Verify(args) => {
            with_library(&cli, |l| commands::install::verify(args, l, out)).await
        }
        Command::Uninstall(args) => commands::install::open_library(cli.library.clone())
            .and_then(|l| commands::install::uninstall(args, l, out)),
        Command::Installed => commands::install::open_library(cli.library.clone())
            .and_then(|l| commands::install::installed(l, out)),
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

async fn with_library<F, Fut>(cli: &Cli, run: F) -> anyhow::Result<()>
where
    F: FnOnce(steamcli_core::install::Library) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    run(commands::install::open_library(cli.library.clone())?).await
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

/// 130 for a cancelled login or a stopped download (like a shell's
/// Ctrl-C), 1 for other errors.
fn exit_code(e: &anyhow::Error) -> i32 {
    match e.downcast_ref::<steamcli_core::Error>() {
        Some(steamcli_core::Error::Cancelled | steamcli_core::Error::Stopped) => 130,
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruptions_exit_with_130() {
        let code = |e: steamcli_core::Error| exit_code(&e.into());
        assert_eq!(code(steamcli_core::Error::Cancelled), 130);
        assert_eq!(code(steamcli_core::Error::Stopped), 130);
        assert_eq!(code(steamcli_core::Error::NotInstalled(1)), 1);
    }
}
