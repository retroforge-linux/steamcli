//! Steam's install records, `steamapps/appmanifest_<appid>.acf`: what is
//! installed where, so steamcli and Steam agree about a library.

use serde::Serialize;
use std::path::Path;
use vdf::{Obj, Value};

/// `StateFlags` bits, as Steam writes them.
const UPDATE_REQUIRED: u64 = 2;
const FULLY_INSTALLED: u64 = 4;
const UPDATE_STARTED: u64 = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InstalledDepot {
    pub depot: u32,
    pub manifest: u64,
    pub size: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dlc_app: Option<u32>,
}

/// The parts of an app manifest steamcli uses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppState {
    pub app_id: u32,
    pub name: String,
    /// Folder under `steamapps/common`.
    pub install_dir: String,
    pub build_id: u64,
    pub size_on_disk: u64,
    pub last_updated: u64,
    pub depots: Vec<InstalledDepot>,
    /// `public` unless a beta is installed.
    pub branch: String,
    pub language: String,
    /// The version installed: `linux`, or `windows` for a game run with
    /// Proton (Steam's `platform_override_source`).
    pub os: String,
    /// False while an install or update is under way or was interrupted:
    /// the files may not match `depots` yet.
    pub complete: bool,
    /// DLC left out (Steam's `UserConfig/DisabledDLC`): updates don't add
    /// them, and the game is told they aren't installed.
    pub disabled_dlc: Vec<u32>,
    /// Steam's `SharedDepots`: other apps' depots this game uses, installed once in that app's
    /// folder and listed in that app's own record (`depotfromapp` with `sharedinstall`): (depot,
    /// app), by depot.
    pub shared_depots: Vec<(u32, u32)>,
    /// Steam's `InstallScripts`: the install script of each installed depot that has one (a file
    /// its manifest flags as one, `installscript.vdf`), by depot, as a path under the app's folder
    /// with `\` separators as Steam writes it. A launch without Steam's client runs them from here.
    pub install_scripts: Vec<(u32, String)>,
}

/// Read an app manifest. `Ok(None)` when there is none; an error when
/// there is one that can't be read.
pub fn read(path: &Path) -> std::io::Result<Option<AppState>> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    parse(&text).map(Some).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "not a valid app manifest (remove it to start over)",
        )
    })
}

/// The account a record names (`LastOwner`), 0 when it can't be read.
pub fn last_owner(path: &Path) -> u64 {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| vdf::parse(&t).ok())
        .and_then(|d| d.obj("AppState")?.u64("LastOwner"))
        .unwrap_or(0)
}

/// `None` if it isn't an app manifest.
pub fn parse(text: &str) -> Option<AppState> {
    let doc = vdf::parse(text).ok()?;
    let s = doc.obj("AppState")?;
    let user = s.obj("UserConfig");
    let user_str = |k: &str| user.and_then(|u| u.str(k)).filter(|v| !v.is_empty());
    let flags = s.u64("StateFlags").unwrap_or(FULLY_INSTALLED);
    Some(AppState {
        app_id: u32::try_from(s.u64("appid")?).ok()?,
        name: s.str("name").unwrap_or_default().to_string(),
        install_dir: s.str("installdir")?.to_string(),
        build_id: s.u64("buildid").unwrap_or(0),
        size_on_disk: s.u64("SizeOnDisk").unwrap_or(0),
        last_updated: s.u64("LastUpdated").unwrap_or(0),
        depots: parse_depots(s.obj("InstalledDepots")),
        branch: user_str("BetaKey").unwrap_or("public").to_string(),
        language: user_str("language").unwrap_or("english").to_string(),
        os: user_str("platform_override_source")
            .unwrap_or("linux")
            .to_lowercase(),
        complete: flags & FULLY_INSTALLED != 0 && flags & UPDATE_STARTED == 0,
        disabled_dlc: user_str("DisabledDLC").map(app_list).unwrap_or_default(),
        shared_depots: parse_shared(s.obj("SharedDepots")),
        install_scripts: parse_scripts(s.obj("InstallScripts")),
    })
}

