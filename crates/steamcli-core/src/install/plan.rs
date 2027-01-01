//! What an install will do: the version wanted (OS, branch, language) and
//! which depots need downloading, decided from app info and the install
//! record.

use super::Options;
use super::acf::{AppState, InstalledDepot};
use super::pick::{self, Picked, Want};
use crate::library::AppInfo;
use crate::{Error, Result};
use std::collections::HashSet;

pub(super) struct Plan<'a> {
    pub os: String,
    pub branch: String,
    pub language: String,
    pub install_dir: String,
    /// Depots to download (or check).
    pub todo: Vec<Picked<'a>>,
    /// Installed depots left as they are.
    pub keep: Vec<InstalledDepot>,
    /// Other apps' depots installed in their folder (`sharedinstall`), each with the manifest
    /// of the app it comes from: [`super::shared`] installs them.
    pub shared: Vec<Picked<'a>>,
    /// DLC left out: the record's, plus the owned DLC an install without DLC
    /// skipped.
    pub disabled_dlc: Vec<u32>,
}

/// The version asked for, else the installed one, else the defaults.
struct Version {
    os: String,
    branch: String,
    language: String,
}

pub(super) fn plan<'a>(
    app: &'a AppInfo,
    existing: Option<&AppState>,
    owned: &HashSet<u32>,
    opts: &Options,
) -> Result<Plan<'a>> {
    let v = version(app, existing, opts)?;
    let installed: HashSet<u32> = depots(existing).iter().map(|d| d.depot).collect();
    let mut disabled: HashSet<u32> = existing
        .map(|e| e.disabled_dlc.iter().copied().collect())
        .unwrap_or_default();
    let want = Want {
        os: &v.os,
        language: &v.language,
        branch: &v.branch,
        owned,
        installed: &installed,
        dlc: opts.dlc,
        disabled_dlc: &disabled,
    };
    let picked = pick::pick(app, &want);
    if !opts.dlc {
        // Remembered, so a later update doesn't add them after all.
        let skipped = app
            .depots
            .iter()
            .filter_map(|d| d.dlc_app)
            .filter(|a| owned.contains(a))
            .filter(|a| !picked.iter().any(|p| p.depot.dlc_app == Some(*a)));
        disabled.extend(skipped.collect::<Vec<_>>());
    }
    let mut disabled_dlc: Vec<u32> = disabled.into_iter().collect();
    disabled_dlc.sort_unstable();
    if picked.is_empty() {
        return Err(Error::NoContent {
            app: app.name.clone(),
            os: v.os,
        });
    }
    let (shared, own): (Vec<Picked>, Vec<Picked>) =
        picked.into_iter().partition(|p| p.depot.shared_install);
    let (todo, keep) = split(own, existing, opts.verify);
    let install_dir = existing.map_or_else(|| folder_name(app), |e| e.install_dir.clone());
    Ok(Plan {
        os: v.os,
        branch: v.branch,
        language: v.language,
        install_dir,
        todo,
        keep,
        shared,
        disabled_dlc,
    })
}

fn depots(existing: Option<&AppState>) -> &[InstalledDepot] {
    existing.map_or(&[], |e| &e.depots)
}

fn version(app: &AppInfo, existing: Option<&AppState>, opts: &Options) -> Result<Version> {
    let choose = |asked: &Option<String>, installed: fn(&AppState) -> &String, default: &str| {
        asked
            .clone()
            .or_else(|| existing.map(|e| installed(e).clone()))
            .unwrap_or_else(|| default.to_string())
    };
    let branch = choose(&opts.branch, |e| &e.branch, "public");
    check_branch(app, &branch)?;
    Ok(Version {
        os: os(app, opts.os.as_deref(), existing)?,
        branch,
        language: choose(&opts.language, |e| &e.language, "english"),
    })
}

/// Whether `state` is a version for another OS than the one asked for.
pub(super) fn is_other_os(state: &AppState, opts: &Options) -> bool {
    opts.os.as_ref().is_some_and(|os| *os != state.os)
}

/// `old` with nothing installed any more: the branch, the language and the
/// DLC left out stay as chosen.
pub(super) fn emptied(old: &AppState) -> AppState {
    AppState {
        depots: Vec::new(),
        shared_depots: Vec::new(),
        install_scripts: Vec::new(),
        build_id: 0,
        size_on_disk: 0,
        complete: false,
        ..old.clone()
    }
}

