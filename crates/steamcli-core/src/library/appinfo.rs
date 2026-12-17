//! An app's PICS info (the text KeyValues `appinfo` document): name, type,
//! platforms, depots, branches and Steam Cloud rules.
//! Ported from SteamInRust's `client/src/pics.rs`.

use super::art::{self, Art};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppInfo {
    pub app_id: u32,
    pub name: String,
    /// Lower-case `common/type`: game, dlc, application, tool, demo, …
    pub kind: String,
    /// `windows`, `linux`, `macos` (from `common/oslist`).
    pub os_list: Vec<String>,
    /// For DLC and demos: the app they belong to.
    pub parent: Option<u32>,
    /// Folder name under `steamapps/common`.
    pub install_dir: String,
    pub depots: Vec<Depot>,
    /// `public` first, then most recently updated.
    pub branches: Vec<Branch>,
    pub cloud: Option<CloudConfig>,
    /// `config/launch`: how Steam starts the app, in Steam's order.
    pub launch: Vec<LaunchEntry>,
    /// `common/steam_deck_compatibility/configuration/recommended_runtime`: what Valve's Deck test
    /// runs the game with ("native", or a Proton such as "proton-10.0-3RC"); empty when it names none.
    pub deck_runtime: String,
    /// The same from Valve's Steam Frame (arm64) test, `common/steam_frame_compatibility/configuration/
    /// recommended_runtime`; empty for a game the Frame test has not covered.
    pub frame_runtime: String,
    /// `common/steam_frame_compatibility/configuration/tso_enable`: whether Valve's Frame test runs
    /// the game with x86 memory ordering emulated in FEX ("1", "0"); empty when it says nothing.
    pub frame_tso: String,
    /// `extended/app_mappings`: on Valve's compatibility tool lists (apps 891390 and 3043620), the
    /// games Valve itself maps to a tool. Empty for every other app.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tool_mappings: Vec<ToolMapping>,
    /// URLs of the game's library art (portrait, header, hero, logo): app info's, with the store's
    /// over it where steamcli asked the store (see [`art`]).
    pub art: Art,
    /// `depots/onlymountshareddepots`: an app such as the Steamworks Common Redistributables
    /// (228980), whose depots are only installed for the games that use them (`depotfromapp`).
    pub only_shared_depots: bool,
    /// App info names an install script somewhere (a key with `installscript` in its name): what
    /// Steam's client runs on a game's first start, usually from a file in a depot instead.
    pub install_script_keys: bool,
}

/// One entry of a tool list's `extended/app_mappings`: Valve runs `app_id` with `tool` on `platform`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolMapping {
    pub app_id: u32,
    pub tool: String,
    /// Lower case; `linux` when the entry names none.
    pub platform: String,
    /// The entry's `priority`, 0 when it names none.
    pub priority: u32,
}

