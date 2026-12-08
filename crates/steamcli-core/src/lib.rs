//! steamcli's Steam logic: session, login and saved credentials (later:
//! library, installs and Cloud saves).

pub mod credentials;
pub mod library;
pub mod login;
pub mod paths;
pub mod session;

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
}

pub type Result<T> = std::result::Result<T, Error>;
