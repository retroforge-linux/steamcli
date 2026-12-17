//! `apps list`, `apps info` and `apps survey`.

use super::{Output, logon};
use crate::cli::{AppsCommand, InfoArgs, ListArgs};
use crate::format::{self, clean};
use serde::Serialize;
use std::fmt::Write;
use std::path::PathBuf;
use steamcli_core::install::Library;
use steamcli_core::library::{self, AppInfo, ListFilter, appinfo::Depot, art::Art};

/// Longest name shown in full in the list.
const MAX_NAME_WIDTH: usize = 48;

pub async fn run(cmd: &AppsCommand, library: Option<PathBuf>, out: Output) -> anyhow::Result<()> {
    match cmd {
        AppsCommand::List(args) => list(args, out).await,
        AppsCommand::Info(args) => info(args, out).await,
        AppsCommand::Survey(args) => {
            survey(args, super::install::open_library(library)?, out).await
        }
    }
}

/// One entry of `apps survey --json`.
#[derive(Serialize, Debug, PartialEq)]
struct Surveyed {
    app_id: u32,
    name: String,
    kind: String,
    /// Other apps' depots: (depot, app it comes from, installed in that app's folder).
    borrowed_depots: Vec<(u32, u32, bool)>,
    /// App info names an install script.
    install_script_in_app_info: bool,
    /// Installed here: the files its kept manifests flag as install scripts.
    install_scripts: Vec<String>,
}

/// What an owned app needs besides its own depots; `None` when nothing.
fn surveyed(app: &AppInfo, library: &Library) -> Option<Surveyed> {
    let borrowed: Vec<(u32, u32, bool)> = app
        .depots
        .iter()
        .filter_map(|d| Some((d.id, d.from_app?, d.shared_install)))
        .collect();
    let scripts: Vec<String> = library
        .app_state(app.app_id)
        .ok()
        .flatten()
        .into_iter()
        .flat_map(|s| s.depots)
        .filter_map(|d| library.cached_manifest(d.depot, d.manifest))
        .flat_map(|m| m.files)
        .filter(|f| f.install_script)
        .map(|f| f.name)
        .collect();
    (!borrowed.is_empty() || app.install_script_keys || !scripts.is_empty()).then(|| Surveyed {
        app_id: app.app_id,
        name: app.name.clone(),
        kind: app.kind.clone(),
        borrowed_depots: borrowed,
        install_script_in_app_info: app.install_script_keys,
        install_scripts: scripts,
    })
}

async fn survey(args: &ListArgs, library: Library, out: Output) -> anyhow::Result<()> {
    let mut session = logon().await?;
    let licenses = library::licenses(&mut session).await?;
    let apps = library::owned_apps(&session, &licenses, ListFilter { all: args.all }).await?;
    session.log_off().await;
    let found: Vec<Surveyed> = apps.iter().filter_map(|a| surveyed(a, &library)).collect();
    let mut text = String::new();
    for s in &found {
        let depots: Vec<String> = s
            .borrowed_depots
            .iter()
            .map(|(d, from, shared)| {
                format!("{d} of {from}{}", if *shared { " (shared)" } else { "" })
            })
            .collect();
        let _ = writeln!(text, "{}  {}", s.app_id, clean(&s.name));
        if !depots.is_empty() {
            let _ = writeln!(text, "  depots of other apps: {}", depots.join(", "));
        }
        if s.install_script_in_app_info {
            let _ = writeln!(text, "  app info names an install script");
        }
        for f in &s.install_scripts {
            let _ = writeln!(text, "  install script: {}", clean(f));
        }
    }
    if found.is_empty() {
        text = "None of your apps uses other apps' depots or install scripts.".into();
    }
    out.result(&found, text.trim_end())
}

/// One line of `apps list --json`.
#[derive(Serialize)]
struct Listed<'a> {
    app_id: u32,
    name: &'a str,
    kind: &'a str,
    os_list: &'a [String],
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<u32>,
    art: &'a Art,
}