fn parse_scripts(section: Option<&Obj>) -> Vec<(u32, String)> {
    let mut scripts: Vec<(u32, String)> = section
        .into_iter()
        .flat_map(|o| o.iter())
        .filter_map(|(depot, path)| Some((depot.parse().ok()?, path.as_str()?.to_string())))
        .collect();
    scripts.sort_unstable();
    scripts
}

fn parse_shared(section: Option<&Obj>) -> Vec<(u32, u32)> {
    let mut shared: Vec<(u32, u32)> = section
        .into_iter()
        .flat_map(|o| o.iter())
        .filter_map(|(depot, app)| Some((depot.parse().ok()?, app.as_str()?.parse().ok()?)))
        .collect();
    shared.sort_unstable();
    shared
}

/// Steam's comma-separated app list, sorted.
fn app_list(s: &str) -> Vec<u32> {
    let mut ids: Vec<u32> = s.split(',').filter_map(|a| a.trim().parse().ok()).collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn parse_depots(section: Option<&Obj>) -> Vec<InstalledDepot> {
    let Some(section) = section else {
        return Vec::new();
    };
    section
        .iter()
        .filter_map(|(id, v)| {
            let o = v.as_obj()?;
            Some(InstalledDepot {
                depot: id.parse().ok()?,
                manifest: o.u64("manifest")?,
                size: o.u64("size").unwrap_or(0),
                dlc_app: o.u64("dlcappid").map(|a| a as u32),
            })
        })
        .collect()
}

/// Write `state` to `path`, keeping whatever else
/// an existing manifest there holds (Steam's own keys). Atomic: a temp file
/// renamed over the old one.
pub fn write(path: &Path, state: &AppState, owner: u64) -> std::io::Result<()> {
    let old = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| vdf::parse(&t).ok())
        .and_then(|d| d.obj("AppState").cloned())
        .unwrap_or_default();
    let doc = Obj::default().with_obj("AppState", merge(old, state, owner));
    let tmp = path.with_extension("acf.tmp");
    std::fs::write(&tmp, vdf::write(&doc))?;
    std::fs::rename(&tmp, path)
}

fn merge(old: Obj, state: &AppState, owner: u64) -> Obj {
    let text = |s: String| Value::Str(s);
    let user = user_config(old.obj("UserConfig").cloned().unwrap_or_default(), state);
    let mounted = user_config(old.obj("MountedConfig").cloned().unwrap_or_default(), state);
    old.set("appid", text(state.app_id.to_string()))
        .set("universe", text("1".into()))
        .set("name", text(state.name.clone()))
        .set("StateFlags", text(state_flags(state).to_string()))
        .set("installdir", text(state.install_dir.clone()))
        .set("LastUpdated", text(state.last_updated.to_string()))
        .set("SizeOnDisk", text(state.size_on_disk.to_string()))
        .set("buildid", text(state.build_id.to_string()))
        .set("LastOwner", text(owner.to_string()))
        .set("InstalledDepots", Value::Obj(depots_obj(&state.depots)))
        .set_or_drop("SharedDepots", shared_obj(&state.shared_depots))
        .set_or_drop("InstallScripts", scripts_obj(&state.install_scripts))
        .set("UserConfig", Value::Obj(user))
        .set("MountedConfig", Value::Obj(mounted))
}

/// `"<depot>" "<path>"`, as Steam writes `InstallScripts`; `None` without any.
fn scripts_obj(scripts: &[(u32, String)]) -> Option<Obj> {
    (!scripts.is_empty()).then(|| {
        scripts.iter().fold(Obj::default(), |o, (depot, path)| {
            o.with(&depot.to_string(), path.clone())
        })
    })
}

