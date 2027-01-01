//! `--json`: everything for a program (a frontend) on stdout, one JSON
//! object per line (JSON Lines), each with a `type`:
//!
//! - `result`: the command's outcome; `command`, `data`.
//! - `error`: why it failed; `code` (stable, see [`error_code`]),
//!   `message`, `exit` (the exit code), and for `no_space` the figures.
//! - `progress`: a download, about twice a second.
//! - `stopping`: SIGINT received; downloads finish the chunks in flight.
//! - `login`: the login page, the QR code (URL and PNG) and what Steam is
//!   waiting for.
//! - `warning`: something skipped or ignored; `code`, `message`.
//!
//! The last line is a `result` (exit 0) or an `error` (exit ≠ 0). `update`
//! with some failures prints its `result`, then an `error`.

use serde::Serialize;
use std::fmt;
use std::io::Write;
use std::sync::atomic::{AtomicU8, Ordering};
use steamcli_core::Error as Core;
use steamcli_core::install::Space;
use steamcli_core::login::Status;
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer};

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event<'a> {
    Result {
        command: &'a str,
        data: serde_json::Value,
    },
    Error {
        code: &'a str,
        message: String,
        exit: i32,
        #[serde(skip_serializing_if = "Option::is_none")]
        space: Option<&'a Space>,
    },
    Progress(Progress<'a>),
    Stopping,
    Login {
        /// The local login page (none with `--terminal`).
        #[serde(skip_serializing_if = "Option::is_none")]
        url: Option<&'a str>,
        /// While a QR code is offered: the challenge it encodes...
        #[serde(skip_serializing_if = "Option::is_none")]
        qr_url: Option<&'a str>,
        /// ...and the code as a PNG image, base64 (standard alphabet).
        #[serde(skip_serializing_if = "Option::is_none")]
        qr_png: Option<&'a str>,
        status: &'a Status,
    },
    Warning {
        code: &'a str,
        message: String,
    },
}

#[derive(Debug, Serialize)]
pub struct Progress<'a> {
    pub app_id: u32,
    pub name: &'a str,
    /// `preparing`, `checking`, `downloading`, `finishing` or `done`.
    pub phase: &'static str,
    /// 0 to 1: of what needs writing, how much is written.
    pub fraction: f64,
    pub downloaded: u64,
    pub download_total: u64,
    pub written: u64,
    pub write_total: u64,
    pub bytes_per_sec: u64,
}

/// How far the stream is: events still open, a `result` printed (only an
/// `error` may follow), or finished.
static STAGE: AtomicU8 = AtomicU8::new(OPEN);
const OPEN: u8 = 0;
const RESULT: u8 = 1;
const CLOSED: u8 = 2;

/// Print one event line on stdout, keeping the stream's promise: the last
/// line is the `result` or the one `error`. Events from other tasks that
/// come too late are dropped.
pub fn emit(event: &Event) {
    let line = match serde_json::to_string(event) {
        Ok(line) => line,
        Err(e) => {
            eprintln!("cannot write a JSON event: {e}");
            return;
        }
    };
    // Checked and moved on under the stdout lock: no other line can slip
    // in between.
    let mut out = std::io::stdout().lock();
    let Some(next) = next_stage(STAGE.load(Ordering::SeqCst), event) else {
        return;
    };
    STAGE.store(next, Ordering::SeqCst);
    // The reader may have gone away (a closed pipe): nothing to do then.
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

/// The stage after printing `event`; `None` if it may not be printed.
fn next_stage(stage: u8, event: &Event) -> Option<u8> {
    match (stage, event) {
        (OPEN, Event::Result { .. }) => Some(RESULT),
        (OPEN | RESULT, Event::Error { .. }) => Some(CLOSED),
        (OPEN, _) => Some(OPEN),
        _ => None,
    }
}

/// With `--json`, a panic on the main thread (the command itself) still
/// ends the stream with an `error` (code `internal`, exit 101).
pub fn report_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if std::thread::current().name() == Some("main") {
            emit(&Event::Error {
                code: "internal",
                message: format!("steamcli crashed: {info}"),
                exit: 101,
                space: None,
            });
        }
        default(info);
    }));
}

/// A failure the CLI itself decides, with its own code.
#[derive(Debug)]
pub struct Coded {
    pub code: &'static str,
    pub message: String,
}

impl fmt::Display for Coded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Coded {}

pub fn coded(code: &'static str, message: impl Into<String>) -> anyhow::Error {
    Coded {
        code,
        message: message.into(),
    }
    .into()
}

/// The stable code of an error, for programs to act on.
pub fn error_code(e: &anyhow::Error) -> &'static str {
    if let Some(c) = e.downcast_ref::<Coded>() {
        return c.code;
    }
    e.downcast_ref::<Core>().map_or("error", core_code)
}

fn core_code(e: &Core) -> &'static str {
    match e {
        Core::Net(_) => "network",
        Core::Auth(_) => "auth",
        Core::Io { .. } => "io",
        Core::Store(_) => "credential_store",
        Core::NotLoggedIn => "not_logged_in",
        Core::LoginRejected(_) => "login_rejected",
        Core::Cancelled => "cancelled",
        Core::NoHome => "no_home",
        Core::Config(_) => "invalid_argument",
        Core::AppInfoUnreadable(_) => "app_info_unreadable",
        Core::Depot(_) => "download",
        Core::UnknownApp(_) => "unknown_app",
        Core::NotInstalled(_) => "not_installed",
        Core::NoContent { .. } => "no_content",
        Core::OsChange { .. } => "os_change",
        Core::NoBranch(_) => "no_branch",
        Core::BranchPassword(_) => "branch_password",
        Core::NoContentServers => "no_content_servers",
        Core::Busy(_) => "busy",
        Core::NoSpace(_) => "no_space",
        Core::Stopped => "stopped",
        Core::NoCloud(_) => "no_cloud",
        Core::CloudConflict(_) => "cloud_conflict",
        Core::Cloud(_) => "cloud",
        Core::NoShaderAccess(_) => "no_shader_access",
    }
}

