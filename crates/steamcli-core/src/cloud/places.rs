//! Where Cloud files live on this computer, as Steam on Linux puts them:
//! API files in `userdata/<account>/<app>/remote`, `GameInstall` in the
//! game's folder, Linux roots in the XDG folders (for a Linux version),
//! Windows roots in the game's Proton prefix (for a Windows version). An
//! app's root overrides move roots for an OS (e.g. `WinMyDocuments` to
//! `LinuxXdgDataHome/Game/` on Linux); names in the Cloud keep the
//! original root, so saves follow the player across platforms.

use super::local::{PART, Target};
use super::names::{self, Root};
use crate::library::appinfo::{RootOverride, SaveRule};
use crate::{Error, Result};
use std::path::{Path, PathBuf};

/// Folders deeper than this aren't scanned.
const MAX_DEPTH: usize = 32;
/// A scan stops after this many files.
const MAX_FILES: usize = 10_000;

/// The user's folders the Linux roots map to.
#[derive(Debug, Clone)]
pub struct HomeDirs {
    pub home: PathBuf,
    pub data: PathBuf,
    pub config: PathBuf,
}

impl HomeDirs {
    /// `$HOME`, `$XDG_DATA_HOME` and `$XDG_CONFIG_HOME` (with the XDG
    /// defaults for unset or relative values).
    pub fn from_env() -> Result<HomeDirs> {
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .ok_or(Error::NoHome)?;
        let xdg = |var: &str, default: &str| {
            std::env::var_os(var)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .unwrap_or_else(|| home.join(default))
        };
        Ok(HomeDirs {
            data: xdg("XDG_DATA_HOME", ".local/share"),
            config: xdg("XDG_CONFIG_HOME", ".config"),
            home,
        })
    }
}

/// Where one app's Cloud files go.
#[derive(Debug, Clone)]
pub struct Places {
    /// The version played: `linux` or `windows` (Proton).
    pub os: String,
    pub install_dir: Option<PathBuf>,
    /// `userdata/<account>/<app>/remote`.
    pub api_dir: PathBuf,
    pub home: HomeDirs,
    /// The Windows user folder in the Proton prefix
    /// (`pfx/drive_c/users/steamuser`), once there is one.
    pub windows_user: Option<PathBuf>,
    pub overrides: Vec<RootOverride>,
    pub steam_id: u64,
}

/// A root's folder, and the path changes its override asks for.
struct Place<'a> {
    dir: PathBuf,
    transforms: &'a [(String, String)],
}

impl Places {
    /// The local file for a Cloud name; `Err` says why it has none here.
    pub fn target(&self, name: &str) -> std::result::Result<Target, String> {
        if name.ends_with(PART) {
            return Err(format!("names ending in {PART} are steamcli's own"));
        }
        let n = names::split(name)?;
        let place = match n.root {
            None => Place {
                dir: self.api_dir.clone(),
                transforms: &[],
            },
            Some(root) => self.place(root)?,
        };
        let path = transform(n.path, place.transforms);
        Ok(Target {
            rel: names::safe_relative(&path)?,
            base: place.dir,
        })
    }

    /// Cloud names of the files here: everything under the API folder,
    /// and what the app's save rules match.
    pub fn scan(&self, rules: &[SaveRule]) -> Vec<String> {
        let mut found: Vec<String> = walk(&self.api_dir, true);
        for rule in rules.iter().filter(|r| self.applies(r)) {
            found.extend(self.scan_rule(rule));
        }
        if found.len() >= MAX_FILES {
            tracing::warn!(
                code = "cloud_scan_truncated",
                "more than {MAX_FILES} files match the app's save rules; only the first are synced"
            );
        }
        found.sort();
        found.dedup();
        found
    }

    fn scan_rule(&self, rule: &SaveRule) -> Vec<String> {
        let Some(root) = Root::parse(&rule.root) else {
            return Vec::new();
        };
        let Ok(place) = self.place(root) else {
            return Vec::new();
        };
        let rule_path = self.substitute(&rule.path);
        let dir = match transform(&rule_path, place.transforms).trim_matches('/') {
            "" => place.dir,
            sub => match names::safe_relative(sub) {
                Ok(rel) => place.dir.join(rel),
                Err(_) => return Vec::new(),
            },
        };
        walk(&dir, rule.recursive)
            .into_iter()
            .filter(|rel| glob(&rule.pattern, rel.rsplit('/').next().unwrap_or(rel)))
            .map(|rel| names::join(Some(root), &names::under(&rule_path, &rel)))
            .collect()
    }

