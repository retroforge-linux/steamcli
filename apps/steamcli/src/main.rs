mod cli;
mod commands;
mod events;
mod format;
mod logs;
mod progress;

use clap::Parser;
use cli::{Cli, Command};
use commands::Output;
use std::io::Write;

#[tokio::main]
async fn main() {
    let cli = Cli::try_parse().unwrap_or_else(|e| usage_error(e));
    logs::init(cli.verbose, cli.json);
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
        Command::Apps(cmd) => commands::apps::run(cmd, cli.library.clone(), out).await,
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
        Command::Shaders(cmd) => with_library(&cli, |l| commands::shaders::run(cmd, l, out)).await,
        Command::Workshop(cmd) => {
            with_library(&cli, |l| commands::workshop::run(cmd, l, out)).await
        }
        Command::Game(cli::GameCommand::Run(args)) => {
            // The game's exit code is ours.
            match commands::game::run(args, cli.library.clone(), out).await {
                Ok(code) => {
                    let _ = std::io::stdout().flush();
                    std::process::exit(code);
                }
                Err(e) => Err(e),
            }
        }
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
            space: events::space(e),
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
            space: None,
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
        Command::Login(_)
            | Command::Install(_)
            | Command::Update(cli::UpdateArgs { check: false, .. })
            | Command::Verify(_)
            | Command::Shaders(_)
            // Signals go to the game; steamcli ends with it.
            | Command::Game(_)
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
                        space: None,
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
        Command::Apps(cli::AppsCommand::Survey(_)) => "apps survey",
        Command::Install(_) => "install",
        Command::Update(_) => "update",
        Command::Verify(_) => "verify",
        Command::Uninstall(_) => "uninstall",
        Command::Installed => "installed",
        Command::Cloud(cli::CloudCommand::List(_)) => "cloud list",
        Command::Cloud(cli::CloudCommand::Sync(_)) => "cloud sync",
        Command::Cloud(cli::CloudCommand::Delete(_)) => "cloud delete",
        Command::Shaders(cli::ShadersCommand::Fetch(_)) => "shaders fetch",
        Command::Game(cli::GameCommand::Run(_)) => "game run",
        Command::Workshop(cli::WorkshopCommand::Sync(_)) => "workshop sync",
    }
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
