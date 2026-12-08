//! The subcommands, plus what they share: the token store and output.

pub mod account;
pub mod apps;
pub mod cloud;
pub mod install;
pub mod login;

use anyhow::Context;
use serde::Serialize;
use std::sync::Arc;
use steamcli_core::credentials::{self, StoreKind, TokenStore};
use steamcli_core::session::{self, Endpoint, Session};

/// Where results go: human text, or with `--json` a `result` event (see
/// [`crate::events`]).
#[derive(Debug, Clone, Copy)]
pub struct Output {
    pub json: bool,
    /// The command, as `result` events name it.
    pub command: &'static str,
}

impl Output {
    /// Print a result: `data` as a `result` event, or `human` as text.
    pub fn result(&self, data: &impl Serialize, human: &str) -> anyhow::Result<()> {
        if self.json {
            crate::events::emit(&crate::events::Event::Result {
                command: self.command,
                data: serde_json::to_value(data)?,
            });
        } else {
            println!("{human}");
        }
        Ok(())
    }
}

/// Run blocking work (keyring and file access) off the async runtime.
pub async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(f)
        .await
        .context("background task failed")?
}

/// The configured credential store (`STEAMCLI_TOKEN_STORE`, default auto).
pub async fn token_store() -> anyhow::Result<Arc<dyn TokenStore>> {
    blocking(|| {
        let kind = StoreKind::from_env()?;
        let dir = steamcli_core::paths::config_dir()?;
        Ok(credentials::open(kind, &dir)?)
    })
    .await
}

/// Connect and log on with the saved login.
pub async fn logon() -> anyhow::Result<Session> {
    let store = token_store().await?;
    let creds = blocking(move || Ok(store.load()?))
        .await?
        .ok_or(steamcli_core::Error::NotLoggedIn)?;
    let (conn, events) = session::connect(&Endpoint::from_env()).await?;
    Ok(Session::logon(conn, events, &creds).await?)
}
