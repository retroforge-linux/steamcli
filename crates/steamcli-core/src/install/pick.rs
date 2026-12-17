//! Which depots an install needs: the version for one OS (Linux when the
//! game has one), 64-bit over 32-bit, the language asked for, and the
//! owned DLC. Ported from SteamInRust's `pick_depots_for`.
//!
//! Depots of other apps (`depotfromapp`) are picked by the same rules, by their entry in this
//! game's app info: the ones it lists a manifest for go into the game's folder (Ubisoft Connect
//! in a Ubisoft game); the shared installs (`sharedinstall`) get theirs from the app they come
//! from (see [`super::shared`]) and go into that app's folder.

use crate::library::appinfo::{AppInfo, Depot, DepotManifest};
use std::collections::HashSet;

pub const OSES: &[&str] = &["linux", "windows", "macos"];

/// What to install.
#[derive(Debug, Clone)]
pub struct Want<'a> {
    pub os: &'a str,
    pub language: &'a str,
    pub branch: &'a str,
    /// Apps the account owns (for DLC).
    pub owned: &'a HashSet<u32>,
    /// Depots on disk now (empty for a new install).
    pub installed: &'a HashSet<u32>,
    /// Install owned DLC, also DLC bought since the game was installed.
    pub dlc: bool,
    /// DLC left out, which no update adds.
    pub disabled_dlc: &'a HashSet<u32>,
}

/// One depot to install, at the manifest for the branch.
#[derive(Debug, Clone, Copy)]
pub struct Picked<'a> {
    pub depot: &'a Depot,
    pub manifest: &'a DepotManifest,
}

/// The OS asked for; else the installed version's; else Linux when the
/// game has a Linux version, else Windows (for Proton).
pub fn target_os(app: &AppInfo, requested: Option<&str>, installed: Option<&str>) -> String {
    if let Some(os) = requested.or(installed) {
        return os.to_lowercase();
    }
    let has_linux = app.os_list.iter().any(|o| o == "linux")
        || app
            .depots
            .iter()
            .any(|d| d.os_list.iter().any(|o| o == "linux"));
    if has_linux { "linux" } else { "windows" }.to_string()
}

/// The depot's manifest on `branch`, or on `public` when the branch doesn't
/// change that depot.
pub fn manifest_for<'a>(depot: &'a Depot, branch: &str) -> Option<&'a DepotManifest> {
    let on = |b: &str| depot.manifests.iter().find(|m| m.branch == b);
    on(branch).or_else(|| on("public"))
}

