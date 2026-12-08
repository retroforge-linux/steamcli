//! `login`: the local web page plus a terminal QR code, or `--terminal`
//! prompts. Saves the refresh token when Steam approves.

use super::{Output, blocking, token_store};
use crate::cli::LoginArgs;
use crate::events::{self, Event};
use serde::Serialize;
use std::io::{BufRead, IsTerminal, Write};
use std::sync::Arc;
use std::time::Duration;
use steamcli_core::login::{self, Input, Options, Status, qr, web::WebLogin};
use steamcli_core::session::{self, Endpoint};
use steamcli_core::{Credentials, TokenStore};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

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
    let cell = steamcli_core::paths::config_dir()
        .ok()
        .and_then(|dir| session::saved_cell(&dir));
    let (conn, _events) = session::connect(&Endpoint::from_env(cell)).await?;

    let (in_tx, in_rx) = mpsc::channel(8);
    let (st_tx, st_rx) = watch::channel(Status::Working);
    let front = start_front_end(args.terminal, out.json, st_rx, in_tx).await?;
    let opts = Options {
        qr: !args.terminal,
        guard_data,
        ..Options::default()
    };
    let login = login::run(&conn, opts, in_rx, st_tx);
    // Without --json, --terminal keeps the default Ctrl-C: it ends the
    // process even while the password prompt is reading. Otherwise (and
    // for programs) it cancels, reported like any failure.
    let result = if args.terminal && !out.json {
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
    front.finish(saved.is_ok()).await;
    let done = saved?;
    out.result(
        &done,
        &format!(
            "Logged in as {} (SteamID {}). Login saved in {}.",
            done.account_name, done.steam_id, done.saved_to
        ),
    )
}

/// What shows the login: the web page and, with `--json`, the task that
/// turns status changes into events.
struct FrontEnd {
    web: Option<WebLogin>,
    events: Option<JoinHandle<()>>,
}

impl FrontEnd {
    /// Once the login has ended: the last status event goes out (before
    /// the result), and the page shows "signed in" briefly, then stops.
    async fn finish(self, signed_in: bool) {
        if let Some(events) = self.events {
            // Ends after the final status: the login dropped its sender.
            let _ = events.await;
        }
        if let Some(web) = self.web {
            if signed_in {
                tokio::time::sleep(DONE_GRACE).await;
            }
            web.stop().await;
        }
    }
}

/// Steam Guard data from an earlier login, so email codes aren't asked again.
async fn saved_guard_data(store: &Arc<dyn TokenStore>) -> Option<String> {
    let store = store.clone();
    match blocking(move || Ok(store.load()?)).await {
        Ok(previous) => previous.and_then(|c| c.guard_data),
        Err(e) => {
            tracing::warn!(
                code = "saved_login_ignored",
                "ignoring the saved login: {e:#}"
            );
            None
        }
    }
}

/// The web page (plus terminal QR code), or the terminal prompts. With
/// `--json`, `login` events instead of messages and the terminal QR code.
async fn start_front_end(
    terminal: bool,
    json: bool,
    status: watch::Receiver<Status>,
    inputs: mpsc::Sender<Input>,
) -> anyhow::Result<FrontEnd> {
    if terminal {
        let events = json.then(|| tokio::spawn(emit_status(None, status.clone())));
        tokio::task::spawn_blocking(move || prompt_in_terminal(status, inputs, json));
        return Ok(FrontEnd { web: None, events });
    }
    let web = WebLogin::start(status.clone(), inputs).await?;
    let events = if json {
        Some(tokio::spawn(emit_status(
            Some(web.url().to_string()),
            status,
        )))
    } else {
        eprintln!(
            "To sign in, open {}\nor scan the QR code below with the Steam app.",
            web.url()
        );
        tokio::spawn(show_progress(status));
        None
    };
    Ok(FrontEnd {
        web: Some(web),
        events,
    })
}

/// `--json`: a `login` event for the status, and again whenever it changes;
/// with the QR code as a PNG while one is offered.
async fn emit_status(url: Option<String>, mut status: watch::Receiver<Status>) {
    let mut qr = QrImage::default();
    loop {
        let current = status.borrow_and_update().clone();
        let qr_url = match &current {
            Status::Waiting {
                qr_url: Some(u), ..
            } => Some(u.as_str()),
            _ => None,
        };
        events::emit(&Event::Login {
            url: url.as_deref(),
            qr_url,
            qr_png: qr_url.and_then(|u| qr.png(u)),
            status: &current,
        });
        if status.changed().await.is_err() {
            return;
        }
    }
}

/// The PNG of the current QR code, base64; made again only when the code
/// changes.
#[derive(Default)]
struct QrImage {
    url: String,
    png: Option<String>,
}

impl QrImage {
    fn png(&mut self, url: &str) -> Option<&str> {
        if self.url != url {
            use base64::Engine;
            self.url = url.to_string();
            self.png = qr::png(url).map(|p| base64::engine::general_purpose::STANDARD.encode(p));
        }
        self.png.as_deref()
    }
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
fn prompt_in_terminal(
    mut status: watch::Receiver<Status>,
    inputs: mpsc::Sender<Input>,
    json: bool,
) {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    // With --json the program writing stdin knows what comes next (from
    // the `login` events): no prompts.
    let mut read_line = |prompt: &str| -> Option<String> {
        if !json {
            eprint!("{prompt}");
            let _ = std::io::stderr().flush();
        }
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
        if let Some(msg) = progress_message(&current).filter(|_| !json) {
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
    fn qr_png_made_once_per_code() {
        use base64::Engine;
        let mut qr = QrImage::default();
        let first = qr.png("https://s.team/q/1/1").unwrap().to_string();
        let png = base64::engine::general_purpose::STANDARD
            .decode(&first)
            .unwrap();
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(qr.png("https://s.team/q/1/1").unwrap(), first);
        assert_ne!(qr.png("https://s.team/q/1/2").unwrap(), first);
    }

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
