//! The subcommands, plus what they share: the token store and output.

pub mod account;
pub mod apps;
pub mod cloud;
pub mod game;
pub mod install;
pub mod login;
pub mod shaders;
pub mod workshop;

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

/// Asking needs a terminal, and never happens with `--json`; `hint` says
/// how to go without (`--yes`).
pub fn can_ask(json: bool, hint: String) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    if json || !std::io::stdin().is_terminal() {
        return Err(crate::events::coded("confirmation_required", hint));
    }
    Ok(())
}

/// `question [y/N]` on stderr: yes only for `y` or `yes`.
pub fn ask(question: &str) -> anyhow::Result<bool> {
    use std::io::{BufRead, Write};
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// Connect and log on with the saved login.
pub async fn logon() -> anyhow::Result<Session> {
    let store = token_store().await?;
    let creds = blocking(move || Ok(store.load()?))
        .await?
        .ok_or(steamcli_core::Error::NotLoggedIn)?;
    let config = steamcli_core::paths::config_dir()?;
    let cell = session::saved_cell(&config);
    let (conn, events) = session::connect(&Endpoint::from_env(cell)).await?;
    let session = Session::logon(conn, events, &creds).await?;
    if session.cell_id != 0 && cell != Some(session.cell_id) {
        // Only a hint for next time: a failure costs nothing but distance.
        if let Err(e) = session::save_cell(&config, session.cell_id) {
            tracing::debug!("not keeping Steam's cell: {e}");
        }
    }
    Ok(session)
}
