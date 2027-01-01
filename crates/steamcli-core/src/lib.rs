//! steamcli's Steam logic: session, login, saved credentials, the account's
//! library, installs, Cloud saves and shader pre-caches.

pub mod cloud;
pub mod credentials;
pub mod format;
pub mod install;
pub mod library;
pub mod login;
pub mod paths;
pub mod session;
pub mod shaders;

pub use credentials::{Credentials, TokenStore};
pub use session::{Endpoint, Session};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Net(#[from] net::Error),
    #[error(transparent)]
    Auth(#[from] auth::Error),
    #[error("{context}: {source}")]
    Io {
        context: String,
        source: std::io::Error,
    },
    #[error("credential store: {0}")]
    Store(String),
    #[error("not logged in; run `steamcli login`")]
    NotLoggedIn,
    #[error("Steam rejected the saved login ({0}); run `steamcli login` again")]
    LoginRejected(String),
    #[error("login cancelled")]
    Cancelled,
    #[error("cannot find your home folder; set HOME or XDG_CONFIG_HOME")]
    NoHome,
    #[error("{0}")]
    Config(String),
    #[error("could not read Steam's info for app {0}")]
    AppInfoUnreadable(u32),
    #[error(transparent)]
    Depot(#[from] depot::Error),
    #[error("Steam has no app {0}")]
    UnknownApp(u32),
    #[error("app {0} is not installed in this library")]
    NotInstalled(u32),
    #[error(
        "{app} has nothing to download for {os} on this account (try --os windows to run it with Proton)"
    )]
    NoContent { app: String, os: String },
    #[error(
        "the {installed} version is installed; `steamcli uninstall` it first to install the {requested} one, \
         or pass --replace"
    )]
    OsChange {
        installed: String,
        requested: String,
    },
    #[error("no branch {0:?}; `steamcli apps info <appid>` lists them")]
    NoBranch(String),
    #[error("branch {0:?} needs a password, which steamcli doesn't support yet")]
    BranchPassword(String),
    #[error("Steam offered no usable content servers")]
    NoContentServers,
    #[error("another steamcli is already working on app {0}")]
    Busy(u32),
    #[error("not enough disk space: {0}")]
    NoSpace(install::Space),
    #[error("download stopped; run the same command again to continue where it left off")]
    Stopped,
    #[error("app {0} doesn't keep anything in Steam Cloud")]
    NoCloud(u32),
    #[error(
        "{0} Cloud file(s) changed both here and in the Cloud since the last sync; \
         keep one side with --prefer local or --prefer remote (`steamcli cloud list` shows them)"
    )]
    CloudConflict(usize),
    #[error("Steam Cloud: {0}")]
    Cloud(String),
    #[error("this account's license doesn't give app {0}'s shader pre-cache")]
    NoShaderAccess(u32),
}

pub type Result<T> = std::result::Result<T, Error>;
