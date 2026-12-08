//! Download progress: on stderr, a status line redrawn in place on a
//! terminal or a line every few seconds otherwise; with `--json`,
//! `progress` events on stdout. Ctrl-C stops downloads (they resume next
//! time); a second Ctrl-C quits at once.

use crate::events::{self, Event};
use crate::format;
use depot::{Phase, Progress};
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::task::JoinHandle;

const TERMINAL_TICK: Duration = Duration::from_millis(250);
const JSON_TICK: Duration = Duration::from_millis(500);
const LOG_TICK: Duration = Duration::from_secs(5);
/// Speed is averaged over this window.
const SPEED_WINDOW: Duration = Duration::from_secs(3);

/// Where progress goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Terminal,
    Log,
    Json,
}

impl Mode {
    fn pick(json: bool) -> Mode {
        if json {
            Mode::Json
        } else if std::io::stderr().is_terminal() {
            Mode::Terminal
        } else {
            Mode::Log
        }
    }

    fn tick(self) -> Duration {
        match self {
            Mode::Json => JSON_TICK,
            Mode::Terminal | Mode::Log => TERMINAL_TICK,
        }
    }
}

/// Ctrl-C for a whole command (several downloads for `update --all`):
/// the first stops them, a second quits.
pub struct Interrupt {
    stop: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
    json: bool,
}

impl Interrupt {
    pub fn listen(json: bool) -> Interrupt {
        let stop = Arc::new(AtomicBool::new(false));
        // Registered now, not when the task first runs: no early Ctrl-C
        // falls through to the default (which ends the process silently).
        let task = match signal(SignalKind::interrupt()) {
            Ok(sigint) => Some(tokio::spawn(stop_on_ctrl_c(sigint, stop.clone(), json))),
            Err(e) => {
                tracing::warn!("cannot watch for Ctrl-C: {e}");
                None
            }
        };
        Interrupt { stop, task, json }
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// Shows one download's progress, and passes Ctrl-C on to it, until
/// dropped.
pub struct Display {
    ticker: JoinHandle<()>,
    mode: Mode,
}

/// What a download is, for the progress line or event.
pub struct Subject {
    pub app_id: u32,
    pub name: String,
}

impl Display {
    pub fn start(subject: Subject, progress: Arc<Progress>, interrupt: &Interrupt) -> Display {
        let mode = Mode::pick(interrupt.json);
        let ticker = tokio::spawn(tick(subject, progress, interrupt.stop.clone(), mode));
        Display { ticker, mode }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.ticker.abort();
        if self.mode == Mode::Terminal {
            // Clear the status line.
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
        }
    }
}

async fn stop_on_ctrl_c(mut sigint: Signal, stop: Arc<AtomicBool>, json: bool) {
    if sigint.recv().await.is_none() {
        return;
    }
    stop.store(true, Ordering::Relaxed);
    if json {
        events::emit(&Event::Stopping);
    } else {
        eprintln!("\nStopping after the chunks in flight… (Ctrl-C again to quit now)");
    }
    if sigint.recv().await.is_some() {
        if json {
            events::emit(&Event::Error {
                code: "cancelled",
                message: "quit before the chunks in flight were done".into(),
                exit: 130,
            });
        }
        std::process::exit(130);
    }
}

async fn tick(subject: Subject, progress: Arc<Progress>, stop: Arc<AtomicBool>, mode: Mode) {
    let mut samples: Vec<(Instant, u64)> = Vec::new();
    let mut last_log = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            progress.stop.store(true, Ordering::Relaxed);
        }
        tokio::time::sleep(mode.tick()).await;
        let now = Instant::now();
        samples.push((now, progress.downloaded.load(Ordering::Relaxed)));
        samples.retain(|(t, _)| now.duration_since(*t) <= SPEED_WINDOW);
        let speed = speed(&samples);
        match mode {
            Mode::Json => events::emit(&Event::Progress(event(&subject, &progress, speed))),
            Mode::Terminal => {
                eprint!("\r\x1b[2K{}", status_line(&subject.name, &progress, speed));
                let _ = std::io::stderr().flush();
            }
            Mode::Log if now.duration_since(last_log) >= LOG_TICK => {
                eprintln!("{}", status_line(&subject.name, &progress, speed));
                last_log = now;
            }
            Mode::Log => {}
        }
    }
}

fn event<'a>(subject: &'a Subject, p: &Progress, speed: u64) -> events::Progress<'a> {
    let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
    events::Progress {
        app_id: subject.app_id,
        name: &subject.name,
        phase: phase_name(p.phase()),
        fraction: f64::from(p.fraction()),
        downloaded: load(&p.downloaded),
        download_total: load(&p.download_total),
        written: load(&p.disk_done),
        write_total: load(&p.disk_total),
        bytes_per_sec: speed,
    }
}

fn phase_name(phase: Phase) -> &'static str {
    match phase {
        Phase::Preparing => "preparing",
        Phase::Checking => "checking",
        Phase::Downloading => "downloading",
        Phase::Finishing => "finishing",
        Phase::Done => "done",
    }
}

/// Bytes per second over the samples.
fn speed(samples: &[(Instant, u64)]) -> u64 {
    match (samples.first(), samples.last()) {
        (Some((t0, b0)), Some((t1, b1))) if t1 > t0 => {
            (b1.saturating_sub(*b0) as f64 / t1.duration_since(*t0).as_secs_f64()) as u64
        }
        _ => 0,
    }
}

fn status_line(name: &str, p: &Progress, speed: u64) -> String {
    let load = |a: &AtomicU64| a.load(Ordering::Relaxed);
    match p.phase() {
        Phase::Preparing => format!("{name}: preparing…"),
        Phase::Checking => format!("{name}: checking files…"),
        Phase::Finishing | Phase::Done => format!("{name}: finishing…"),
        Phase::Downloading => format!(
            "{name}: {:>3.0}%  {} / {} downloaded  {}/s",
            p.fraction() * 100.0,
            format::size(load(&p.downloaded)),
            format::size(load(&p.download_total)),
            format::size(speed)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speed_over_the_window() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_secs(2);
        assert_eq!(speed(&[(t0, 1000), (t1, 5000)]), 2000);
        assert_eq!(speed(&[(t0, 1000)]), 0);
        assert_eq!(speed(&[]), 0);
    }

    #[test]
    fn progress_events() {
        let p = Progress::default();
        p.set_phase(Phase::Downloading);
        p.downloaded.store(10, Ordering::Relaxed);
        p.download_total.store(20, Ordering::Relaxed);
        let subject = Subject {
            app_id: 7,
            name: "G".into(),
        };
        let e = event(&subject, &p, 5);
        assert_eq!((e.app_id, e.phase, e.downloaded), (7, "downloading", 10));
        assert_eq!((e.download_total, e.bytes_per_sec), (20, 5));
        assert_eq!(phase_name(Phase::Checking), "checking");
        assert_eq!(Mode::pick(true), Mode::Json);
        assert_eq!(Mode::Json.tick(), JSON_TICK);
    }

    #[test]
    fn status_lines_by_phase() {
        let p = Progress::default();
        assert_eq!(status_line("Game", &p, 0), "Game: preparing…");
        p.set_phase(Phase::Downloading);
        p.disk_total.store(200, Ordering::Relaxed);
        p.disk_done.store(100, Ordering::Relaxed);
        p.download_total.store(2048, Ordering::Relaxed);
        p.downloaded.store(1024, Ordering::Relaxed);
        assert_eq!(
            status_line("Game", &p, 512),
            "Game:  50%  1.0 KiB / 2.0 KiB downloaded  512 B/s"
        );
    }
}