/// `"<depot>" "<app>"`, as Steam writes `SharedDepots`; `None` without any.
fn shared_obj(shared: &[(u32, u32)]) -> Option<Obj> {
    (!shared.is_empty()).then(|| {
        shared.iter().fold(Obj::default(), |o, (depot, app)| {
            o.with(&depot.to_string(), app.to_string())
        })
    })
}

trait SetOrDrop {
    fn set_or_drop(self, key: &str, value: Option<Obj>) -> Self;
}

impl SetOrDrop for Obj {
    fn set_or_drop(self, key: &str, value: Option<Obj>) -> Self {
        match value {
            Some(v) => self.set(key, Value::Obj(v)),
            None => self.without(key),
        }
    }
}

/// Installed; an update under way (with the old version on disk); or a
/// first install under way.
fn state_flags(state: &AppState) -> u64 {
    match (state.complete, state.depots.is_empty()) {
        (true, _) => FULLY_INSTALLED,
        (false, false) => FULLY_INSTALLED | UPDATE_REQUIRED | UPDATE_STARTED,
        (false, true) => UPDATE_REQUIRED | UPDATE_STARTED,
    }
}

fn depots_obj(depots: &[InstalledDepot]) -> Obj {
    depots.iter().fold(Obj::default(), |o, d| {
        let entry = Obj::default()
            .with("manifest", d.manifest.to_string())
            .with("size", d.size.to_string());
        let entry = match d.dlc_app {
            Some(dlc) => entry.with("dlcappid", dlc.to_string()),
            None => entry,
        };
        o.with_obj(&d.depot.to_string(), entry)
    })
}