    /// A rule for every platform, or for the version played.
    fn applies(&self, rule: &SaveRule) -> bool {
        rule.platforms.is_empty() || rule.platforms.iter().any(|p| p == "all" || *p == self.os)
    }

    fn place(&self, root: Root) -> std::result::Result<Place<'_>, String> {
        let over = self
            .overrides
            .iter()
            .find(|o| Root::parse(&o.root) == Some(root) && (o.os == self.os) != o.not_os);
        let Some(o) = over else {
            return Ok(Place {
                dir: self.base(root)?,
                transforms: &[],
            });
        };
        let instead = Root::parse(&o.use_instead)
            .ok_or_else(|| format!("unknown location {}", o.use_instead))?;
        let base = self.base(instead)?;
        let dir = match o.add_path.trim_matches('/') {
            "" => base,
            add => base.join(names::safe_relative(add)?),
        };
        Ok(Place {
            dir,
            transforms: &o.transforms,
        })
    }

    /// A root's own folder, for the version played.
    fn base(&self, root: Root) -> std::result::Result<PathBuf, String> {
        let linux = self.os == "linux";
        let h = &self.home;
        let win = |sub: &str| {
            self.windows_user
                .as_ref()
                .map(|u| u.join(sub))
                .ok_or_else(|| {
                    "no Proton prefix yet: run the game once, or give --prefix".to_string()
                })
        };
        match root {
            Root::GameInstall => self
                .install_dir
                .clone()
                .ok_or_else(|| "the game isn't installed in this library".into()),
            Root::LinuxHome if linux => Ok(h.home.clone()),
            Root::LinuxXdgDataHome if linux => Ok(h.data.clone()),
            Root::LinuxXdgConfigHome if linux => Ok(h.config.clone()),
            Root::WinMyDocuments if !linux => win("Documents"),
            Root::WinAppDataLocal if !linux => win("AppData/Local"),
            Root::WinAppDataLocalLow if !linux => win("AppData/LocalLow"),
            Root::WinAppDataRoaming if !linux => win("AppData/Roaming"),
            Root::WinSavedGames if !linux => win("Saved Games"),
            other => Err(format!(
                "%{}% isn't used by the {} version",
                other.token(),
                self.os
            )),
        }
    }

    /// Save rule paths may hold the player's IDs.
    fn substitute(&self, path: &str) -> String {
        let account = self.steam_id & 0xffff_ffff;
        path.replace("{64BitSteamID}", &self.steam_id.to_string())
            .replace("{Steam3AccountID}", &account.to_string())
    }
}

fn transform(path: &str, transforms: &[(String, String)]) -> String {
    transforms
        .iter()
        .filter(|(find, _)| !find.is_empty())
        .fold(path.to_string(), |p, (find, replace)| {
            p.replace(find, replace)
        })
}

/// Files under `dir` (`/`-separated, relative); symlinks are not followed
/// and unfinished downloads are left out.
fn walk(dir: &Path, recursive: bool) -> Vec<String> {
    let mut out = Vec::new();
    walk_into(dir, "", recursive, 0, &mut out);
    out
}

fn walk_into(dir: &Path, prefix: &str, recursive: bool, depth: usize, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_FILES {
            return;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        let rel = names::under(prefix, &name);
        if kind.is_file() && !name.ends_with(PART) {
            out.push(rel);
        } else if kind.is_dir() && recursive && depth < MAX_DEPTH {
            walk_into(&entry.path(), &rel, true, depth + 1, out);
        }
    }
}

