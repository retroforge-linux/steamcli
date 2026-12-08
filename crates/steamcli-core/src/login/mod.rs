//! Interactive login: a QR code and a password form, side by side.
//!
//! [`run`] drives Steam's `Authentication` service. Front ends (the local web
//! page in [`web`], the terminal prompts in the CLI) send it [`Input`]s and
//! watch its [`Status`]. Whichever finishes first, scanning the QR code with
//! the Steam app or the password (plus Steam Guard), wins.

pub mod qr;
pub mod web;

use crate::{Error, Result};
use auth::{Device, Guard, PendingAuth, Tokens};
use net::Connection;
use serde::Serialize;
use std::time::Duration;
use tokio::sync::{mpsc, watch};

/// How often to ask Steam whether a login was approved (Steam's clients
/// use 5 s too).
const DEFAULT_POLL: Duration = Duration::from_secs(5);
/// QR challenges expire after a few minutes; renew this many times before
/// giving up on the QR code (the password form keeps working).
const MAX_QR_RENEWALS: u32 = 20;

/// What a front end sends.
#[derive(Clone, PartialEq, Eq)]
pub enum Input {
    /// Start a password login.
    Password { account: String, password: String },
    /// A Steam Guard code for the password login.
    Code(String),
}

/// Never prints the password or the code.
impl std::fmt::Debug for Input {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Input::Password { account, .. } => f
                .debug_struct("Password")
                .field("account", account)
                .field("password", &"[REDACTED]")
                .finish(),
            Input::Code(_) => f.write_str("Code([REDACTED])"),
        }
    }
}

/// What the login is waiting for. Serialized for the web page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Status {
    /// Waiting for a QR scan or the password. `error` explains the last failure.
    Waiting {
        qr_url: Option<String>,
        error: Option<String>,
    },
    /// Talking to Steam.
    Working,
    /// Steam Guard wants a code: from the mobile app (`email` false) or from
    /// an email sent to `hint`. `can_approve`: tapping approve in the app works too.
    NeedCode {
        email: bool,
        hint: Option<String>,
        can_approve: bool,
        error: Option<String>,
    },
    /// Approve in the Steam app (`email` false) or click the emailed link.
    Approve {
        email: bool,
    },
    Done {
        account_name: String,
    },
    Failed {
        error: String,
    },
}

/// How [`run`] behaves.
pub struct Options {
    pub device: Device,
    /// Offer a QR code (off for terminal-only password logins).
    pub qr: bool,
    /// Saved Steam Guard data for this machine, to skip email codes.
    pub guard_data: Option<String>,
    /// Poll at least this often (tests use a few milliseconds).
    pub poll: Duration,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            device: Device::default(),
            qr: true,
            guard_data: None,
            poll: DEFAULT_POLL,
        }
    }
}

/// Run the login until it succeeds, fails for good, or every front end is
/// gone ([`Error::Cancelled`]). The last status is `Done` or `Failed`.
pub async fn run(
    conn: &Connection,
    opts: Options,
    mut inputs: mpsc::Receiver<Input>,
    status: watch::Sender<Status>,
) -> Result<Tokens> {
    let mut login = Login {
        conn,
        opts,
        status,
        qr: None,
        qr_renewals: 0,
        password: None,
    };
    let result = login.drive(&mut inputs).await;
    let last = match &result {
        Ok(t) => Status::Done {
            account_name: t.account_name.clone(),
        },
        Err(e) => Status::Failed {
            error: e.to_string(),
        },
    };
    login.status.send_replace(last);
    result
}

struct Login<'a> {
    conn: &'a Connection,
    opts: Options,
    status: watch::Sender<Status>,
    qr: Option<PendingAuth>,
    qr_renewals: u32,
    password: Option<PendingAuth>,
}

