//! Command-line definition.

use clap::{Args, Parser, Subcommand};

/// Headless Steam client: download and update games, sync Steam Cloud saves.
#[derive(Debug, Parser)]
#[command(name = "steamcli", bin_name = "steamcli", version, about)]
pub struct Cli {
    /// Print results as JSON on stdout (messages still go to stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// More logging (-v info, -vv debug). RUST_LOG overrides it.
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    pub verbose: u8,

    /// Library folder (the one holding `steamapps`), e.g. a Steam library
    /// like ~/.local/share/Steam. Default: steamcli's own,
    /// ~/.local/share/steamcli/library.
    #[arg(long, global = true, env = "STEAMCLI_LIBRARY", value_name = "PATH")]
    pub library: Option<std::path::PathBuf>,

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
    /// Download and install a game (resumes an interrupted download).
    Install(InstallArgs),
    /// Update installed games.
    Update(UpdateArgs),
    /// Check every file of an installed game and repair what's wrong.
    Verify(AppArg),
    /// Remove an installed game.
    Uninstall(UninstallArgs),
    /// List the games installed in the library.
    Installed,
    /// Steam Cloud saves: see them, and sync them both ways.
    #[command(subcommand)]
    Cloud(CloudCommand),
    /// Steam's shader pre-cache (Vulkan pipeline caches) for a game.
    #[command(subcommand)]
    Shaders(ShadersCommand),
    /// Run a game with steamcli answering its Steam calls (achievements, stats,
    /// friends, lobbies…) through steamcli's steamclient.so.
    #[command(subcommand)]
    Game(GameCommand),
    /// The Steam Workshop items you subscribe to for a game.
    #[command(subcommand)]
    Workshop(WorkshopCommand),
}

#[derive(Debug, Subcommand)]
pub enum WorkshopCommand {
    /// Download and update the items you subscribe to for an installed game,
    /// into the library's steamapps/workshop, as `game run` does before the
    /// game starts.
    Sync(AppArg),
}

#[derive(Debug, Subcommand)]
pub enum ShadersCommand {
    /// Download the game's shader pre-cache into the library's
    /// steamapps/shadercache/<appid>: the bucket every GPU shares, and the
    /// bucket of each engine the game has recorded pipelines for.
    Fetch(AppArg),
}

#[derive(Debug, Subcommand)]
pub enum GameCommand {
    /// Start a game's command and answer its Steam calls until it exits; exits with the
    /// game's code. Without Steam the game still starts: stats and play time are kept and
    /// sent later.
    Run(GameRunArgs),
}

#[derive(Debug, Args)]
pub struct GameRunArgs {
    pub app_id: u32,
    /// The game's folder. Default: where the library has it installed.
    #[arg(long, value_name = "PATH")]
    pub install_dir: Option<std::path::PathBuf>,
    /// Start without signing in to Steam (Steam's offline mode).
    #[arg(long)]
    pub offline: bool,
    /// The Unix socket of a frontend that shows a keyboard when the game asks for one
    /// (see the README). Without it the game hears there is none.
    #[arg(long, env = "STEAMCLI_TEXT_INPUT", value_name = "SOCKET")]
    pub text_input: Option<std::path::PathBuf>,
    /// The game's command line, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<std::ffi::OsString>,
}

#[derive(Debug, Subcommand)]
pub enum CloudCommand {
    /// A game's files in Steam Cloud and here, and what a sync would do.
    List(CloudArgs),
    /// Sync a game's saves both ways: run it before and after playing.
    Sync(SyncArgs),
    /// Delete files from Steam Cloud and from this computer (a sync never
    /// deletes a game's last save; this does).
    Delete(DeleteArgs),
}

#[derive(Debug, Args)]
pub struct CloudArgs {
    pub app_id: u32,
    /// Whose save locations: linux, or windows (Proton). Default: the
    /// installed version, else Linux when the game has one.
    #[arg(long, value_parser = ["linux", "windows"])]
    pub os: Option<String>,
    /// A Wine or Proton prefix holding a Windows game's saves. Default:
    /// the game's Proton prefix in the library (steamapps/compatdata).
    #[arg(long)]
    pub prefix: Option<std::path::PathBuf>,
}

#[derive(Debug, Args)]
pub struct SyncArgs {
    #[command(flatten)]
    pub target: CloudArgs,
    /// Which side wins files changed both here and in the Cloud.
    #[arg(long, value_enum)]
    pub prefer: Option<Side>,
    /// Only show what would change.
    #[arg(long)]
    pub dry_run: bool,
}