/// `*` and `?` wildcards, ignoring case (save rules come from Windows).
fn glob(pattern: &str, name: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let n: Vec<char> = name.to_lowercase().chars().collect();
    let (mut pi, mut ni) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ni));
                pi += 1;
            }
            Some(&c) if c == '?' || c == n[ni] => {
                pi += 1;
                ni += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    pi = sp + 1;
                    ni = sn + 1;
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Places {
        fn local_path(&self, name: &str) -> std::result::Result<PathBuf, String> {
            self.target(name).map(|t| t.path())
        }
    }

    fn places(root: &Path, os: &str) -> Places {
        Places {
            os: os.into(),
            install_dir: Some(root.join("game")),
            api_dir: root.join("remote"),
            home: HomeDirs {
                home: root.join("home"),
                data: root.join("data"),
                config: root.join("config"),
            },
            windows_user: Some(root.join("pfx/users/steamuser")),
            overrides: vec![RootOverride {
                root: "WinMyDocuments".into(),
                os: "linux".into(),
                not_os: false,
                use_instead: "LinuxXdgDataHome".into(),
                add_path: "Tiny/".into(),
                transforms: vec![("Saves".into(), "saves".into())],
            }],
            steam_id: 76561197960287930,
        }
    }

    fn rule(root: &str, path: &str, pattern: &str, recursive: bool) -> SaveRule {
        SaveRule {
            root: root.into(),
            path: path.into(),
            pattern: pattern.into(),
            recursive,
            platforms: Vec::new(),
        }
    }

    #[test]
    fn places_each_root() {
        let p = places(Path::new("/r"), "linux");
        let at = |n: &str| p.local_path(n);
        assert_eq!(at("a/b.dat").unwrap(), Path::new("/r/remote/a/b.dat"));
        assert_eq!(
            at("%GameInstall%s/1.sav").unwrap(),
            Path::new("/r/game/s/1.sav")
        );
        assert_eq!(
            at("%LinuxXdgConfigHome%x").unwrap(),
            Path::new("/r/config/x")
        );
        // The override, with its path transform.
        assert_eq!(
            at("%WinMyDocuments%Saves/1").unwrap(),
            Path::new("/r/data/Tiny/saves/1")
        );
        assert!(
            at("%WinAppDataLocal%x")
                .unwrap_err()
                .contains("linux version")
        );
        assert!(at("%MacHome%x").is_err());
        assert!(at("%GameInstall%../../etc/passwd").is_err());
        assert!(at("x.sav.steamcli-part").is_err());
        let w = places(Path::new("/r"), "windows");
        assert_eq!(
            w.local_path("%WinMyDocuments%Saves/1").unwrap(),
            Path::new("/r/pfx/users/steamuser/Documents/Saves/1")
        );
        assert!(w.local_path("%LinuxHome%x").is_err());
    }

    #[test]
    fn windows_roots_need_a_prefix() {
        let mut w = places(Path::new("/r"), "windows");
        w.windows_user = None;
        let e = w.local_path("%WinSavedGames%x").unwrap_err();
        assert!(e.contains("--prefix"), "{e}");
    }

    #[test]
    fn scans_by_rules() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let files = [
            "remote/api.dat",
            "remote/sub/deep.dat",
            "game/saves/1.SAV",
            "game/saves/notes.txt",
            "game/saves/old/2.sav",
            "data/Tiny/saves/76561197960287930/p.cfg",
            "remote/x.dat.steamcli-part",
        ];
        for f in files {
            std::fs::create_dir_all(root.join(f).parent().unwrap()).unwrap();
            std::fs::write(root.join(f), f).unwrap();
        }
        let p = places(root, "linux");
        let rules = [
            rule("gameinstall", "saves", "*.sav", false),
            rule("WinMyDocuments", "Saves/{64BitSteamID}/", "*", true),
            SaveRule {
                platforms: vec!["windows".into()],
                ..rule("gameinstall", "", "*", true)
            },
        ];
        assert_eq!(
            p.scan(&rules),
            [
                "%GameInstall%saves/1.SAV",
                "%WinMyDocuments%Saves/76561197960287930/p.cfg",
                "api.dat",
                "sub/deep.dat",
            ]
        );
        // Every scanned name leads back to its file.
        for name in p.scan(&rules) {
            assert!(p.local_path(&name).unwrap().is_file(), "{name}");
        }
    }

    #[test]
    fn wildcards() {
        assert!(glob("*", "anything"));
        assert!(glob("*.sav", "Slot1.SAV"));
        assert!(glob("slot?.sav", "slot2.sav"));
        assert!(glob("a*b*c", "aXXbYc"));
        assert!(!glob("*.sav", "slot.savx"));
        assert!(!glob("slot?.sav", "slot.sav"));
    }

    #[test]
    fn home_dirs_from_env() {
        // Only reads the environment; HOME is set in test runs.
        if let Ok(h) = HomeDirs::from_env() {
            assert!(h.data.is_absolute() && h.config.is_absolute());
        }
    }
}
