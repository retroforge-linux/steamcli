//! `install`, `update`, `verify`, `uninstall` and `installed`.

use super::{Output, logon};
use crate::cli::{AppArg, InstallArgs, UninstallArgs, UpdateArgs};
use crate::{events, format, progress};
use serde::Serialize;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use steamcli_core::install::{self, AppState, Library, Options, Outcome};
use steamcli_core::{Session, library};

/// The library from `--library`, else steamcli's own.
pub fn open_library(path: Option<PathBuf>) -> anyhow::Result<Library> {
    let root = match path {
        Some(p) => p,
        None => Library::default_root()?,
    };
    Ok(Library::new(root))
}

/// Logged on, with what the account owns (for DLC).
struct Online {
    session: Session,
    owned: HashSet<u32>,
}

async fn online() -> anyhow::Result<Online> {
    let mut session = logon().await?;
    let licenses = library::licenses(&mut session).await?;
    let owned = library::owned_app_ids(&session, &licenses).await?;
    Ok(Online { session, owned })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verb {
    Install,
    Update,
    Verify,
}

async fn run_one(
    online: &Online,
    library: &Library,
    app_id: u32,
    opts: &Options,
    interrupt: &progress::Interrupt,
) -> steamcli_core::Result<Outcome> {
    let app = library::app_info(&online.session, app_id)
        .await?
        .ok_or(steamcli_core::Error::UnknownApp(app_id))?;
    let progress = Arc::new(depot::Progress::default());
    let subject = progress::Subject {
        app_id,
        name: app.name.clone(),
    };
    let _display = progress::Display::start(subject, progress.clone(), interrupt);
    install::install_app(
        &online.session,
        library,
        &app,
        &online.owned,
        opts,
        progress,
    )
    .await
}

pub async fn install(args: &InstallArgs, library: Library, out: Output) -> anyhow::Result<()> {
    let opts = Options {
        os: args.os.clone(),
        branch: args.branch.clone(),
        language: args.language.clone(),
        dlc: !args.no_dlc,
        verify: false,
    };
    // On a game already there, `install` changes its version: an update.
    let verb = match library.app_state(args.app_id)? {
        Some(_) => Verb::Update,
        None => Verb::Install,
    };
    let interrupt = progress::Interrupt::listen(out.json);
    let online = online().await?;
    let outcome = run_one(&online, &library, args.app_id, &opts, &interrupt).await;
    online.session.log_off().await;
    let outcome = outcome?;
    out.result(&outcome, &describe(&outcome, verb))
}

pub async fn verify(args: &AppArg, library: Library, out: Output) -> anyhow::Result<()> {
    if library.app_state(args.app_id)?.is_none() {
        return Err(steamcli_core::Error::NotInstalled(args.app_id).into());
    }
    let opts = Options {
        verify: true,
        ..Options::default()
    };
    let interrupt = progress::Interrupt::listen(out.json);
    let online = online().await?;
    let outcome = run_one(&online, &library, args.app_id, &opts, &interrupt).await;
    online.session.log_off().await;
    let outcome = outcome?;
    out.result(&outcome, &describe(&outcome, Verb::Verify))
}

/// One entry of `update --json`.
#[derive(Serialize)]
struct Updated {
    app_id: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn update_targets(args: &UpdateArgs, library: &Library) -> anyhow::Result<Vec<u32>> {
    if args.all {
        return Ok(library.installed()?.iter().map(|a| a.app_id).collect());
    }
    for &id in &args.app_ids {
        if library.app_state(id)?.is_none() {
            return Err(steamcli_core::Error::NotInstalled(id).into());
        }
    }
    Ok(args.app_ids.clone())
}

pub async fn update(args: &UpdateArgs, library: Library, out: Output) -> anyhow::Result<()> {
    let ids = update_targets(args, &library)?;
    if ids.is_empty() {
        return out.result(&Vec::<Updated>::new(), "Nothing installed.");
    }
    let interrupt = progress::Interrupt::listen(out.json);
    let online = online().await?;
    let mut results = Vec::new();
    // Ctrl-C stops the whole run, not just this game.
    for id in ids.into_iter().take_while(|_| !interrupt.stopped()) {
        let result = run_one(&online, &library, id, &Options::default(), &interrupt).await;
        results.push(Updated {
            app_id: id,
            error: result.as_ref().err().map(|e| format!("{e:#}")),
            outcome: result.ok(),
        });
    }
    online.session.log_off().await;
    out.result(&results, &update_summary(&results))?;
    if interrupt.stopped() {
        return Err(steamcli_core::Error::Stopped.into());
    }
    let failed = results.iter().filter(|r| r.error.is_some()).count();
    if failed > 0 {
        return Err(events::coded(
            "update_failed",
            format!("{failed} of {} updates failed", results.len()),
        ));
    }
    Ok(())
}

fn update_summary(results: &[Updated]) -> String {
    let lines: Vec<String> = results
        .iter()
        .map(|r| match (&r.outcome, &r.error) {
            (Some(o), _) => describe(o, Verb::Update),
            (None, Some(e)) => format!("app {}: {e}", r.app_id),
            (None, None) => String::new(),
        })
        .collect();
    lines.join("\n")
}

fn describe(o: &Outcome, verb: Verb) -> String {
    let mut s = String::new();
    let version = if o.branch == "public" {
        format!("build {}, {}", o.build_id, o.os)
    } else {
        format!("build {}, {}, branch {}", o.build_id, o.os, o.branch)
    };
    if o.up_to_date {
        let _ = write!(s, "{} is up to date ({version}).", o.name);
    } else if verb == Verb::Verify {
        let repaired = o.files - o.unchanged_files;
        let _ = write!(
            s,
            "Verified {}: {} checked, {repaired} repaired.",
            o.name,
            format::files(o.files as u64)
        );
    } else {
        let done = if verb == Verb::Install {
            "Installed"
        } else {
            "Updated"
        };
        let _ = write!(
            s,
            "{done} {} ({version}) in {}.\nDownloaded {}, reused {}; {} files written, {} removed.",
            o.name,
            o.dir.display(),
            format::size(o.downloaded_bytes),
            format::size(o.reused_bytes),
            o.files - o.unchanged_files,
            o.removed_files
        );
    }
    if !o.skipped_depots.is_empty() {
        let ids: Vec<String> = o.skipped_depots.iter().map(u32::to_string).collect();
        let _ = write!(
            s,
            "\nSkipped depots your license doesn't include: {}.",
            ids.join(", ")
        );
    }
    s
}

pub fn uninstall(args: &UninstallArgs, library: Library, out: Output) -> anyhow::Result<()> {
    let state = library
        .app_state(args.app_id)?
        .ok_or(steamcli_core::Error::NotInstalled(args.app_id))?;
    let dir = library.app_entry(&state.install_dir)?;
    if !args.yes && !confirm(&state, &dir, out.json)? {
        // A choice, not a failure.
        eprintln!("Kept {}.", state.name);
        return Ok(());
    }
    let removed = install::uninstall(&library, args.app_id)?;
    out.result(
        &removed,
        &format!("Removed {} ({}).", removed.name, dir.display()),
    )
}

/// Ask on the terminal; never with `--json` or without a terminal.
fn confirm(state: &AppState, dir: &std::path::Path, json: bool) -> anyhow::Result<bool> {
    let hint = format!("add --yes to remove {} without asking", state.name);
    super::can_ask(json, hint)?;
    super::ask(&format!(
        "Remove {} ({}) from {}?",
        state.name,
        size_note(state, dir),
        dir.display()
    ))
}

/// The size Steam records once an install is complete; before that, what
/// is on disk so far.
fn size_note(state: &AppState, dir: &std::path::Path) -> String {
    if state.complete {
        format::size(state.size_on_disk)
    } else {
        format!("unfinished, {} so far", format::size(disk_usage(dir)))
    }
}

/// Bytes in the files under `dir` (links not followed).
fn disk_usage(dir: &std::path::Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .filter_map(|e| Some((e.file_type().ok()?, e)))
        .map(|(kind, e)| {
            if kind.is_dir() {
                disk_usage(&e.path())
            } else if kind.is_file() {
                e.metadata().map_or(0, |m| m.len())
            } else {
                0
            }
        })
        .sum()
}

pub fn installed(library: Library, out: Output) -> anyhow::Result<()> {
    let apps = library.installed()?;
    out.result(&apps, &installed_table(&apps, &library))
}

fn installed_table(apps: &[AppState], library: &Library) -> String {
    if apps.is_empty() {
        return format!("Nothing installed in {}.", library.root().display());
    }
    let mut s = format!(
        "{:>8}  {:<10}  {:>10}  {:<16}  NAME\n",
        "APPID", "BUILD", "SIZE", "VERSION"
    );
    for a in apps {
        let version = if a.branch == "public" {
            a.os.clone()
        } else {
            format!("{} ({})", a.os, a.branch)
        };
        let mut name: String = a.name.chars().filter(|c| !c.is_control()).collect();
        if !a.complete {
            name.push_str("  (unfinished: run update)");
        }
        let _ = writeln!(
            s,
            "{:>8}  {:<10}  {:>10}  {:<16}  {name}",
            a.app_id,
            a.build_id,
            format::size(a.size_on_disk),
            version
        );
    }
    let _ = write!(
        s,
        "{} installed in {}",
        apps.len(),
        library.root().display()
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_installs_show_what_is_on_disk() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(tmp.path().join("bin")).unwrap();
        std::fs::write(tmp.path().join("a"), [0; 1000]).unwrap();
        std::fs::write(tmp.path().join("bin/b"), [0; 1048]).unwrap();
        std::os::unix::fs::symlink("/usr", tmp.path().join("link")).unwrap();
        let mut state = steamcli_core::install::AppState {
            app_id: 1,
            name: "G".into(),
            install_dir: "G".into(),
            build_id: 1,
            size_on_disk: 0,
            last_updated: 0,
            depots: Vec::new(),
            branch: "public".into(),
            language: "english".into(),
            os: "linux".into(),
            complete: false,
        };
        assert_eq!(size_note(&state, tmp.path()), "unfinished, 2.0 KiB so far");
        state.complete = true;
        state.size_on_disk = 3 << 20;
        assert_eq!(size_note(&state, tmp.path()), "3.0 MiB");
    }

    fn outcome() -> Outcome {
        Outcome {
            app_id: 500,
            name: "Tiny Game".into(),
            dir: "/lib/steamapps/common/Tiny Game".into(),
            os: "linux".into(),
            branch: "public".into(),
            build_id: 1,
            up_to_date: false,
            files: 4,
            unchanged_files: 1,
            removed_files: 0,
            downloaded_bytes: 2048,
            reused_bytes: 0,
            skipped_depots: vec![504],
        }
    }

    #[test]
    fn describes_outcomes() {
        assert_eq!(
            describe(&outcome(), Verb::Install),
            "Installed Tiny Game (build 1, linux) in /lib/steamapps/common/Tiny Game.\n\
             Downloaded 2.0 KiB, reused 0 B; 3 files written, 0 removed.\n\
             Skipped depots your license doesn't include: 504."
        );
        let verified = Outcome {
            skipped_depots: vec![],
            ..outcome()
        };
        assert_eq!(
            describe(&verified, Verb::Verify),
            "Verified Tiny Game: 4 files checked, 3 repaired."
        );
        let current = Outcome {
            up_to_date: true,
            branch: "beta".into(),
            skipped_depots: vec![],
            ..outcome()
        };
        assert_eq!(
            describe(&current, Verb::Update),
            "Tiny Game is up to date (build 1, linux, branch beta)."
        );
    }

    #[test]
    fn summarises_updates() {
        let results = [
            Updated {
                app_id: 500,
                outcome: Some(Outcome {
                    up_to_date: true,
                    skipped_depots: vec![],
                    ..outcome()
                }),
                error: None,
            },
            Updated {
                app_id: 7,
                outcome: None,
                error: Some("boom".into()),
            },
        ];
        assert_eq!(
            update_summary(&results),
            "Tiny Game is up to date (build 1, linux).\napp 7: boom"
        );
    }

    #[test]
    fn empty_library() {
        let lib = Library::new("/nowhere");
        assert_eq!(installed_table(&[], &lib), "Nothing installed in /nowhere.");
    }
}
