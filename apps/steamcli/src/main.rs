mod cli;
mod commands;
mod events;
mod format;
mod progress;

use clap::Parser;
use cli::{Cli, Command};
use commands::Output;
use std::io::Write;

#[tokio::main]
async fn main() {
    let cli = Cli::try_parse().unwrap_or_else(|e| usage_error(e));
    init_logging(cli.verbose, cli.json);
    if cli.json {
        events::report_panics();
        if !handles_interrupts(&cli.command) {
            cancel_on_interrupt();
        }
    }
    let out = Output {
        json: cli.json,
        command: command_name(&cli.command),
    };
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
        Command::Cloud(cmd) => with_library(&cli, |l| commands::cloud::run(cmd, l, out)).await,
    };
    let code = match result {
        Ok(()) => 0,
        Err(e) => report(&e, out.json),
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

/// The error as text on stderr, or as the last JSON event. Its exit code.
fn report(e: &anyhow::Error, json: bool) -> i32 {
    let exit = exit_code(e);
    if json {
        events::emit(&events::Event::Error {
            code: events::error_code(e),
            message: format!("{e:#}"),
            exit,
        });
    } else {
        // Messages may carry names from Steam or other computers.
        eprintln!("error: {}", format::clean(&format!("{e:#}")));
    }
    exit
}

/// Bad arguments: clap's message, or with `--json` an `error` event
/// (`--help` and `--version` print as usual).
fn usage_error(e: clap::Error) -> ! {
    let json = std::env::args().any(|a| a == "--json");
    if json && e.use_stderr() {
        events::emit(&events::Event::Error {
            code: "usage",
            message: e.to_string().trim().to_string(),
            exit: 2,
        });
        std::process::exit(2);
    }
    e.exit()
}

/// Commands that handle Ctrl-C themselves: downloads stop gracefully, a
/// login is cancelled.
fn handles_interrupts(command: &Command) -> bool {
    matches!(
        command,
        Command::Login(_) | Command::Install(_) | Command::Update(_) | Command::Verify(_)
    )
}

/// With `--json`, SIGINT still ends the stream properly: an `error` with
/// code `cancelled`, exit 130.
fn cancel_on_interrupt() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::interrupt()) {
        Ok(mut sigint) => {
            tokio::spawn(async move {
                if sigint.recv().await.is_some() {
                    events::emit(&events::Event::Error {
                        code: "cancelled",
                        message: "interrupted".into(),
                        exit: 130,
                    });
                    std::process::exit(130);
                }
            });
        }
        Err(e) => tracing::warn!("cannot watch for Ctrl-C: {e}"),
    }
}

/// How the command is named in `result` events.
fn command_name(command: &Command) -> &'static str {
    match command {
        Command::Login(_) => "login",
        Command::Logout => "logout",
        Command::Whoami => "whoami",
        Command::Apps(cli::AppsCommand::List(_)) => "apps list",
        Command::Apps(cli::AppsCommand::Info(_)) => "apps info",
        Command::Install(_) => "install",
        Command::Update(_) => "update",
        Command::Verify(_) => "verify",
        Command::Uninstall(_) => "uninstall",
        Command::Installed => "installed",
        Command::Cloud(cli::CloudCommand::List(_)) => "cloud list",
        Command::Cloud(cli::CloudCommand::Sync(_)) => "cloud sync",
    }
}

/// Logs on stderr. With `--json`, warnings also become `warning` events on
/// stdout, and stderr stays quiet unless `-v` or RUST_LOG asks for logs.
fn init_logging(verbose: u8, json: bool) {
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::LevelFilter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let default = match (verbose, json) {
        (0, true) => "off",
        (0, false) => "warn",
        (1, _) => "info",
        _ => "debug",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let logs = tracing_subscriber::fmt::layer()
        .with_writer(std::io::stderr)
        .with_target(false)
        .with_filter(filter);
    let warnings = json.then(|| events::Warnings.with_filter(LevelFilter::WARN));
    tracing_subscriber::registry()
        .with(logs)
        .with(warnings)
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