async fn list(args: &ListArgs, out: Output) -> anyhow::Result<()> {
    let mut session = logon().await?;
    let licenses = library::licenses(&mut session).await?;
    let apps = library::owned_apps(&session, &licenses, ListFilter { all: args.all }).await?;
    session.log_off().await;

    let json: Vec<Listed> = apps
        .iter()
        .map(|a| Listed {
            app_id: a.app_id,
            name: &a.name,
            kind: &a.kind,
            os_list: &a.os_list,
            parent: a.parent,
            art: &a.art,
        })
        .collect();
    out.result(&json, &list_table(&apps, args.all))
}

fn list_table(apps: &[AppInfo], with_kind: bool) -> String {
    if apps.is_empty() {
        return "No apps.".into();
    }
    let names: Vec<String> = apps.iter().map(|a| clean(&a.name)).collect();
    let width = column_width(names.iter().map(String::as_str), "NAME").min(MAX_NAME_WIDTH);
    let kind_width = column_width(apps.iter().map(|a| a.kind.as_str()), "TYPE");
    let kind = |k: &str| {
        if with_kind {
            format!("{:<kind_width$}  ", clean(k))
        } else {
            String::new()
        }
    };
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{:>8}  {}{:<width$}  PLATFORMS",
        "APPID",
        kind("TYPE"),
        "NAME"
    );
    for (a, name) in apps.iter().zip(&names) {
        let _ = writeln!(
            s,
            "{:>8}  {}{:<width$}  {}",
            a.app_id,
            kind(&a.kind),
            truncate(name, width),
            clean(&a.os_list.join(", "))
        );
    }
    let _ = write!(s, "{} apps", apps.len());
    s
}

fn column_width<'a>(values: impl Iterator<Item = &'a str>, header: &str) -> usize {
    values
        .map(|v| v.chars().count())
        .chain([header.len()])
        .max()
        .unwrap_or(0)
}

fn truncate(s: &str, width: usize) -> String {
    if s.chars().count() <= width {
        return s.to_string();
    }
    let mut t: String = s.chars().take(width.saturating_sub(1)).collect();
    t.push('…');
    t
}

async fn info(args: &InfoArgs, out: Output) -> anyhow::Result<()> {
    let session = logon().await?;
    let app = library::app_info(&session, args.app_id).await?;
    session.log_off().await;
    let Some(app) = app else {
        return Err(steamcli_core::Error::UnknownApp(args.app_id).into());
    };
    out.result(&app, &details(&app))
}

fn details(app: &AppInfo) -> String {
    let mut s = String::new();
    let none = || "-".to_string();
    let _ = writeln!(s, "{} ({})", clean(&app.name), app.app_id);
    let _ = writeln!(s, "Type:         {}", clean(&app.kind));
    if let Some(parent) = app.parent {
        let _ = writeln!(s, "Belongs to:   {parent}");
    }
    let platforms = Some(clean(&app.os_list.join(", "))).filter(|p| !p.is_empty());
    let _ = writeln!(s, "Platforms:    {}", platforms.unwrap_or_else(none));
    let install_dir = Some(clean(&app.install_dir)).filter(|d| !d.is_empty());
    let _ = writeln!(s, "Install dir:  {}", install_dir.unwrap_or_else(none));
    let cloud = app
        .cloud
        .as_ref()
        .map(|c| format!("{} quota, {} files max", format::size(c.quota), c.max_files));
    let _ = writeln!(s, "Steam Cloud:  {}", cloud.unwrap_or_else(|| "no".into()));
    if !app.branches.is_empty() {
        let _ = writeln!(s, "Branches:");
        for b in &app.branches {
            let lock = if b.password_required {
                "  (password)"
            } else {
                ""
            };
            let _ = writeln!(
                s,
                "  {:<20} build {:<10} {}{lock}",
                clean(&b.name),
                b.build_id,
                format::date(b.updated)
            );
        }
    }
    if !app.deck_runtime.is_empty() {
        let _ = writeln!(s, "Deck runs it: {}", clean(&app.deck_runtime));
    }
    if !app.frame_runtime.is_empty() {
        let _ = writeln!(s, "Frame runs it: {}", clean(&app.frame_runtime));
    }
    if !app.tool_mappings.is_empty() {
        let _ = writeln!(s, "Tool mappings: {} game(s)", app.tool_mappings.len());
    }
    if !app.launch.is_empty() {
        let _ = writeln!(s, "Launch:");
        for e in &app.launch {
            let mut when = Vec::new();
            if !e.os_list.is_empty() {
                when.push(clean(&e.os_list.join(",")));
            }
            if !e.arch.is_empty() {
                when.push(format!("{}-bit", clean(&e.arch)));
            }
            if !e.beta_key.is_empty() {
                when.push(format!("branch {}", clean(&e.beta_key)));
            }
            let when = if when.is_empty() {
                String::new()
            } else {
                format!(" [{}]", when.join(", "))
            };
            let _ = writeln!(
                s,
                "  {:<3} {} {}{when}",
                clean(&e.id),
                clean(&e.executable),
                clean(&e.arguments)
            );
        }
    }
    if !app.depots.is_empty() {
        let _ = writeln!(s, "Depots:");
        for d in &app.depots {
            let _ = writeln!(s, "  {}", depot_line(d));
        }
    }
    s.trim_end().to_string()
}