/// One entry of `config/launch`: what Steam runs, and when it offers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LaunchEntry {
    /// The entry's key ("0", "1", …).
    pub id: String,
    /// Relative to the game's folder, with Windows or Unix separators as
    /// Steam stores them.
    pub executable: String,
    pub arguments: String,
    /// Relative to the game's folder; empty: the executable's own folder.
    pub working_dir: String,
    pub description: String,
    /// Lower-case `type`: `default`, `option1`, `none`, `server`, … (empty
    /// when Steam gives none, which it treats as `default`).
    pub kind: String,
    /// `config/oslist`; empty: every OS.
    pub os_list: Vec<String>,
    /// `config/osarch`: `32`, `64` or empty.
    pub arch: String,
    /// `config/betakey`: only on that branch; empty: every branch.
    pub beta_key: String,
    /// `config/ownsdlc`: only for owners of these DLC.
    pub owns_dlc: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Depot {
    pub id: u32,
    pub name: String,
    /// Empty: every OS.
    pub os_list: Vec<String>,
    /// `32`, `64` or empty.
    pub arch: String,
    /// Empty: every language.
    pub language: String,
    pub low_violence: bool,
    /// Content of this DLC (installed only when it's owned).
    pub dlc_app: Option<u32>,
    /// `depotfromapp`: the content of another app's depot (the Steamworks redistributables,
    /// a publisher's launcher). Its manifests are this entry's when it lists them, else that app's.
    pub from_app: Option<u32>,
    /// `sharedinstall` (with `from_app`): installed once, in that app's own folder, for every game
    /// that uses it, rather than in this game's folder.
    pub shared_install: bool,
    pub max_size: u64,
    pub manifests: Vec<DepotManifest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DepotManifest {
    pub branch: String,
    pub gid: u64,
    /// Bytes on disk once installed (0 when Steam doesn't say).
    pub size: u64,
    /// Bytes to download (0 when Steam doesn't say).
    pub download: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Branch {
    pub name: String,
    pub description: String,
    pub build_id: u64,
    /// Unix time of the last update.
    pub updated: u64,
    pub password_required: bool,
}

/// The `ufs` section: Steam Cloud quota and Auto-Cloud save locations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CloudConfig {
    pub quota: u64,
    pub max_files: u32,
    pub save_files: Vec<SaveRule>,
    pub root_overrides: Vec<RootOverride>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SaveRule {
    /// e.g. `WinMyDocuments`, `LinuxXdgDataHome`, `gameinstall`.
    pub root: String,
    pub path: String,
    pub pattern: String,
    pub recursive: bool,
    /// Lower-case; empty means every platform.
    pub platforms: Vec<String>,
}

/// "On `os`, use `use_instead` (+ `add_path`) instead of `root`".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RootOverride {
    pub root: String,
    pub os: String,
    /// `oscompare` is `!=`: applies on every OS except `os`.
    pub not_os: bool,
    pub use_instead: String,
    pub add_path: String,
    pub transforms: Vec<(String, String)>,
}

/// Parse a PICS app info document (`"appinfo" { … }`).
pub fn parse(app_id: u32, text: &str) -> Option<AppInfo> {
    let kv = vdf::parse(text.trim_end_matches('\0')).ok()?;
    let info = kv.obj("appinfo")?;
    // Tools and server entries can come without one: no name or type then.
    let empty = vdf::Obj::default();
    let common = info.obj("common").unwrap_or(&empty);
    let kind = common.str("type").unwrap_or_default().to_lowercase();
    Some(AppInfo {
        app_id,
        name: common.str("name").unwrap_or("Unknown").to_string(),
        os_list: os_list(info.obj("common"), &kind),
        kind,
        parent: common.u64("parent").map(|p| p as u32).filter(|&p| p != 0),
        install_dir: info
            .obj("config")
            .and_then(|c| c.str("installdir"))
            .unwrap_or_default()
            .to_string(),
        depots: parse_depots(info),
        branches: parse_branches(info),
        cloud: parse_cloud(info),
        launch: parse_launch(info),
        deck_runtime: recommended_runtime(common, "steam_deck_compatibility"),
        frame_runtime: recommended_runtime(common, "steam_frame_compatibility"),
        frame_tso: frame_tso(common),
        tool_mappings: parse_tool_mappings(info),
        art: art::from_app_info(app_id, common),
        only_shared_depots: info
            .obj("depots")
            .and_then(|d| d.str("onlymountshareddepots"))
            == Some("1"),
        install_script_keys: names_install_script(info),
    })
}

/// Why [`parse`] gave up on `text`, for the logs.
pub fn why_unreadable(text: &str) -> String {
    let text = text.trim_end_matches('\0');
    match vdf::parse(text) {
        Err(e) => {
            let at = match e {
                vdf::Error::Unexpected(_, pos) => pos,
                _ => text.len(),
            };
            let from = (0..=at.saturating_sub(40))
                .rev()
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(0);
            let to = ((at + 40).min(text.len())..=text.len())
                .find(|&i| text.is_char_boundary(i))
                .unwrap_or(text.len());
            format!(
                "app info is not valid KeyValues ({e}), near {:?}",
                &text[from..to]
            )
        }
        Ok(_) => "app info has no \"appinfo\" section".into(),
    }
}

/// A game or application from before Steam listed platforms is a Windows
/// one (as Steam takes it); other entries (DLC, music, tools) without a
/// list have no platforms.
fn os_list(common: Option<&vdf::Obj>, kind: &str) -> Vec<String> {
    let Some(common) = common else {
        return Vec::new();
    };
    let listed = split_list(common.str("oslist"));
    if listed.is_empty() && matches!(kind, "game" | "application" | "demo") {
        vec!["windows".to_string()]
    } else {
        listed
    }
}

/// `"windows,linux"` → `["windows", "linux"]` (lower-case, no blanks).
fn split_list(s: Option<&str>) -> Vec<String> {
    s.unwrap_or_default()
        .split(',')
        .map(|p| p.trim().to_lowercase())
        .filter(|p| !p.is_empty())
        .collect()
}

/// Whether any key, at any depth, names an install script.
fn names_install_script(o: &vdf::Obj) -> bool {
    o.iter().any(|(k, v)| {
        k.to_ascii_lowercase().contains("installscript")
            || v.as_obj().is_some_and(names_install_script)
    })
}

fn parse_depots(info: &vdf::Obj) -> Vec<Depot> {
    let Some(depots) = info.obj("depots") else {
        return Vec::new();
    };
    // Non-numeric keys ("branches", "baselanguages", …) aren't depots.
    depots
        .iter()
        .filter_map(|(id, v)| Some(parse_depot(id.parse().ok()?, v.as_obj()?)))
        .collect()
}

fn parse_depot(id: u32, o: &vdf::Obj) -> Depot {
    let config = |k: &str| {
        o.obj("config")
            .and_then(|c| c.str(k))
            .unwrap_or_default()
            .to_string()
    };
    let manifests = o
        .obj("manifests")
        .map(|m| {
            m.iter()
                .filter_map(|(branch, val)| parse_manifest(branch, val))
                .collect()
        })
        .unwrap_or_default();
    Depot {
        id,
        name: o.str("name").unwrap_or_default().to_string(),
        os_list: split_list(Some(&config("oslist"))),
        arch: config("osarch"),
        language: config("language"),
        low_violence: config("lowviolence") == "1",
        dlc_app: o.u64("dlcappid").map(|d| d as u32),
        from_app: o.u64("depotfromapp").map(|a| a as u32).filter(|&a| a != 0),
        // "1"; HLDS (90) has "2" for Half-Life's own depots.
        shared_install: o.u64("depotfromapp").is_some_and(|a| a != 0)
            && o.str("sharedinstall")
                .is_some_and(|v| !v.is_empty() && v != "0"),
        max_size: o.u64("maxsize").unwrap_or(0),
        manifests,
    }
}

/// New format: `{ "gid" "size" "download" }`; old format: a plain gid.
fn parse_manifest(branch: &str, val: &vdf::Value) -> Option<DepotManifest> {
    let (gid, size, download) = match val {
        vdf::Value::Obj(x) => (
            x.u64("gid")?,
            x.u64("size").unwrap_or(0),
            x.u64("download").unwrap_or(0),
        ),
        vdf::Value::Str(s) => (s.parse().ok()?, 0, 0),
    };
    (gid != 0).then(|| DepotManifest {
        branch: branch.to_string(),
        gid,
        size,
        download,
    })
}

fn parse_branches(info: &vdf::Obj) -> Vec<Branch> {
    let Some(branches) = info.path(&["depots", "branches"]) else {
        return Vec::new();
    };
    let mut out: Vec<Branch> = branches
        .iter()
        .filter_map(|(name, v)| {
            let o = v.as_obj()?;
            Some(Branch {
                name: name.to_string(),
                description: o.str("description").unwrap_or_default().to_string(),
                build_id: o.u64("buildid").unwrap_or(0),
                updated: o.u64("timeupdated").unwrap_or(0),
                password_required: o.str("pwdrequired") == Some("1"),
            })
        })
        .collect();
    out.sort_by_key(|b| (b.name != "public", std::cmp::Reverse(b.updated)));
    out
}

fn recommended_runtime(common: &vdf::Obj, test: &str) -> String {
    common
        .path(&[test, "configuration"])
        .and_then(|c| c.str("recommended_runtime"))
        .unwrap_or_default()
        .to_string()
}

fn frame_tso(common: &vdf::Obj) -> String {
    let v = common
        .path(&["steam_frame_compatibility", "configuration"])
        .and_then(|c| c.str("tso_enable"))
        .unwrap_or_default();
    if v == "0" || v == "1" {
        v.to_string()
    } else {
        String::new()
    }
}

fn parse_tool_mappings(info: &vdf::Obj) -> Vec<ToolMapping> {
    let Some(mappings) = info.path(&["extended", "app_mappings"]) else {
        return Vec::new();
    };
    mappings
        .iter()
        .filter_map(|(key, v)| {
            let o = v.as_obj()?;
            let app_id = o.u64("appid").or_else(|| key.parse().ok())? as u32;
            let tool = o.str("tool").unwrap_or_default().to_string();
            (!tool.is_empty()).then(|| ToolMapping {
                app_id,
                tool,
                platform: o.str("platform").unwrap_or("linux").to_lowercase(),
                priority: o.u64("priority").unwrap_or(0) as u32,
            })
        })
        .collect()
}

fn parse_launch(info: &vdf::Obj) -> Vec<LaunchEntry> {
    let Some(launch) = info.path(&["config", "launch"]) else {
        return Vec::new();
    };
    launch
        .iter()
        .filter_map(|(id, v)| {
            let o = v.as_obj()?;
            let config = |k: &str| o.obj("config").and_then(|c| c.str(k)).unwrap_or_default();
            Some(LaunchEntry {
                id: id.to_string(),
                executable: o.str("executable").unwrap_or_default().to_string(),
                arguments: o.str("arguments").unwrap_or_default().to_string(),
                working_dir: o.str("workingdir").unwrap_or_default().to_string(),
                description: o.str("description").unwrap_or_default().to_string(),
                kind: o.str("type").unwrap_or_default().to_lowercase(),
                os_list: split_list(Some(config("oslist"))),
                arch: config("osarch").to_string(),
                beta_key: config("betakey").to_string(),
                owns_dlc: config("ownsdlc")
                    .split(',')
                    .filter_map(|d| d.trim().parse().ok())
                    .collect(),
            })
        })
        .filter(|e| !e.executable.is_empty())
        .collect()
}

fn parse_cloud(info: &vdf::Obj) -> Option<CloudConfig> {
    let ufs = info.obj("ufs")?;
    let quota = ufs.u64("quota").unwrap_or(0);
    let save_files: Vec<SaveRule> = objects(ufs.obj("savefiles")).map(parse_save_rule).collect();
    let root_overrides = objects(ufs.obj("rootoverrides"))
        .filter_map(parse_root_override)
        .collect();
    (quota > 0 || !save_files.is_empty()).then(|| CloudConfig {
        quota,
        max_files: ufs.u64("maxnumfiles").unwrap_or(0) as u32,
        save_files,
        root_overrides,
    })
}

fn parse_save_rule(o: &vdf::Obj) -> SaveRule {
    SaveRule {
        root: o.str("root").unwrap_or_default().to_string(),
        path: o.str("path").unwrap_or_default().to_string(),
        pattern: o.str("pattern").unwrap_or("*").to_string(),
        recursive: o.str("recursive") == Some("1"),
        platforms: o
            .obj("platforms")
            .map(|p| {
                p.iter()
                    .filter_map(|(_, v)| Some(v.as_str()?.to_lowercase()))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn parse_root_override(o: &vdf::Obj) -> Option<RootOverride> {
    let os = match o.str("os")?.to_lowercase().as_str() {
        "macos" | "osx" | "mac" => "macos",
        "linux" => "linux",
        "windows" => "windows",
        _ => return None,
    };
    let transforms = objects(o.obj("pathtransforms"))
        .filter_map(|t| {
            Some((
                t.str("find")?.to_string(),
                t.str("replace").unwrap_or_default().to_string(),
            ))
        })
        .collect();
    Some(RootOverride {
        root: o.str("root")?.to_string(),
        os: os.to_string(),
        not_os: o.str("oscompare") == Some("!="),
        use_instead: o.str("useinstead").unwrap_or_default().to_string(),
        add_path: o.str("addpath").unwrap_or_default().to_string(),
        transforms,
    })
}

/// The object values of a list-like section (`"0" { … } "1" { … }`).
fn objects(section: Option<&vdf::Obj>) -> impl Iterator<Item = &vdf::Obj> {
    section
        .into_iter()
        .flat_map(|s| s.iter().filter_map(|(_, v)| v.as_obj()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explains_unreadable_info() {
        assert!(why_unreadable(r#""appinfo" { "a" "#).contains("not valid KeyValues"));
        assert!(why_unreadable(r#""appinfo" { "a" } }"#).contains("near"));
        assert!(why_unreadable(r#""x" { }"#).contains(r#"no "appinfo""#));
    }

    const TF2: &str = r#""appinfo"
{
    "appid" "440"
    "common" { "name" "Team Fortress 2" "type" "Game" "oslist" "windows, linux,macos" }
    "config"
    {
        "installdir" "Team Fortress 2"
        "launch"
        {
            "0" { "executable" "hl2.exe" "arguments" "-game tf -steam" "description" "Team Fortress 2"
                  "type" "Default" "config" { "oslist" "windows" } }
            "1" { "executable" "hl2.sh" "arguments" "-game tf" "workingdir" "bin"
                  "config" { "oslist" "linux" "osarch" "64" "betakey" "beta" "ownsdlc" "999, 998" } }
            "2" { "description" "no executable: skipped" }
        }
    }
    "depots"
    {
        "441" { "name" "TF2 Content" "maxsize" "1000"
                "manifests" { "public" { "gid" "123" "size" "900" "download" "400" } "beta" "456" } }
        "442" { "config" { "oslist" "linux" "osarch" "64" "language" "german" "lowviolence" "1" }
                "manifests" { "public" "0" } "dlcappid" "999" }
        "228990" { "depotfromapp" "228980" }
        "branches"
        {
            "beta" { "buildid" "20" "timeupdated" "200" "pwdrequired" "1" "description" "Beta" }
            "public" { "buildid" "10" "timeupdated" "100" }
            "old" { "buildid" "5" "timeupdated" "50" }
        }
        "baselanguages" "english"
    }
    "ufs"
    {
        "quota" "100000" "maxnumfiles" "50"
        "savefiles"
        {
            "0" { "root" "gameinstall" "path" "tf/cfg" "pattern" "*.cfg" "recursive" "1" }
            "1" { "root" "LinuxXdgDataHome" "path" "tf2" "platforms" { "1" "Linux" } }
        }
        "rootoverrides"
        {
            "0" { "root" "gameinstall" "os" "MacOS" "oscompare" "=" "useinstead" "MacAppSupport" "addpath" "TF2"
                  "pathtransforms" { "0" { "find" "cfg" "replace" "Config" } } }
            "1" { "root" "WinMyDocuments" "os" "Windows" "oscompare" "!=" "useinstead" "LinuxHome" }
            "2" { "root" "x" "os" "Amiga" }
        }
    }
}
"#;

    #[test]
    fn parses_common_and_config() {
        let app = parse(440, TF2).unwrap();
        assert_eq!(app.name, "Team Fortress 2");
        assert_eq!(app.kind, "game");
        assert_eq!(app.os_list, vec!["windows", "linux", "macos"]);
        let old = r#""appinfo" { "common" { "name" "Counter-Strike" "type" "Game" } }"#;
        assert_eq!(parse(10, old).unwrap().os_list, vec!["windows"]);
        let music = r#""appinfo" { "common" { "name" "OST" "type" "Music" } }"#;
        assert!(parse(12, music).unwrap().os_list.is_empty());
        let tool = parse(11, r#""appinfo" { "config" { "installdir" "T" } }"#).unwrap();
        assert!(tool.os_list.is_empty());
        assert_eq!(app.install_dir, "Team Fortress 2");
        assert_eq!(app.parent, None);
    }

    #[test]
    fn parses_launch_entries() {
        let app = parse(440, TF2).unwrap();
        assert_eq!(
            app.launch.len(),
            2,
            "an entry without an executable is skipped"
        );
        let win = &app.launch[0];
        assert_eq!(
            (
                win.id.as_str(),
                win.executable.as_str(),
                win.arguments.as_str(),
                win.kind.as_str()
            ),
            ("0", "hl2.exe", "-game tf -steam", "default")
        );
        assert_eq!(win.os_list, vec!["windows"]);
        assert!(win.working_dir.is_empty() && win.beta_key.is_empty() && win.owns_dlc.is_empty());
        let linux = &app.launch[1];
        assert_eq!(linux.working_dir, "bin");
        assert_eq!(
            (linux.arch.as_str(), linux.beta_key.as_str()),
            ("64", "beta")
        );
        assert_eq!(linux.owns_dlc, vec![999, 998]);
        assert!(linux.kind.is_empty());
        let none = r#""appinfo" { "config" { "installdir" "T" } }"#;
        assert!(parse(11, none).unwrap().launch.is_empty());
    }

    #[test]
    fn parses_deck_runtime_and_tool_mappings() {
        let game = r#""appinfo" { "common" { "name" "G" "type" "Game"
            "steam_deck_compatibility" { "category" "3"
                "configuration" { "recommended_runtime" "proton-10.0-3RC" } }
            "steam_frame_compatibility" { "category" "3"
                "configuration" { "recommended_runtime" "proton-stable" "tso_enable" "0" } } } }"#;
        let g = parse(70, game).unwrap();
        assert_eq!(g.deck_runtime, "proton-10.0-3RC");
        assert_eq!(g.frame_runtime, "proton-stable");
        assert_eq!(g.frame_tso, "0");
        assert!(parse(440, TF2).unwrap().frame_runtime.is_empty());
        assert!(g.tool_mappings.is_empty());
        assert!(parse(440, TF2).unwrap().deck_runtime.is_empty());
        let list = r#""appinfo" { "appid" "891390" "extended" { "app_mappings" {
            "0" { "appid" "367520" "tool" "proton-stable" "platform" "linux" "priority" "100" }
            "1" { "appid" "620" "tool" "" }
            "2" { "appid" "730" "tool" "proton_experimental" }
            "x" { "tool" "no-id" } } } }"#;
        let l = parse(891390, list).unwrap();
        assert_eq!(
            l.tool_mappings,
            vec![
                ToolMapping {
                    app_id: 367520,
                    tool: "proton-stable".into(),
                    platform: "linux".into(),
                    priority: 100
                },
                ToolMapping {
                    app_id: 730,
                    tool: "proton_experimental".into(),
                    platform: "linux".into(),
                    priority: 0
                },
            ],
            "an entry without a tool or an app id is skipped; no platform means linux"
        );
        let json = serde_json::to_value(&g).unwrap();
        assert!(
            json.get("tool_mappings").is_none(),
            "left out of --json when empty"
        );
        assert_eq!(json["deck_runtime"], "proton-10.0-3RC");
    }

    #[test]
    fn parses_depots_with_both_manifest_formats() {
        let app = parse(440, TF2).unwrap();
        let ids: Vec<u32> = app.depots.iter().map(|d| d.id).collect();
        assert_eq!(ids, vec![441, 442, 228990], "non-numeric keys skipped");
        let content = &app.depots[0];
        assert_eq!(content.name, "TF2 Content");
        assert_eq!(content.max_size, 1000);
        assert_eq!(
            content.manifests,
            vec![
                DepotManifest {
                    branch: "public".into(),
                    gid: 123,
                    size: 900,
                    download: 400
                },
                DepotManifest {
                    branch: "beta".into(),
                    gid: 456,
                    size: 0,
                    download: 0
                },
            ]
        );
        let linux = &app.depots[1];
        assert_eq!(linux.os_list, vec!["linux"]);
        assert_eq!(
            (linux.arch.as_str(), linux.language.as_str()),
            ("64", "german")
        );
        assert!(linux.low_violence);
        assert_eq!(linux.dlc_app, Some(999));
        assert!(linux.manifests.is_empty(), "gid 0 means no manifest");
        assert_eq!(app.depots[2].from_app, Some(228980));
        assert!(!app.depots[2].shared_install);
        assert!(!app.only_shared_depots && !app.install_script_keys);
    }

    /// As Assassin's Creed Mirage (3035570) and the Steamworks Common Redistributables (228980)
    /// have them (anonymous PICS, 2026-12-17): the Ubisoft Connect depot comes from app 1716750
    /// with its manifest in the game's own entry; the VC++ redistributable is a shared install of
    /// 228980, whose manifest only 228980 has.
    #[test]
    fn borrowed_and_shared_depots() {
        let game = r#""appinfo" { "common" { "name" "Assassin's Creed Mirage" "type" "Game" }
            "depots" {
                "228988" { "config" { "oslist" "windows" } "depotfromapp" "228980" "sharedinstall" "1" }
                "3035571" { "config" { "oslist" "windows" "osarch" "64" }
                            "manifests" { "public" { "gid" "7701461256988246108" } } }
                "1716751" { "manifests" { "public" { "gid" "736551797744489506" } }
                            "depotfromapp" "1716750" }
                "1" { "depotfromapp" "70" "sharedinstall" "2" }
            } }"#;
        let app = parse(3035570, game).unwrap();
        let d = |id: u32| app.depots.iter().find(|d| d.id == id).unwrap();
        assert_eq!(
            (d(228988).from_app, d(228988).shared_install),
            (Some(228980), true)
        );
        assert!(d(228988).manifests.is_empty());
        assert_eq!(
            (d(1716751).from_app, d(1716751).shared_install),
            (Some(1716750), false)
        );
        assert_eq!(d(1716751).manifests[0].gid, 736551797744489506);
        assert_eq!(
            (d(3035571).from_app, d(3035571).shared_install),
            (None, false)
        );
        assert!(d(1).shared_install, "HLDS' \"2\"");
        assert!(!app.only_shared_depots);

        let redist = r#""appinfo" { "common" { "name" "Steamworks Common Redistributables" "type" "Tool" }
            "config" { "installdir" "Steamworks Shared" "requiredefaultinstallfolder" "1" }
            "depots" { "onlymountshareddepots" "1"
                "228988" { "config" { "oslist" "windows" }
                           "manifests" { "public" { "gid" "6645201662696499616" "size" "29212173" } } } } }"#;
        let redist = parse(228980, redist).unwrap();
        assert!(redist.only_shared_depots);
        assert_eq!(redist.install_dir, "Steamworks Shared");
        assert_eq!(redist.depots[0].manifests[0].size, 29212173);

        let scripted =
            r#""appinfo" { "common" { "name" "x" } "config" { "x" { "InstallScript" "a.vdf" } } }"#;
        assert!(parse(1, scripted).unwrap().install_script_keys);
    }

    #[test]
    fn branches_put_public_first_then_newest() {
        let mut branches = parse(440, TF2).unwrap().branches;
        let names: Vec<&str> = branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, vec!["public", "beta", "old"]);
        let beta = branches.remove(1);
        assert!(beta.password_required);
        assert_eq!((beta.build_id, beta.description.as_str()), (20, "Beta"));
    }

    #[test]
    fn parses_cloud_rules_for_every_platform() {
        let cloud = parse(440, TF2).unwrap().cloud.unwrap();
        assert_eq!((cloud.quota, cloud.max_files), (100000, 50));
        assert_eq!(cloud.save_files.len(), 2);
        assert!(cloud.save_files[0].recursive);
        assert_eq!(cloud.save_files[0].pattern, "*.cfg");
        assert_eq!(cloud.save_files[1].platforms, vec!["linux"]);
        assert_eq!(cloud.save_files[1].pattern, "*", "default pattern");
        assert_eq!(cloud.root_overrides.len(), 2, "unknown OS skipped");
        let mac = &cloud.root_overrides[0];
        assert_eq!((mac.os.as_str(), mac.not_os), ("macos", false));
        assert_eq!(
            mac.transforms,
            vec![("cfg".to_string(), "Config".to_string())]
        );
        assert!(cloud.root_overrides[1].not_os);
    }

    #[test]
    fn minimal_and_broken_documents() {
        let dlc = r#""appinfo" { "common" { "name" "Pack" "type" "DLC" "parent" "440" } }"#;
        let app = parse(1, dlc).unwrap();
        assert_eq!((app.kind.as_str(), app.parent), ("dlc", Some(440)));
        assert!(app.depots.is_empty() && app.branches.is_empty() && app.cloud.is_none());
        let tool = parse(5, r#""appinfo" { "config" { "installdir" "srv" } }"#).unwrap();
        assert_eq!((tool.name.as_str(), tool.kind.as_str()), ("Unknown", ""));
        assert_eq!(tool.install_dir, "srv");
        assert!(parse(1, "\"x\" { }").is_none(), "not app info");
        assert!(parse(1, "not vdf {").is_none());
        let no_cloud = r#""appinfo" { "common" { "name" "x" } "ufs" { "quota" "0" } }"#;
        assert!(parse(1, no_cloud).unwrap().cloud.is_none());
    }
}
