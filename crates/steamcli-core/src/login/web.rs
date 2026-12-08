//! The local login page: `http://127.0.0.1:<random port>/<random token>/`.
//!
//! Shows the QR code and a password form, and walks through Steam Guard.
//! Only reachable from this machine. The secret path keeps other local users'
//! browsers and other websites out; the `Host` check stops DNS-rebinding
//! pages; JSON-only POSTs can't be sent by cross-site forms; and a strict
//! CSP plus `no-referrer` keeps the token from leaking.

use super::{Input, Status, qr};
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

const INDEX_HTML: &str = include_str!("assets/index.html");
const APP_JS: &str = include_str!("assets/app.js");
const APP_CSS: &str = include_str!("assets/app.css");
const MAX_BODY: usize = 4 * 1024;
const MAX_ACCOUNT: usize = 64;
const MAX_PASSWORD: usize = 256;
const MAX_CODE: usize = 16;
const STOP_GRACE: Duration = Duration::from_secs(2);
const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                   connect-src 'self'; form-action 'none'; frame-ancestors 'none'; base-uri 'none'";

#[derive(Clone)]
struct AppState {
    status: watch::Receiver<Status>,
    inputs: mpsc::Sender<Input>,
    host: String,
}

/// A running login page.
pub struct WebLogin {
    url: String,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl WebLogin {
    /// Serve the page on 127.0.0.1 (random port) until [`stop`](Self::stop).
    pub async fn start(
        status: watch::Receiver<Status>,
        inputs: mpsc::Sender<Input>,
    ) -> std::io::Result<WebLogin> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let host = listener.local_addr()?.to_string();
        let token = auth::random_hex(16);
        let url = format!("http://{host}/{token}/");
        let app = router(
            &token,
            AppState {
                status,
                inputs,
                host,
            },
        );
        let (shutdown, stopped) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let serve = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = stopped.await;
            });
            if let Err(e) = serve.await {
                tracing::warn!("login page server: {e}");
            }
        });
        Ok(WebLogin {
            url,
            shutdown,
            task,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Stop serving, giving open requests a moment to finish.
    pub async fn stop(self) {
        let _ = self.shutdown.send(());
        let abort = self.task.abort_handle();
        if tokio::time::timeout(STOP_GRACE, self.task).await.is_err() {
            abort.abort();
        }
    }
}

fn router(token: &str, state: AppState) -> Router {
    let at = |path: &str| format!("/{token}/{path}");
    Router::new()
        .route(&at(""), get(index))
        .route(&at("app.js"), get(app_js))
        .route(&at("app.css"), get(app_css))
        .route(&at("status"), get(status))
        .route(&at("qr.svg"), get(qr_svg))
        .route(&at("password"), post(password))
        .route(&at("code"), post(code))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(middleware::from_fn_with_state(state.clone(), guard))
        .with_state(state)
}

/// Reject other `Host`s (DNS rebinding) and add security headers.
async fn guard(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let host_ok = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .is_some_and(|h| h == state.host);
    let mut resp = if host_ok {
        next.run(req).await
    } else {
        (StatusCode::MISDIRECTED_REQUEST, "wrong host").into_response()
    };
    let headers = resp.headers_mut();
    for (name, value) in [
        (header::CONTENT_SECURITY_POLICY, CSP),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::CACHE_CONTROL, "no-store"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    resp
}

fn with_type(content_type: &'static str, body: impl IntoResponse) -> Response {
    ([(header::CONTENT_TYPE, content_type)], body).into_response()
}

async fn index() -> Response {
    with_type("text/html; charset=utf-8", INDEX_HTML)
}

async fn app_js() -> Response {
    with_type("text/javascript; charset=utf-8", APP_JS)
}

async fn app_css() -> Response {
    with_type("text/css; charset=utf-8", APP_CSS)
}

async fn status(State(state): State<AppState>) -> Json<Status> {
    Json(state.status.borrow().clone())
}

async fn qr_svg(State(state): State<AppState>) -> Response {
    let url = match &*state.status.borrow() {
        Status::Waiting { qr_url, .. } => qr_url.clone(),
        _ => None,
    };
    match url.as_deref().and_then(qr::svg) {
        Some(svg) => with_type("image/svg+xml", svg),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

#[derive(Deserialize)]
struct PasswordForm {
    account: String,
    password: String,
}

#[derive(Deserialize)]
struct CodeForm {
    code: String,
}

async fn password(State(state): State<AppState>, Json(form): Json<PasswordForm>) -> Response {
    let account = form.account.trim().to_string();
    let valid = (1..=MAX_ACCOUNT).contains(&account.chars().count())
        && !account.chars().any(char::is_control)
        && (1..=MAX_PASSWORD).contains(&form.password.chars().count());
    if !valid {
        return bad_request("Enter an account name and password");
    }
    submit(
        &state,
        Input::Password {
            account,
            password: form.password,
        },
    )
    .await
}

async fn code(State(state): State<AppState>, Json(form): Json<CodeForm>) -> Response {
    let code = form.code.trim().to_string();
    let valid =
        (1..=MAX_CODE).contains(&code.len()) && code.chars().all(|c| c.is_ascii_alphanumeric());
    if !valid {
        return bad_request("Enter the Steam Guard code (letters and digits)");
    }
    submit(&state, Input::Code(code)).await
}

fn bad_request(msg: &'static str) -> Response {
    (StatusCode::BAD_REQUEST, msg).into_response()
}

async fn submit(state: &AppState, input: Input) -> Response {
    match state.inputs.send(input).await {
        Ok(()) => StatusCode::ACCEPTED.into_response(),
        Err(_) => (StatusCode::GONE, "This login has ended").into_response(),
    }
}