impl Login<'_> {
    async fn drive(&mut self, inputs: &mut mpsc::Receiver<Input>) -> Result<Tokens> {
        if self.opts.qr {
            self.qr = Some(auth::begin_qr(self.conn, &self.opts.device).await?);
        }
        self.waiting(None);
        let mut tick = tokio::time::interval(self.opts.poll);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                input = inputs.recv() => match input {
                    Some(input) => {
                        if self.handle(input).await? {
                            tick.reset_immediately();
                        }
                    }
                    None => return Err(Error::Cancelled),
                },
                _ = tick.tick() => {
                    if let Some(tokens) = self.poll().await? {
                        return Ok(tokens);
                    }
                }
            }
        }
    }

    fn qr_url(&self) -> Option<String> {
        self.qr.as_ref().and_then(|q| q.challenge_url.clone())
    }

    fn waiting(&self, error: Option<String>) {
        self.status.send_replace(Status::Waiting {
            qr_url: self.qr_url(),
            error,
        });
    }

    /// Act on a front end's input. `Ok(true)`: poll Steam right away.
    async fn handle(&mut self, input: Input) -> Result<bool> {
        match input {
            Input::Password { account, password } => {
                self.status.send_replace(Status::Working);
                let begun = auth::begin(
                    self.conn,
                    &account,
                    &password,
                    self.opts.guard_data.clone(),
                    &self.opts.device,
                )
                .await;
                match begun {
                    Ok(pending) => {
                        self.status.send_replace(guard_status(&pending, None));
                        self.password = Some(pending);
                    }
                    Err(e) => {
                        fatal(&e)?;
                        self.password = None;
                        self.waiting(Some(e.to_string()));
                    }
                }
                Ok(false)
            }
            Input::Code(code) => {
                let Some(pending) = &self.password else {
                    self.waiting(Some("Enter your account name and password first".into()));
                    return Ok(false);
                };
                match pending.submit_code(self.conn, &code).await {
                    Ok(()) => {
                        self.status.send_replace(Status::Working);
                        Ok(true)
                    }
                    Err(e) => {
                        fatal(&e)?;
                        self.status
                            .send_replace(guard_status(pending, Some(e.to_string())));
                        Ok(false)
                    }
                }
            }
        }
    }

    /// Ask Steam about both pending logins.
    async fn poll(&mut self) -> Result<Option<Tokens>> {
        if let Some(pending) = &mut self.password {
            match pending.poll(self.conn).await {
                Ok(Some(tokens)) => return Ok(Some(tokens)),
                Ok(None) => {}
                Err(e) => {
                    fatal(&e)?;
                    self.password = None;
                    self.waiting(Some(e.to_string()));
                }
            }
        }
        let Some(qr) = &mut self.qr else {
            return Ok(None);
        };
        let before = qr.challenge_url.clone();
        match qr.poll(self.conn).await {
            Ok(Some(tokens)) => Ok(Some(tokens)),
            Ok(None) => {
                if qr.challenge_url != before {
                    self.refresh_qr_status();
                }
                Ok(None)
            }
            Err(e) => {
                fatal(&e)?;
                tracing::debug!("QR login ended ({e}), starting a new one");
                self.renew_qr().await;
                Ok(None)
            }
        }
    }

    async fn renew_qr(&mut self) {
        self.qr_renewals += 1;
        self.qr = if self.qr_renewals > MAX_QR_RENEWALS {
            None
        } else {
            auth::begin_qr(self.conn, &self.opts.device)
                .await
                .inspect_err(|e| tracing::warn!("cannot renew the QR code: {e}"))
                .ok()
        };
        self.refresh_qr_status();
    }

    /// Show the new QR code, unless the user is busy with the password.
    fn refresh_qr_status(&self) {
        let error = match &*self.status.borrow() {
            Status::Waiting { error, .. } => error.clone(),
            _ => return,
        };
        self.waiting(error);
    }
}

/// Most failures can be retried (wrong password, expired QR code), but not
/// a lost connection to Steam: end the login with it.
fn fatal(e: &auth::Error) -> Result<()> {
    match e {
        auth::Error::Net(net::Error::Disconnected) => Err(Error::Net(net::Error::Disconnected)),
        _ => Ok(()),
    }
}

/// The status for a password login that Steam has accepted.
fn guard_status(pending: &PendingAuth, error: Option<String>) -> Status {
    let can_approve = pending.guards.contains(&Guard::DeviceConfirmation);
    if let Some(code) = pending.code_guard() {
        let hint = match code {
            Guard::EmailCode { hint } => Some(hint.clone()).filter(|h| !h.is_empty()),
            _ => None,
        };
        return Status::NeedCode {
            email: matches!(code, Guard::EmailCode { .. }),
            hint,
            can_approve,
            error,
        };
    }
    match pending.preferred() {
        Guard::DeviceConfirmation => Status::Approve { email: false },
        Guard::EmailConfirmation => Status::Approve { email: true },
        _ => Status::Working,
    }
}