/// `id  platforms  size  name [notes]`; size from the public manifest.
fn depot_line(d: &Depot) -> String {
    let os = Some(clean(&d.os_list.join(","))).filter(|o| !o.is_empty());
    let size = d
        .manifests
        .iter()
        .find(|m| m.branch == "public")
        .map(|m| m.size)
        .filter(|&s| s > 0)
        .or(Some(d.max_size).filter(|&s| s > 0))
        .map(format::size);
    let mut notes = Vec::new();
    if !d.language.is_empty() {
        notes.push(clean(&d.language));
    }
    if let Some(dlc) = d.dlc_app {
        notes.push(format!("DLC {dlc}"));
    }
    if let Some(app) = d.from_app {
        notes.push(format!("shared from {app}"));
    }
    let notes = if notes.is_empty() {
        String::new()
    } else {
        format!(" [{}]", notes.join(", "))
    };
    format!(
        "{:<10} {:<22} {:>10}  {}{notes}",
        d.id,
        os.unwrap_or_else(|| "all".into()),
        size.unwrap_or_default(),
        clean(&d.name)
    )
    .trim_end()
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncates_long_names() {
        assert_eq!(truncate("Portal", 10), "Portal");
        assert_eq!(truncate("Portal 2: The Final Hours", 10), "Portal 2:…");
    }

    #[test]
    fn strips_control_characters() {
        assert_eq!(clean("Evil\u{1b}[2JGame\n"), "Evil[2JGame");
    }

    #[test]
    fn empty_list() {
        assert_eq!(list_table(&[], false), "No apps.");
    }

    #[test]
    fn survey_names_other_apps_depots() {
        let text = r#""appinfo" { "common" { "name" "Mirage" "type" "Game" }
            "depots" { "228988" { "depotfromapp" "228980" "sharedinstall" "1" }
                       "1716751" { "depotfromapp" "1716750" "manifests" { "public" "7" } }
                       "3035571" { "manifests" { "public" "8" } } } }"#;
        let app = library::appinfo::parse(3035570, text).unwrap();
        let lib = Library::new("/nonexistent");
        let s = surveyed(&app, &lib).unwrap();
        assert_eq!(
            s.borrowed_depots,
            vec![(228988, 228980, true), (1716751, 1716750, false)]
        );
        assert!(!s.install_script_in_app_info && s.install_scripts.is_empty());
        let plain = library::appinfo::parse(
            1,
            r#""appinfo" { "common" { "name" "x" } "depots" { "2" { "manifests" { "public" "3" } } } }"#,
        )
        .unwrap();
        assert_eq!(surveyed(&plain, &lib), None);
    }
}