#[derive(Debug, Args)]
pub struct DeleteArgs {
    #[command(flatten)]
    pub target: CloudArgs,
    /// Cloud names, as `cloud list` shows them (quote them).
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    pub names: Vec<String>,
    /// Every file the game keeps in Steam Cloud.
    #[arg(long)]
    pub all: bool,
    /// Don't ask for confirmation.
    #[arg(short, long)]
    pub yes: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum Side {
    Local,
    Remote,
}

#[derive(Debug, Args)]
pub struct InstallArgs {
    pub app_id: u32,
    /// Which version: linux, windows (for Proton) or macos. Default: Linux
    /// when the game has one.
    #[arg(long, value_parser = ["linux", "windows", "macos"])]
    pub os: Option<String>,
    /// When a version for another OS than --os is installed, remove it first,
    /// once the new one is known to fit in its place. Default: an error.
    #[arg(long, requires = "os")]
    pub replace: bool,
    /// A beta branch (`apps info` lists them). Default: public.
    #[arg(long)]
    pub branch: Option<String>,
    /// Steam's language name, e.g. english, german, french. Default: english.
    #[arg(long)]
    pub language: Option<String>,
    /// Leave out the DLC you own, also from later updates (Steam's DisabledDLC).
    #[arg(long)]
    pub no_dlc: bool,
    #[command(flatten)]
    pub space: SpaceArgs,
}

#[derive(Debug, Args)]
pub struct SpaceArgs {
    /// Refuse a download that would leave less than this free on the disk.
    /// One that doesn't fit at all is always refused.
    #[arg(
        long,
        env = "STEAMCLI_KEEP_FREE",
        value_name = "BYTES",
        default_value_t = 0
    )]
    pub keep_free: u64,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Games to update.
    #[arg(required_unless_present = "all", conflicts_with = "all")]
    pub app_ids: Vec<u32>,
    /// Update every installed game.
    #[arg(long)]
    pub all: bool,
    /// Only find out which games have an update (nothing is downloaded or
    /// changed, and a running install isn't waited for).
    #[arg(long)]
    pub check: bool,
    #[command(flatten)]
    pub space: SpaceArgs,
}

#[derive(Debug, Args)]
pub struct AppArg {
    pub app_id: u32,
}

#[derive(Debug, Args)]
pub struct UninstallArgs {
    pub app_id: u32,
    /// Don't ask for confirmation.
    #[arg(short, long)]
    pub yes: bool,
}

#[derive(Debug, Subcommand)]
pub enum AppsCommand {
    /// List the games and applications you own.
    List(ListArgs),
    /// Show an app's platforms, branches, depots and Steam Cloud quota.
    Info(InfoArgs),
    /// The apps you own that need more than their own depots: other apps' depots
    /// (`depotfromapp`, the Steamworks redistributables, a publisher's launcher) and
    /// install scripts (named in app info, or in the kept manifests of an installed
    /// game). Changes nothing.
    Survey(ListArgs),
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

    #[test]
    fn parses_install_commands() {
        let cli = Cli::try_parse_from([
            "steamcli",
            "install",
            "500",
            "--os",
            "windows",
            "--no-dlc",
            "--library",
            "/g",
        ])
        .unwrap();
        assert_eq!(cli.library.as_deref(), Some(std::path::Path::new("/g")));
        let Command::Install(args) = cli.command else {
            panic!("not install");
        };
        assert_eq!(
            (args.app_id, args.os.as_deref(), args.no_dlc),
            (500, Some("windows"), true)
        );
        assert!(Cli::try_parse_from(["steamcli", "install", "1", "--os", "amiga"]).is_err());
        assert!(
            Cli::try_parse_from(["steamcli", "update"]).is_err(),
            "ids or --all"
        );
        assert!(Cli::try_parse_from(["steamcli", "update", "1", "--all"]).is_err());
        let all = Cli::try_parse_from(["steamcli", "update", "--all"]).unwrap();
        assert!(matches!(
            all.command,
            Command::Update(UpdateArgs { all: true, .. })
        ));
    }

    #[test]
    fn parses_update_check() {
        let cli =
            Cli::try_parse_from(["steamcli", "update", "--check", "--all", "--json"]).unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Command::Update(UpdateArgs {
                all: true,
                check: true,
                ..
            })
        ));
        let ids = Cli::try_parse_from(["steamcli", "update", "440", "500", "--check"]).unwrap();
        let Command::Update(args) = ids.command else {
            panic!("not update");
        };
        assert_eq!(
            (args.app_ids, args.all, args.check),
            (vec![440, 500], false, true)
        );
        assert!(
            Cli::try_parse_from(["steamcli", "update", "--check"]).is_err(),
            "ids or --all"
        );
        let plain = Cli::try_parse_from(["steamcli", "update", "440"]).unwrap();
        assert!(matches!(
            plain.command,
            Command::Update(UpdateArgs { check: false, .. })
        ));
    }

    #[test]
    fn parses_shaders_fetch() {
        let cli =
            Cli::try_parse_from(["steamcli", "shaders", "fetch", "3405340", "--json"]).unwrap();
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Command::Shaders(ShadersCommand::Fetch(AppArg { app_id: 3405340 }))
        ));
        assert!(Cli::try_parse_from(["steamcli", "shaders", "fetch"]).is_err());
    }

    #[test]
    fn parses_workshop_sync() {
        let cli = Cli::try_parse_from(["steamcli", "workshop", "sync", "294100"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Workshop(WorkshopCommand::Sync(AppArg { app_id: 294100 }))
        ));
    }
}
