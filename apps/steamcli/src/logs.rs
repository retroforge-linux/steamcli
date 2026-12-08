//! Logs on stderr, sharing the terminal with the progress line: a log
//! line clears the progress line, is printed, and the progress line comes
//! back below it. By default logs read `warning: …`, like errors; with
//! `-v` they carry times and fields, for debugging.

use crate::{events, format};
use std::io::{self, Write};
use std::sync::Mutex;
use tracing::field::{Field, Visit};
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter};
use tracing_subscriber::registry::LookupSpan;

/// Clears the terminal line (`\r`, then erase the line).
const CLEAR_LINE: &str = "\r\x1b[2K";

/// The progress line on screen, if any; its lock also keeps writes to
/// stderr whole.
static STATUS: Mutex<String> = Mutex::new(String::new());

/// Draw the progress line (replacing the last one).
pub fn show_status(line: &str) {
    let mut status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    line.clone_into(&mut status);
    let mut err = io::stderr().lock();
    let _ = write!(err, "{CLEAR_LINE}{line}");
    let _ = err.flush();
}

/// Take the progress line away.
pub fn clear_status() {
    let mut status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    if !status.is_empty() {
        status.clear();
        let mut err = io::stderr().lock();
        let _ = write!(err, "{CLEAR_LINE}");
        let _ = err.flush();
    }
}

/// A line of text on stderr, above the progress line if one is shown.
pub fn print_line(text: &str) {
    let status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
    let _ = above_status(
        &mut io::stderr().lock(),
        &status,
        format!("{text}\n").as_bytes(),
    );
}

/// Logs on stderr. With `--json`, warnings also become `warning` events on
/// stdout, and stderr stays quiet unless `-v` or RUST_LOG asks for logs.
pub fn init(verbose: u8, json: bool) {
    use tracing_subscriber::Layer;
    use tracing_subscriber::filter::LevelFilter;
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;
    let default = match (verbose, json) {
        (0, true) => "off",
        (0, false) => "warn",
        (1, _) => "info",
        _ => "debug",
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default));
    let detailed = tracing_subscriber::fmt::layer()
        .with_writer(Stderr)
        .with_target(false);
    let logs = if verbose == 0 {
        detailed.event_format(Plain).with_filter(filter).boxed()
    } else {
        detailed.with_filter(filter).boxed()
    };
    let warnings = json.then(|| events::Warnings.with_filter(LevelFilter::WARN));
    tracing_subscriber::registry()
        .with(logs)
        .with(warnings)
        .init();
}

/// Writes a log line above the progress line.
struct Stderr;

impl<'a> MakeWriter<'a> for Stderr {
    type Writer = LogLine;

    fn make_writer(&'a self) -> LogLine {
        LogLine(Vec::new())
    }
}

/// One log line, written whole when dropped.
struct LogLine(Vec<u8>);

impl Write for LogLine {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for LogLine {
    fn drop(&mut self) {
        let status = STATUS.lock().unwrap_or_else(|e| e.into_inner());
        let _ = above_status(&mut io::stderr().lock(), &status, &self.0);
    }
}

/// `log` printed where the progress line `status` is, which comes back
/// below it.
fn above_status(out: &mut impl Write, status: &str, log: &[u8]) -> io::Result<()> {
    if status.is_empty() {
        return out.write_all(log);
    }
    write!(out, "{CLEAR_LINE}")?;
    out.write_all(log)?;
    write!(out, "{status}")?;
    out.flush()
}

/// `warning: message`: no time, no fields (codes are for `--json`).
struct Plain;

impl<S, N> FormatEvent<S, N> for Plain
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(
        &self,
        _ctx: &FmtContext<'_, S, N>,
        mut out: Writer<'_>,
        event: &Event<'_>,
    ) -> std::fmt::Result {
        let mut message = Message::default();
        event.record(&mut message);
        let level = match *event.metadata().level() {
            Level::ERROR => "error",
            Level::WARN => "warning",
            Level::INFO => "info",
            Level::DEBUG => "debug",
            Level::TRACE => "trace",
        };
        writeln!(out, "{level}: {}", format::clean(&message.text()))
    }
}

/// An event's message; its other fields only when it has none.
#[derive(Default)]
struct Message {
    message: Option<String>,
    fields: Vec<String>,
}

impl Message {
    fn text(&self) -> String {
        self.message
            .clone()
            .unwrap_or_else(|| self.fields.join(" "))
    }
}

impl Visit for Message {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == "message" {
            self.message = Some(value.to_string());
        } else {
            self.fields.push(format!("{}={value}", field.name()));
        }
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            self.message = Some(format!("{value:?}"));
        } else {
            self.fields.push(format!("{}={value:?}", field.name()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex as StdMutex};
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn logs_go_above_the_progress_line() {
        let mut out = Vec::new();
        above_status(&mut out, "Game: 50%", b"warning: slow\n").unwrap();
        assert_eq!(out, b"\r\x1b[2Kwarning: slow\nGame: 50%");
        let mut plain = Vec::new();
        above_status(&mut plain, "", b"warning: slow\n").unwrap();
        assert_eq!(plain, b"warning: slow\n");
    }

    #[derive(Clone, Default)]
    struct Captured(Arc<StdMutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn plain_logs_read_like_errors() {
        let captured = Captured::default();
        let sink = captured.clone();
        let layer = tracing_subscriber::fmt::layer()
            .event_format(Plain)
            .with_writer(move || sink.clone());
        let subscriber = tracing_subscriber::registry().with(layer);
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(code = "cm_url_override", "using \u{1b}[31m{}", "x");
            tracing::info!("hello");
            tracing::warn!(app = 7, reason = "busy");
        });
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert_eq!(
            text,
            "warning: using [31mx\ninfo: hello\nwarning: app=7 reason=busy\n"
        );
    }
}