/// The figures of a download refused for too little disk space.
pub fn space(e: &anyhow::Error) -> Option<&Space> {
    match e.downcast_ref::<Core>() {
        Some(Core::NoSpace(space)) => Some(space),
        _ => None,
    }
}

/// Turns log warnings into `warning` events. A `code` field on the log
/// line becomes the event's code (`warning` without one).
pub struct Warnings;

impl<S: tracing::Subscriber> Layer<S> for Warnings {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        emit(&Event::Warning {
            code: fields.code.as_deref().unwrap_or("warning"),
            message: fields.message,
        });
    }
}

#[derive(Default)]
struct Fields {
    message: String,
    code: Option<String>,
}

impl Visit for Fields {
    fn record_str(&mut self, field: &Field, value: &str) {
        match field.name() {
            "code" => self.code = Some(value.to_string()),
            "message" => self.message = value.to_string(),
            _ => {}
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        match field.name() {
            "code" => self.code = Some(format!("{value:?}").trim_matches('"').to_string()),
            "message" => self.message = format!("{value:?}"),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tracing_subscriber::layer::SubscriberExt;

    fn line(e: &Event) -> String {
        serde_json::to_string(e).unwrap()
    }

    #[test]
    fn events_are_tagged_objects() {
        let result = Event::Result {
            command: "installed",
            data: serde_json::json!([]),
        };
        assert_eq!(
            line(&result),
            r#"{"type":"result","command":"installed","data":[]}"#
        );
        assert_eq!(line(&Event::Stopping), r#"{"type":"stopping"}"#);
        let error = Event::Error {
            code: "busy",
            message: "m".into(),
            exit: 1,
            space: None,
        };
        assert_eq!(
            line(&error),
            r#"{"type":"error","code":"busy","message":"m","exit":1}"#
        );
        let status = Status::Working;
        let login = Event::Login {
            url: None,
            qr_url: None,
            qr_png: None,
            status: &status,
        };
        assert_eq!(
            line(&login),
            r#"{"type":"login","status":{"state":"working"}}"#
        );
    }

    #[test]
    fn the_result_or_one_error_ends_the_stream() {
        let result = Event::Result {
            command: "x",
            data: serde_json::Value::Null,
        };
        let error = || Event::Error {
            code: "c",
            message: String::new(),
            exit: 1,
            space: None,
        };
        assert_eq!(next_stage(OPEN, &Event::Stopping), Some(OPEN));
        assert_eq!(next_stage(OPEN, &result), Some(RESULT));
        assert_eq!(next_stage(OPEN, &error()), Some(CLOSED));
        // update: its result, then an error for the failures.
        assert_eq!(next_stage(RESULT, &error()), Some(CLOSED));
        // Late progress or login events, a second result or error: dropped.
        assert_eq!(next_stage(RESULT, &Event::Stopping), None);
        assert_eq!(next_stage(RESULT, &result), None);
        assert_eq!(next_stage(CLOSED, &error()), None);
        assert_eq!(next_stage(CLOSED, &Event::Stopping), None);
    }

    #[test]
    fn progress_is_flat() {
        let p = Event::Progress(Progress {
            app_id: 1,
            name: "G",
            phase: "downloading",
            fraction: 0.5,
            downloaded: 2,
            download_total: 4,
            written: 3,
            write_total: 6,
            bytes_per_sec: 7,
        });
        let v: serde_json::Value = serde_json::from_str(&line(&p)).unwrap();
        assert_eq!(v["type"], "progress");
        assert_eq!(v["app_id"], 1);
        assert_eq!(v["bytes_per_sec"], 7);
    }

    #[test]
    fn errors_have_stable_codes() {
        let code = |e: Core| error_code(&e.into());
        assert_eq!(code(Core::NotInstalled(1)), "not_installed");
        assert_eq!(code(Core::Stopped), "stopped");
        assert_eq!(code(Core::Busy(1)), "busy");
        assert_eq!(code(Core::Config("x".into())), "invalid_argument");
        assert_eq!(error_code(&coded("declined", "no")), "declined");
        assert_eq!(error_code(&anyhow::anyhow!("other")), "error");
    }

    type Seen = Arc<Mutex<Vec<(Option<String>, String)>>>;

    struct Capture(Seen);

    impl<S: tracing::Subscriber> Layer<S> for Capture {
        fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
            let mut f = Fields::default();
            event.record(&mut f);
            self.0.lock().unwrap().push((f.code, f.message));
        }
    }

    #[test]
    fn warning_fields() {
        let seen = Seen::default();
        let subscriber = tracing_subscriber::registry().with(Capture(seen.clone()));
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(code = "busy_thing", "app {}: busy", 5);
            tracing::warn!("plain");
        });
        let seen = seen.lock().unwrap();
        assert_eq!(seen[0], (Some("busy_thing".into()), "app 5: busy".into()));
        assert_eq!(seen[1], (None, "plain".into()));
    }
}