/// The depots to install. An update keeps every depot already installed
/// (its language, 32/64-bit, DLC); the choices apply to new content, which
/// includes DLC bought since, as with Steam.
pub fn pick<'a>(app: &'a AppInfo, want: &Want) -> Vec<Picked<'a>> {
    let was = |d: &Depot| want.installed.contains(&d.id);
    let os_ok = |d: &Depot| d.os_list.is_empty() || d.os_list.iter().any(|o| o == want.os);
    let lang_ok = |d: &Depot, lang: &str| d.language.is_empty() || d.language == lang;
    let dlc_ok = |d: &Depot| match d.dlc_app {
        None => true,
        Some(dlc) => {
            was(d) || (want.dlc && want.owned.contains(&dlc) && !want.disabled_dlc.contains(&dlc))
        }
    };
    let candidates = |lang: &str| -> Vec<&'a Depot> {
        app.depots
            .iter()
            .filter(|d| was(d) || (os_ok(d) && lang_ok(d, lang)))
            .filter(|d| !d.low_violence && dlc_ok(d))
            // An app like the Steamworks redistributables keeps only what games put there.
            .filter(|d| !app.only_shared_depots || was(d))
            .collect()
    };
    let mut out = candidates(want.language);
    // Prefer 64-bit when both exist (never dropping an installed depot).
    if out.iter().any(|d| d.arch == "64") {
        out.retain(|d| d.arch != "32" || was(d));
    }
    // No content in that language: take the English depots too.
    if want.language != "english" && out.iter().all(|d| d.language.is_empty()) {
        let english = candidates("english")
            .into_iter()
            .filter(|d| d.language == "english" && d.arch != "32");
        out.extend(english);
    }
    out.into_iter()
        .filter_map(|depot| {
            Some(Picked {
                depot,
                manifest: manifest_for(depot, want.branch)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn depot(id: u32, os: &str, arch: &str, lang: &str, dlc: Option<u32>) -> Depot {
        Depot {
            id,
            name: String::new(),
            os_list: if os.is_empty() {
                vec![]
            } else {
                vec![os.into()]
            },
            arch: arch.into(),
            language: lang.into(),
            low_violence: false,
            dlc_app: dlc,
            from_app: None,
            shared_install: false,
            max_size: 0,
            manifests: vec![DepotManifest {
                branch: "public".into(),
                gid: u64::from(id) * 10,
                size: 1,
                download: 1,
            }],
        }
    }

    fn app(depots: Vec<Depot>) -> AppInfo {
        AppInfo {
            app_id: 10,
            name: "Game".into(),
            kind: "game".into(),
            os_list: vec![],
            parent: None,
            install_dir: "Game".into(),
            depots,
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

    fn ids(app: &AppInfo, want: &Want) -> Vec<u32> {
        pick(app, want).iter().map(|p| p.depot.id).collect()
    }

    fn game() -> AppInfo {
        // Another app's shared install: no manifest until that app's is filled in.
        let mut shared = depot(17, "", "", "", None);
        shared.from_app = Some(228980);
        shared.shared_install = true;
        shared.manifests.clear();
        let mut low = depot(18, "", "", "", None);
        low.low_violence = true;
        let mut no_manifest = depot(19, "", "", "", None);
        no_manifest.manifests.clear();
        app(vec![
            depot(11, "windows", "64", "", None),
            depot(12, "windows", "32", "", None),
            depot(13, "linux", "", "", None),
            depot(14, "", "", "german", None),
            depot(15, "windows", "", "", Some(99)),
            depot(16, "", "", "english", None),
            shared,
            low,
            no_manifest,
        ])
    }

    #[test]
    fn picks_by_os_arch_and_language() {
        let (owned, none) = (HashSet::new(), HashSet::new());
        let want = Want {
            os: "windows",
            language: "english",
            branch: "public",
            owned: &owned,
            installed: &none,
            dlc: true,
            disabled_dlc: &none,
        };
        assert_eq!(ids(&game(), &want), vec![11, 16]);
        assert_eq!(
            ids(
                &game(),
                &Want {
                    os: "linux",
                    ..want.clone()
                }
            ),
            vec![13, 16]
        );
        assert_eq!(
            ids(
                &game(),
                &Want {
                    language: "german",
                    ..want.clone()
                }
            ),
            vec![11, 14]
        );
        let french = Want {
            language: "french",
            ..want.clone()
        };
        assert_eq!(ids(&game(), &french), vec![11, 16], "English fallback");
    }

    #[test]
    fn owned_dlc_on_installs_and_updates_unless_left_out() {
        let owned: HashSet<u32> = [99].into();
        let none = HashSet::new();
        let want = Want {
            os: "windows",
            language: "english",
            branch: "public",
            owned: &owned,
            installed: &none,
            dlc: true,
            disabled_dlc: &none,
        };
        assert_eq!(ids(&game(), &want), vec![11, 15, 16]);
        assert_eq!(
            ids(
                &game(),
                &Want {
                    dlc: false,
                    ..want.clone()
                }
            ),
            vec![11, 16]
        );
        let base: HashSet<u32> = [11, 16].into();
        let update = Want {
            installed: &base,
            ..want.clone()
        };
        assert_eq!(ids(&game(), &update), vec![11, 15, 16], "DLC bought since");
        let left_out: HashSet<u32> = [99].into();
        let update_without = Want {
            disabled_dlc: &left_out,
            ..update.clone()
        };
        assert_eq!(ids(&game(), &update_without), vec![11, 16], "DLC left out");
        let old: HashSet<u32> = [12, 14, 15].into();
        let keep = Want {
            installed: &old,
            ..want.clone()
        };
        assert_eq!(ids(&game(), &keep), vec![11, 12, 14, 15, 16]);
    }

    #[test]
    fn other_apps_depots_go_by_the_same_rules() {
        let (owned, none) = (HashSet::new(), HashSet::new());
        let want = Want {
            os: "windows",
            language: "english",
            branch: "public",
            owned: &owned,
            installed: &none,
            dlc: true,
            disabled_dlc: &none,
        };
        // Ubisoft Connect (1716750's depot, its manifest in the game's entry), a redistributable
        // with the manifest filled in from 228980, and one for another OS.
        let mut launcher = depot(21, "", "", "", None);
        launcher.from_app = Some(1716750);
        let mut redist = depot(22, "windows", "", "", None);
        (redist.from_app, redist.shared_install) = (Some(228980), true);
        let mut mac = depot(23, "macos", "", "", None);
        (mac.from_app, mac.shared_install) = (Some(228980), true);
        let mut g = game();
        g.depots.extend([launcher, redist, mac]);
        assert_eq!(ids(&g, &want), vec![11, 16, 21, 22]);
    }

    #[test]
    fn a_shared_app_keeps_only_what_is_installed() {
        let (owned, none) = (HashSet::new(), HashSet::new());
        let mut redist = app(vec![
            depot(228987, "windows", "", "", None),
            depot(228988, "windows", "", "", None),
            depot(228989, "windows", "", "", None),
        ]);
        redist.only_shared_depots = true;
        let installed: HashSet<u32> = [228988].into();
        let want = Want {
            os: "windows",
            language: "english",
            branch: "public",
            owned: &owned,
            installed: &installed,
            dlc: true,
            disabled_dlc: &none,
        };
        assert_eq!(
            ids(&redist, &want),
            vec![228988],
            "not every redistributable"
        );
        let nothing = Want {
            installed: &none,
            ..want.clone()
        };
        assert!(ids(&redist, &nothing).is_empty());
    }

    #[test]
    fn branch_manifests_fall_back_to_public() {
        let mut d = depot(11, "", "", "", None);
        d.manifests.push(DepotManifest {
            branch: "beta".into(),
            gid: 7,
            size: 1,
            download: 1,
        });
        assert_eq!(manifest_for(&d, "beta").unwrap().gid, 7);
        assert_eq!(manifest_for(&d, "other").unwrap().gid, 110);
        d.manifests.clear();
        assert!(manifest_for(&d, "public").is_none());
    }

    #[test]
    fn target_os_prefers_requested_then_installed_then_linux() {
        let linux = app(vec![depot(13, "linux", "", "", None)]);
        let windows = app(vec![depot(11, "windows", "", "", None)]);
        assert_eq!(target_os(&linux, None, None), "linux");
        assert_eq!(target_os(&windows, None, None), "windows");
        assert_eq!(target_os(&linux, Some("Windows"), None), "windows");
        assert_eq!(target_os(&linux, Some("windows"), Some("linux")), "windows");
        assert_eq!(target_os(&linux, None, Some("windows")), "windows");
    }
}
