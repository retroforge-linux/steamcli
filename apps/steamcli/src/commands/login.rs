//! `login`: the local web page plus a terminal QR code, or `--terminal`
//! prompts. Saves the refresh token when Steam approves.

use super::{Output, blocking, token_store};
use crate::cli::LoginArgs;
use serde::Serialize;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Arc;
use std::time::Duration;
use steamcli_core::login::{self, Input, Options, Status, qr, web::WebLogin};
use steamcli_core::session::{self, Endpoint};
use steamcli_core::{Credentials, TokenStore};
use tokio::sync::{mpsc, watch};

/// Keep the page up briefly after success so it can show "signed in".
const DONE_GRACE: Duration = Duration::from_millis(1500);

#[derive(Serialize)]
struct LoggedIn {
    account_name: String,
    steam_id: u64,
    saved_to: String,
}

pub async fn run(args: &LoginArgs, out: Output) -> anyhow::Result<()> {
    let store = token_store().await?;
    let guard_data = saved_guard_data(&store).await;
    let (conn, _events) = session::connect(&Endpoint::from_env()).await?;

    let (in_tx, in_rx) = mpsc::channel(8);
    let (st_tx, st_rx) = watch::channel(Status::Working);
    let web = start_front_end(args.terminal, st_rx, in_tx).await?;
    let opts = Options {
        qr: !args.terminal,
        guard_data,
        ..Options::default()
    };
    let login = login::run(&conn, opts, in_rx, st_tx);
    let result = if args.terminal {
        // No Ctrl-C handler here: the default one ends the process even
        // while the password prompt is reading.
        login.await
    } else {
        tokio::select! {
            r = login => r,
            _ = tokio::signal::ctrl_c() => Err(steamcli_core::Error::Cancelled),
        }
    };

    // Save first: Steam has issued the token, and the page already says so.
    let saved = match result {
        Ok(tokens) => save(store, Credentials::from(tokens)).await,
        Err(e) => Err(e.into()),
    };
    if let Some(web) = web {
        if saved.is_ok() {
            tokio::time::sleep(DONE_GRACE).await;
        }
        web.stop().await;
    }
    let done = saved?;
    out.result(
        &done,
        &format!(
            "Logged in as {} (SteamID {}). Login saved in {}.",
            done.account_name, done.steam_id, done.saved_to
        ),
    )
}

/// Steam Guard data from an earlier login, so email codes aren't asked again.
async fn saved_guard_data(store: &Arc<dyn TokenStore>) -> Option<String> {
    let store = store.clone();
    match blocking(move || Ok(store.load()?)).await {
        Ok(previous) => previous.and_then(|c| c.guard_data),
        Err(e) => {
            tracing::warn!("ignoring the saved login: {e:#}");
            None
        }
    }
}

/// The web page (plus terminal QR code), or the terminal prompts.
async fn start_front_end(
    terminal: bool,
    status: watch::Receiver<Status>,
    inputs: mpsc::Sender<Input>,
) -> anyhow::Result<Option<WebLogin>> {
    if terminal {
        tokio::task::spawn_blocking(move || prompt_in_terminal(status, inputs));
        return Ok(None);
    }
    let web = WebLogin::start(status.clone(), inputs).await?;
    eprintln!(
        "To sign in, open {}\nor scan the QR code below with the Steam app.",
        web.url()
    );
    tokio::spawn(show_progress(status));
    Ok(Some(web))
}

async fn save(store: Arc<dyn TokenStore>, creds: Credentials) -> anyhow::Result<LoggedIn> {
    let (account_name, steam_id) = (creds.account_name.clone(), creds.steam_id);
    let saved_to = blocking(move || Ok(store.save(&creds)?)).await?;
    Ok(LoggedIn {
        account_name,
        steam_id,
        saved_to,
    })
}

/// Web mode: print the QR code (again when it changes) and what Steam waits for.
async fn show_progress(mut status: watch::Receiver<Status>) {
    let mut shown_qr = None;
    let mut last = None;
    loop {
        let current = status.borrow_and_update().clone();
        if let Status::Waiting {
            qr_url: Some(url), ..
        } = &current
            && shown_qr.as_ref() != Some(url)
        {
            if let Some(code) = qr::terminal(url) {
                eprintln!("{code}");
            }
            shown_qr = Some(url.clone());
        }
        if let Some(msg) = progress_message(&current)
            && last.as_ref() != Some(&msg)
        {
            eprintln!("{msg}");
            last = Some(msg);
        }
        if status.changed().await.is_err() {
            return;
        }
    }
}

