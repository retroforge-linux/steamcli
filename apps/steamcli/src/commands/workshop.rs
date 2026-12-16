//! `workshop sync`.

use super::{Output, logon};
use crate::cli::WorkshopCommand;
use anyhow::Context;
use serde::Serialize;
use std::fmt::Write as _;
use steamcli_core::install::Library;

#[derive(Debug, Serialize)]
struct Synced {
    app_id: u32,
    /// Items downloaded or updated.
    downloaded: Vec<Item>,
    failed: Vec<Failed>,
}

#[derive(Debug, Serialize)]
struct Item {
    id: u64,
    title: String,
}

#[derive(Debug, Serialize)]
struct Failed {
    id: u64,
    title: String,
    error: String,
}

pub async fn run(cmd: &WorkshopCommand, library: Library, out: Output) -> anyhow::Result<()> {
    let WorkshopCommand::Sync(args) = cmd;
    let app_id = args.app_id;
    library.app_state(app_id)?.with_context(|| {
        format!(
            "app {app_id} isn't installed in {}",
            library.root().display()
        )
    })?;
    let session = logon().await?;
    let report = gamehost::workshop::sync_with_progress(
        session.connection(),
        session.steam_id,
        app_id,
        library.root(),
        session.cell_id,
        Vec::new(),
        |done, total, title| tracing::info!("{title} ({} of {total})", done + 1),
    )
    .await;
    session.log_off().await;
    let report = report.map_err(|e| anyhow::anyhow!("Workshop items of app {app_id}: {e}"))?;
    let synced = Synced {
        app_id,
        downloaded: report
            .downloaded
            .into_iter()
            .map(|(id, title)| Item { id, title })
            .collect(),
        failed: report
            .failed
            .into_iter()
            .map(|(id, title, error)| Failed { id, title, error })
            .collect(),
    };
    out.result(&synced, &describe(&synced))
}

fn describe(s: &Synced) -> String {
    let mut text = if s.downloaded.is_empty() {
        format!("App {}: Workshop items up to date", s.app_id)
    } else {
        format!(
            "App {}: {} Workshop item(s) downloaded or updated",
            s.app_id,
            s.downloaded.len()
        )
    };
    for f in &s.failed {
        let _ = write!(text, "\n  {} ({}) failed: {}", f.id, f.title, f.error);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_failures() {
        let s = Synced {
            app_id: 7,
            downloaded: vec![Item {
                id: 1,
                title: "Map".into(),
            }],
            failed: vec![Failed {
                id: 2,
                title: "Mod".into(),
                error: "not available".into(),
            }],
        };
        assert_eq!(
            describe(&s),
            "App 7: 1 Workshop item(s) downloaded or updated\n  2 (Mod) failed: not available"
        );
    }
}