/// Language, beta, DLC left out and (for a Windows version on Linux)
/// Proton's override.
fn user_config(old: Obj, state: &AppState) -> Obj {
    let o = old.set("language", Value::Str(state.language.clone()));
    let o = if state.disabled_dlc.is_empty() {
        o.without("DisabledDLC")
    } else {
        let list: Vec<String> = state.disabled_dlc.iter().map(u32::to_string).collect();
        o.set("DisabledDLC", Value::Str(list.join(",")))
    };
    let o = if state.branch == "public" {
        o.without("BetaKey")
    } else {
        o.set("BetaKey", Value::Str(state.branch.clone()))
    };
    if state.os == "linux" {
        o.without("platform_override_source")
            .without("platform_override_dest")
    } else {
        o.set("platform_override_source", Value::Str(state.os.clone()))
            .set("platform_override_dest", Value::Str("linux".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> AppState {
        AppState {
            app_id: 440,
            name: "Team Fortress 2".into(),
            install_dir: "Team Fortress 2".into(),
            build_id: 100,
            size_on_disk: 3000,
            last_updated: 1_700_000_000,
            depots: vec![
                InstalledDepot {
                    depot: 441,
                    manifest: 11,
                    size: 2000,
                    dlc_app: None,
                },
                InstalledDepot {
                    depot: 442,
                    manifest: 12,
                    size: 1000,
                    dlc_app: Some(999),
                },
            ],
            branch: "beta".into(),
            language: "german".into(),
            os: "windows".into(),
            complete: true,
            disabled_dlc: vec![998, 1001],
            shared_depots: vec![(228988, 228980), (228989, 228980)],
            install_scripts: vec![(
                228988,
                r"_CommonRedist\DirectX\Jun2010\installscript.vdf".into(),
            )],
        }
    }

    #[test]
    fn round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appmanifest_440.acf");

        write(&path, &state(), 7656).unwrap();

        assert_eq!(read(&path).unwrap(), Some(state()));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"StateFlags\"\t\t\"4\""));
        assert!(text.contains("\"LastOwner\"\t\t\"7656\""));
        assert!(text.contains("\"platform_override_dest\"\t\t\"linux\""));
        assert!(text.contains("\"DisabledDLC\"\t\t\"998,1001\""));
        // As Steam writes it (Dota 2's record): depot, then the app it comes from.
        let doc = vdf::parse(&text).unwrap();
        let shared = doc.path(&["AppState", "SharedDepots"]).unwrap();
        assert_eq!(shared.str("228988"), Some("228980"));
        // Steam's escapes: one backslash in the path is two in the file.
        assert!(
            text.contains(
                "\"228988\"\t\t\"_CommonRedist\\\\DirectX\\\\Jun2010\\\\installscript.vdf\""
            ),
            "{text}"
        );
        // None left: the section goes.
        let none = AppState {
            shared_depots: vec![],
            install_scripts: vec![],
            ..state()
        };
        write(&path, &none, 7656).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("SharedDepots"), "{text}");
        assert!(!text.contains("InstallScripts"), "{text}");
    }

    #[test]
    fn keeps_steams_other_keys_and_drops_stale_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appmanifest_440.acf");
        std::fs::write(
            &path,
            r#""AppState" { "appid" "440" "AutoUpdateBehavior" "1" "installdir" "TF2"
               "UserConfig" { "BetaKey" "old" "platform_override_source" "windows" "x" "y" }
               "InstalledDepots" { "1" { "manifest" "5" } } }"#,
        )
        .unwrap();
        let public_linux = AppState {
            branch: "public".into(),
            os: "linux".into(),
            ..state()
        };

        write(&path, &public_linux, 1).unwrap();

        let back = read(&path).unwrap().unwrap();
        assert_eq!(back, public_linux);
        let doc = vdf::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let s = doc.obj("AppState").unwrap();
        assert_eq!(s.str("AutoUpdateBehavior"), Some("1"));
        assert_eq!(s.obj("UserConfig").unwrap().str("x"), Some("y"));
        assert!(s.obj("UserConfig").unwrap().str("BetaKey").is_none());
        assert!(s.path(&["InstalledDepots", "1"]).is_none(), "replaced");
    }

    #[test]
    fn reads_steams_defaults_and_rejects_others() {
        let minimal = r#""AppState" { "appid" "10" "installdir" "CS" }"#;
        let s = parse(minimal).unwrap();
        assert_eq!(
            (s.branch.as_str(), s.language.as_str(), s.os.as_str()),
            ("public", "english", "linux")
        );
        assert!(s.depots.is_empty());
        assert!(
            parse(r#""AppState" { "appid" "10" }"#).is_none(),
            "no folder"
        );
        assert!(parse("\"libraryfolders\" { }").is_none());
        assert!(
            parse(r#""AppState" { "appid" "4294967296" "installdir" "X" }"#).is_none(),
            "app id out of range"
        );
        assert_eq!(read(Path::new("/nonexistent/x.acf")).unwrap(), None);
        let dir = tempfile::tempdir().unwrap();
        let junk = dir.path().join("appmanifest_1.acf");
        std::fs::write(&junk, "junk").unwrap();
        assert_eq!(
            read(&junk).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn unfinished_installs_are_flagged() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("appmanifest_440.acf");
        let flags = |state: &AppState| {
            write(&path, state, 1).unwrap();
            let doc = vdf::parse(&std::fs::read_to_string(&path).unwrap()).unwrap();
            doc.obj("AppState").unwrap().u64("StateFlags").unwrap()
        };
        let updating = AppState {
            complete: false,
            ..state()
        };
        let first = AppState {
            depots: vec![],
            ..updating.clone()
        };

        assert_eq!(flags(&state()), 4);
        assert_eq!(flags(&updating), 1030);
        assert_eq!(read(&path).unwrap(), Some(updating));
        assert_eq!(flags(&first), 1026);
        assert!(!read(&path).unwrap().unwrap().complete);
        let steam_update_pending =
            r#""AppState" { "appid" "1" "installdir" "X" "StateFlags" "6" }"#;
        assert!(
            parse(steam_update_pending).unwrap().complete,
            "files still match"
        );
    }
}