/// A one-line description of `status` for the terminal, if worth printing.
fn progress_message(status: &Status) -> Option<String> {
    match status {
        Status::Waiting { error: Some(e), .. } => Some(format!("Login failed: {e}")),
        Status::Waiting { .. } | Status::Done { .. } | Status::Failed { .. } => None,
        Status::Working => Some("Talking to Steam…".into()),
        Status::NeedCode { email, error, .. } => Some(match error {
            Some(e) => format!("{e}. Enter the code again."),
            None if *email => "Steam Guard: enter the code from your email.".into(),
            None => "Steam Guard: enter the code from the Steam app.".into(),
        }),
        Status::Approve { email: false } => Some("Approve the login in the Steam app.".into()),
        Status::Approve { email: true } => Some("Click the link in the email from Steam.".into()),
    }
}

/// `--terminal`: ask for the account and password, then a code if needed.
/// Runs on a blocking thread; returns when the login ends or input runs out
/// (which cancels the login).
fn prompt_in_terminal(mut status: watch::Receiver<Status>, inputs: mpsc::Sender<Input>) {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut read_line = |prompt: &str| -> Option<String> {
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        lines.next()?.ok()
    };
    let mut need_password = true;
    loop {
        if need_password {
            let Some(input) = ask_credentials(&mut read_line) else {
                return;
            };
            if inputs.blocking_send(input).is_err() {
                return;
            }
            need_password = false;
        }
        let Some(current) = next_status(&mut status) else {
            return;
        };
        if let Some(msg) = progress_message(&current) {
            eprintln!("{msg}");
        }
        match current {
            Status::NeedCode { .. } => {
                let Some(code) = read_line("Code: ") else {
                    return;
                };
                if inputs
                    .blocking_send(Input::Code(code.trim().to_string()))
                    .is_err()
                {
                    return;
                }
            }
            Status::Waiting { error: Some(_), .. } => need_password = true,
            Status::Done { .. } | Status::Failed { .. } => return,
            _ => {}
        }
    }
}

fn ask_credentials(read_line: &mut impl FnMut(&str) -> Option<String>) -> Option<Input> {
    let account = read_line("Steam account name: ")?;
    let password = read_password(read_line)?;
    Some(Input::Password {
        account: account.trim().to_string(),
        password,
    })
}

/// Hidden input on a terminal; a plain line when stdin is piped (scripts, tests).
fn read_password(read_line: &mut impl FnMut(&str) -> Option<String>) -> Option<String> {
    if std::io::stdin().is_terminal() {
        rpassword::prompt_password("Password: ").ok()
    } else {
        read_line("Password: ")
    }
}

/// Wait for the next status change, from a blocking thread.
fn next_status(status: &mut watch::Receiver<Status>) -> Option<Status> {
    let handle = tokio::runtime::Handle::try_current().ok()?;
    handle.block_on(status.changed()).ok()?;
    Some(status.borrow_and_update().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_messages() {
        let waiting = |error: Option<&str>| Status::Waiting {
            qr_url: None,
            error: error.map(Into::into),
        };
        assert_eq!(progress_message(&waiting(None)), None);
        assert_eq!(
            progress_message(&waiting(Some("bad password"))).unwrap(),
            "Login failed: bad password"
        );
        let code = |email, error: Option<&str>| Status::NeedCode {
            email,
            hint: None,
            can_approve: false,
            error: error.map(Into::into),
        };
        assert!(
            progress_message(&code(true, None))
                .unwrap()
                .contains("email")
        );
        assert!(
            progress_message(&code(false, None))
                .unwrap()
                .contains("Steam app")
        );
        assert!(
            progress_message(&code(false, Some("wrong")))
                .unwrap()
                .starts_with("wrong")
        );
        assert!(
            progress_message(&Status::Approve { email: false })
                .unwrap()
                .contains("Approve")
        );
        assert!(
            progress_message(&Status::Approve { email: true })
                .unwrap()
                .contains("link")
        );
        assert!(progress_message(&Status::Working).is_some());
        assert_eq!(
            progress_message(&Status::Done {
                account_name: "a".into()
            }),
            None
        );
    }
}
