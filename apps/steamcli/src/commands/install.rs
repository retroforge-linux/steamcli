//! `install`, `update`, `verify`, `uninstall` and `installed`.

use super::{Output, logon};
use crate::cli::{AppArg, InstallArgs, UninstallArgs, UpdateArgs};
use crate::{events, format, progress};
use serde::Serialize;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;
use steamcli_core::install::{self, AppState, Library, Options, Outcome, Space};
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
        keep_free: args.space.keep_free,
        replace: args.replace,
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
    /// With an `error` for too little disk space.
    #[serde(skip_serializing_if = "Option::is_none")]
    space: Option<Space>,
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
    if args.check {
        return check(&ids, &library, out).await;
    }
    let interrupt = progress::Interrupt::listen(out.json);
    let online = online().await?;
    let opts = Options {
        keep_free: args.space.keep_free,
        ..Options::default()
    };
    let mut results = Vec::new();
    // Ctrl-C stops the whole run, not just this game.
    for id in ids.into_iter().take_while(|_| !interrupt.stopped()) {
        let result = run_one(&online, &library, id, &opts, &interrupt).await;
        results.push(Updated {
            app_id: id,
            error: result.as_ref().err().map(|e| format!("{e:#}")),
            space: match &result {
                Err(steamcli_core::Error::NoSpace(space)) => Some(space.clone()),
                _ => None,
            },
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

/// One entry of `update --check --json`.
#[derive(Debug, Serialize)]
struct Checked {
    app_id: u32,
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    update: Option<bool>,
    branch: String,
    build_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    latest_build_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    download_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<CheckError>,
}

#[derive(Debug, Serialize)]
struct CheckError {
    code: &'static str,
    message: String,
}

/// `update --check`: what an update would change, without changing it.
/// A game that can't be checked is an error in its entry, not of the run.
async fn check(ids: &[u32], library: &Library, out: Output) -> anyhow::Result<()> {
    let online = online().await?;
    let results = install::check_updates(&online.session, library, ids, &online.owned).await;
    online.session.log_off().await;
    let entries: Vec<Checked> = results
        .into_iter()
        .map(|(id, result)| checked(id, result, library))
        .collect();
    out.result(&entries, &check_summary(&entries))
}

fn checked(
    app_id: u32,
    result: steamcli_core::Result<install::UpdateCheck>,
    library: &Library,
) -> Checked {
    match result {
        Ok(c) => Checked {
            app_id,
            name: c.name,
            update: Some(c.update),
            branch: c.branch,
            build_id: c.build_id,
            latest_build_id: Some(c.latest_build_id),
            download_bytes: c.download_bytes,
            error: None,
        },
        Err(e) => {
            // What the install record says, when it can be read.
            let state = library.app_state(app_id).ok().flatten();
            let e = anyhow::Error::from(e);
            Checked {
                app_id,
                name: state.as_ref().map_or_else(String::new, |s| s.name.clone()),
                update: None,
                branch: state
                    .as_ref()
                    .map_or_else(String::new, |s| s.branch.clone()),
                build_id: state.map_or(0, |s| s.build_id),
                latest_build_id: None,
                download_bytes: None,
                error: Some(CheckError {
                    code: events::error_code(&e),
                    message: format!("{e:#}"),
                }),
            }
        }
    }
}

fn check_summary(entries: &[Checked]) -> String {
    let updates: Vec<&Checked> = entries.iter().filter(|c| c.update == Some(true)).collect();
    let failed: Vec<&Checked> = entries.iter().filter(|c| c.error.is_some()).collect();
    let mut s = String::new();
    if updates.is_empty() && failed.is_empty() {
        return "Everything is up to date.".into();
    }
    if !updates.is_empty() {
        let _ = writeln!(
            s,
            "{:>8}  {:<10}  {:<10}  {:>10}  NAME",
            "APPID", "BUILD", "LATEST", "DOWNLOAD"
        );
        for c in &updates {
            let mut name: String = c.name.chars().filter(|c| !c.is_control()).collect();
            if c.branch != "public" {
                let _ = write!(name, " ({})", c.branch);
            }
            let _ = writeln!(
                s,
                "{:>8}  {:<10}  {:<10}  {:>10}  {name}",
                c.app_id,
                c.build_id,
                c.latest_build_id.unwrap_or(0),
                c.download_bytes.map_or_else(|| "?".into(), format::size)
            );
        }
    }
    for c in &failed {
        let message = c.error.as_ref().map_or("", |e| e.message.as_str());
        let who = if c.name.is_empty() {
            format!("app {}", c.app_id)
        } else {
            format!("app {} ({})", c.app_id, c.name)
        };
        let _ = writeln!(s, "{who}: cannot check: {}", format::clean(message));
    }
    let games = |n: usize| if n == 1 { "game" } else { "games" };
    let _ = write!(
        s,
        "{} of {} {} {} an update.",
        updates.len(),
        entries.len(),
        games(entries.len()),
        if updates.len() == 1 { "has" } else { "have" }
    );
    s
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
            disabled_dlc: Vec::new(),
            shared_depots: Vec::new(),
            install_scripts: Vec::new(),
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
                space: None,
            },
            Updated {
                app_id: 7,
                outcome: None,
                error: Some("boom".into()),
                space: None,
            },
        ];
        assert_eq!(
            update_summary(&results),
            "Tiny Game is up to date (build 1, linux).\napp 7: boom"
        );
    }

    fn up_to_date(app_id: u32, name: &str) -> Checked {
        Checked {
            app_id,
            name: name.into(),
            update: Some(false),
            branch: "public".into(),
            build_id: 1,
            latest_build_id: Some(1),
            download_bytes: Some(0),
            error: None,
        }
    }

    #[test]
    fn check_summary_when_all_is_current() {
        let entries = [up_to_date(500, "Tiny Game"), up_to_date(440, "TF2")];
        assert_eq!(check_summary(&entries), "Everything is up to date.");
    }

    #[test]
    fn check_summary_lists_updates_and_failures() {
        let entries = [
            Checked {
                update: Some(true),
                branch: "beta".into(),
                latest_build_id: Some(2),
                download_bytes: Some(2048),
                ..up_to_date(500, "Tiny Game")
            },
            Checked {
                update: Some(true),
                latest_build_id: Some(9),
                download_bytes: None,
                ..up_to_date(440, "TF2")
            },
            up_to_date(1, "Current"),
            Checked {
                update: None,
                latest_build_id: None,
                download_bytes: None,
                error: Some(CheckError {
                    code: "unknown_app",
                    message: "boom".into(),
                }),
                ..up_to_date(7, "Gone")
            },
        ];
        assert_eq!(
            check_summary(&entries),
            "   APPID  BUILD       LATEST        DOWNLOAD  NAME\n\
             \x20    500  1           2              2.0 KiB  Tiny Game (beta)\n\
             \x20    440  1           9                    ?  TF2\n\
             app 7 (Gone): cannot check: boom\n\
             2 of 4 games have an update."
        );
    }

    #[test]
    fn check_entries_as_json() {
        let ok = serde_json::to_value(up_to_date(500, "Tiny Game")).unwrap();
        assert_eq!(
            ok,
            serde_json::json!({"app_id": 500, "name": "Tiny Game", "update": false,
                "branch": "public", "build_id": 1, "latest_build_id": 1, "download_bytes": 0})
        );
        let lib = Library::new("/nowhere");
        let failed = checked(7, Err(steamcli_core::Error::UnknownApp(7)), &lib);
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["error"]["code"], "unknown_app");
        assert!(json.get("update").is_none(), "{json}");
        assert_eq!(json["app_id"], 7);
    }

    #[test]
    fn empty_library() {
        let lib = Library::new("/nowhere");
        assert_eq!(installed_table(&[], &lib), "Nothing installed in /nowhere.");
    }
}
