//! Download progress on stderr: a status line redrawn in place on a
//! terminal, a line every few seconds otherwise. Ctrl-C stops downloads
//! (they resume next time); a second Ctrl-C quits at once.

use crate::format;
use depot::{Phase, Progress};
use std::io::{IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

const TERMINAL_TICK: Duration = Duration::from_millis(250);
const LOG_TICK: Duration = Duration::from_secs(5);
/// Speed is averaged over this window.
const SPEED_WINDOW: Duration = Duration::from_secs(3);

/// Ctrl-C for a whole command (several downloads for `update --all`):
/// the first stops them, a second quits.
pub struct Interrupt {
    stop: Arc<AtomicBool>,
    task: JoinHandle<()>,
}

impl Interrupt {
    pub fn listen() -> Interrupt {
        let stop = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn(stop_on_ctrl_c(stop.clone()));
        Interrupt { stop, task }
    }

    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Shows one download's progress, and passes Ctrl-C on to it, until
/// dropped.
pub struct Display {
    ticker: JoinHandle<()>,
    terminal: bool,
}

impl Display {
    pub fn start(name: &str, progress: Arc<Progress>, interrupt: &Interrupt) -> Display {
        let terminal = std::io::stderr().is_terminal();
        let ticker = tokio::spawn(tick(
            name.to_string(),
            progress,
            interrupt.stop.clone(),
            terminal,
        ));
        Display { ticker, terminal }
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        self.ticker.abort();
        if self.terminal {
            // Clear the status line.
            eprint!("\r\x1b[2K");
            let _ = std::io::stderr().flush();
        }
    }
}

async fn stop_on_ctrl_c(stop: Arc<AtomicBool>) {
    if tokio::signal::ctrl_c().await.is_err() {
        return;
    }
    stop.store(true, Ordering::Relaxed);
    eprintln!("\nStopping after the chunks in flight… (Ctrl-C again to quit now)");
    if tokio::signal::ctrl_c().await.is_ok() {
        std::process::exit(130);
    }
}

async fn tick(name: String, progress: Arc<Progress>, stop: Arc<AtomicBool>, terminal: bool) {
    let mut samples: Vec<(Instant, u64)> = Vec::new();
    let mut last_log = Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            progress.stop.store(true, Ordering::Relaxed);
        }
        tokio::time::sleep(TERMINAL_TICK).await;
        let now = Instant::now();
        let downloaded = progress.downloaded.load(Ordering::Relaxed);
        samples.push((now, downloaded));
        samples.retain(|(t, _)| now.duration_since(*t) <= SPEED_WINDOW);
        let line = status_line(&name, &progress, speed(&samples));
        if terminal {
            eprint!("\r\x1b[2K{line}");
            let _ = std::io::stderr().flush();
        } else if now.duration_since(last_log) >= LOG_TICK {
            eprintln!("{line}");
            last_log = now;
        }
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
    let load = |a: &std::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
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
