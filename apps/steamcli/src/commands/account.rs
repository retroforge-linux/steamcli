//! `whoami` and `logout`.

use super::{Output, blocking, token_store};
use serde::Serialize;
use steamcli_core::session::{self, Endpoint, Session};

#[derive(Serialize)]
struct Account {
    account_name: String,
    steam_id: u64,
}

/// Log on with the saved token: proves it still works.
pub async fn whoami(out: Output) -> anyhow::Result<()> {
    let store = token_store().await?;
    let creds = blocking(move || Ok(store.load()?))
        .await?
        .ok_or(steamcli_core::Error::NotLoggedIn)?;
    let (conn, events) = session::connect(&Endpoint::from_env()).await?;
    let session = Session::logon(conn, events, &creds).await?;
    let account = Account {
        account_name: session.account_name.clone(),
        steam_id: session.steam_id,
    };
    session.log_off().await;
    out.result(
        &account,
        &format!("{} (SteamID {})", account.account_name, account.steam_id),
    )
}

/// Remove the saved login. The token stays valid on Steam's side until it
/// expires or you deauthorize devices in Steam's settings.
pub async fn logout(out: Output) -> anyhow::Result<()> {
    let store = token_store().await?;
    let removed = blocking(move || Ok(store.remove()?)).await?;
    #[derive(Serialize)]
    struct LoggedOut {
        removed: bool,
    }
    let human = if removed {
        "Logged out: the saved login was removed from this computer."
    } else {
        "Not logged in."
    };
    out.result(&LoggedOut { removed }, human)
}