/// Switching an installed game to another OS's version would mix the two
/// in one folder: the installed one has to go first ([`Options::replace`]).
fn os(app: &AppInfo, requested: Option<&str>, existing: Option<&AppState>) -> Result<String> {
    if let Some(os) = requested {
        if !pick::OSES.contains(&os) {
            return Err(Error::Config(format!(
                "unknown OS {os:?}: use linux, windows or macos"
            )));
        }
        if let Some(e) = existing.filter(|e| !e.depots.is_empty() && e.os != os) {
            return Err(Error::OsChange {
                installed: e.os.clone(),
                requested: os.to_string(),
            });
        }
    }
    Ok(pick::target_os(
        app,
        requested,
        existing.map(|e| e.os.as_str()),
    ))
}

fn check_branch(app: &AppInfo, branch: &str) -> Result<()> {
    if branch == "public" {
        return Ok(());
    }
    match app.branches.iter().find(|b| b.name == branch) {
        None => Err(Error::NoBranch(branch.to_string())),
        Some(b) if b.password_required => Err(Error::BranchPassword(branch.to_string())),
        Some(_) => Ok(()),
    }
}

/// Which picked depots need work, and which installed ones stay as they
/// are. Nothing counts as done in the record of an unfinished install.
fn split<'a>(
    picked: Vec<Picked<'a>>,
    existing: Option<&AppState>,
    verify: bool,
) -> (Vec<Picked<'a>>, Vec<InstalledDepot>) {
    let installed = depots(existing);
    let trusted = !verify && existing.is_some_and(|e| e.complete);
    let done = |p: &Picked| {
        trusted
            && installed
                .iter()
                .any(|d| d.depot == p.depot.id && d.manifest == p.manifest.gid)
    };
    let todo: Vec<Picked> = picked.into_iter().filter(|p| !done(p)).collect();
    // Unchanged depots, and installed ones no longer offered: kept as is.
    let keep = installed
        .iter()
        .filter(|d| !todo.iter().any(|p| p.depot.id == d.depot))
        .cloned()
        .collect();
    (todo, keep)
}

/// `config/installdir`, else the name without characters Windows forbids.
pub(super) fn folder_name(app: &AppInfo) -> String {
    if !app.install_dir.is_empty() {
        return app.install_dir.clone();
    }
    app.name
        .chars()
        .map(|c| {
            if matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|' | '/' | '\\') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim_end_matches([' ', '.'])
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, dir: &str) -> AppInfo {
        AppInfo {
            app_id: 1,
            name: name.into(),
            kind: "game".into(),
            os_list: vec!["linux".into(), "windows".into()],
            parent: None,
            install_dir: dir.into(),
            depots: vec![],
            branches: vec![],
            cloud: None,
            launch: Vec::new(),
            deck_runtime: String::new(),
            frame_runtime: String::new(),
            frame_tso: String::new(),
            tool_mappings: Vec::new(),
            art: Default::default(),
            only_shared_depots: false,
            install_script_keys: false,
        }
    }

    fn installed(os: &str, depots: Vec<InstalledDepot>) -> AppState {
        AppState {
            app_id: 1,
            name: "x".into(),
            install_dir: "x".into(),
            build_id: 1,
            size_on_disk: 0,
            last_updated: 0,
            depots,
            branch: "public".into(),
            language: "english".into(),
            os: os.into(),
            complete: true,
            disabled_dlc: vec![],
            shared_depots: vec![],
            install_scripts: Vec::new(),
        }
    }

    #[test]
    fn folder_names_are_safe() {
        assert_eq!(folder_name(&app("x", "Half-Life")), "Half-Life");
        assert_eq!(
            folder_name(&app("Portal: Still Alive...", "")),
            "Portal_ Still Alive"
        );
        assert_eq!(folder_name(&app("a/b\\c", "")), "a_b_c");
    }

    #[test]
    fn os_changes_need_an_uninstall() {
        let a = app("x", "x");
        let depot = InstalledDepot {
            depot: 2,
            manifest: 3,
            size: 1,
            dlc_app: None,
        };
        let linux = installed("linux", vec![depot]);
        let unstarted = installed("linux", vec![]);

        assert_eq!(os(&a, None, Some(&linux)).unwrap(), "linux");
        assert_eq!(os(&a, Some("linux"), Some(&linux)).unwrap(), "linux");
        assert!(matches!(
            os(&a, Some("windows"), Some(&linux)),
            Err(Error::OsChange { .. })
        ));
        assert_eq!(
            os(&a, Some("windows"), Some(&unstarted)).unwrap(),
            "windows"
        );
        assert!(matches!(os(&a, Some("amiga"), None), Err(Error::Config(_))));
    }
}
