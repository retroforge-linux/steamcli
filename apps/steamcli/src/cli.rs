//! Command-line definition.

use clap::{Args, Parser, Subcommand};

/// Headless Steam client: download and update games, sync Steam Cloud saves.
#[derive(Debug, Parser)]
#[command(name = "steamcli", version, about)]
pub struct Cli {
    /// Print results as JSON on stdout (messages still go to stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// More logging (-v info, -vv debug). RUST_LOG overrides it.
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Sign in: opens a local web page (QR code or password) and shows the QR code here.
    Login(LoginArgs),
    /// Forget the saved login on this computer.
    Logout,
    /// Check the saved login with Steam and show the account.
    Whoami,
    /// Your library, and details of any app.
    #[command(subcommand)]
    Apps(AppsCommand),
}

#[derive(Debug, Subcommand)]
pub enum AppsCommand {
    /// List the games and applications you own.
    List(ListArgs),
    /// Show an app's platforms, branches, depots and Steam Cloud quota.
    Info(InfoArgs),
}

#[derive(Debug, Args)]
pub struct ListArgs {
    /// Every type: also DLC, tools, soundtracks, videos, …
    #[arg(long)]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct InfoArgs {
    /// The app's id, as in store.steampowered.com/app/<id>.
    pub app_id: u32,
}

#[derive(Debug, Args)]
pub struct LoginArgs {
    /// Ask for the account name, password and Steam Guard code in the
    /// terminal instead (no web page, no QR code). Reads from stdin when it
    /// isn't a terminal.
    #[arg(long)]
    pub terminal: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_global_flags_after_the_command() {
        let cli =
            Cli::try_parse_from(["steamcli", "login", "--terminal", "--json", "-vv"]).unwrap();
        assert!(cli.json);
        assert_eq!(cli.verbose, 2);
        assert!(matches!(
            cli.command,
            Command::Login(LoginArgs { terminal: true })
        ));
    }

    #[test]
    fn parses_apps_subcommands() {
        let list = Cli::try_parse_from(["steamcli", "apps", "list", "--all"]).unwrap();
        assert!(matches!(
            list.command,
            Command::Apps(AppsCommand::List(ListArgs { all: true }))
        ));
        let info = Cli::try_parse_from(["steamcli", "apps", "info", "440"]).unwrap();
        assert!(matches!(
            info.command,
            Command::Apps(AppsCommand::Info(InfoArgs { app_id: 440 }))
        ));
        assert!(Cli::try_parse_from(["steamcli", "apps", "info", "tf2"]).is_err());
    }
}
