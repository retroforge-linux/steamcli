//! Steam Cloud file names. Auto-Cloud files are named `%Root%path`, the
//! root being where the game keeps them (`%GameInstall%saves/1.sav`,
//! `%WinMyDocuments%My Games/X/save`); files a game writes through
//! Steam's API have plain names (`save.dat`).

use std::path::PathBuf;

/// The places Auto-Cloud files are relative to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Root {
    GameInstall,
    WinMyDocuments,
    WinAppDataLocal,
    WinAppDataLocalLow,
    WinAppDataRoaming,
    WinSavedGames,
    LinuxHome,
    LinuxXdgDataHome,
    LinuxXdgConfigHome,
    MacHome,
    MacAppSupport,
    MacDocuments,
    SteamCloudDocuments,
}

/// Each root and its token, as written in Cloud names.
const ROOTS: &[(Root, &str)] = &[
    (Root::GameInstall, "GameInstall"),
    (Root::WinMyDocuments, "WinMyDocuments"),
    (Root::WinAppDataLocal, "WinAppDataLocal"),
    (Root::WinAppDataLocalLow, "WinAppDataLocalLow"),
    (Root::WinAppDataRoaming, "WinAppDataRoaming"),
    (Root::WinSavedGames, "WinSavedGames"),
    (Root::LinuxHome, "LinuxHome"),
    (Root::LinuxXdgDataHome, "LinuxXdgDataHome"),
    (Root::LinuxXdgConfigHome, "LinuxXdgConfigHome"),
    (Root::MacHome, "MacHome"),
    (Root::MacAppSupport, "MacAppSupport"),
    (Root::MacDocuments, "MacDocuments"),
    (Root::SteamCloudDocuments, "SteamCloudDocuments"),
];

impl Root {
    /// From a token in any case (app info says `gameinstall`).
    pub fn parse(token: &str) -> Option<Root> {
        ROOTS
            .iter()
            .find(|(_, t)| t.eq_ignore_ascii_case(token))
            .map(|(r, _)| *r)
    }

    pub fn token(self) -> &'static str {
        ROOTS
            .iter()
            .find(|(r, _)| *r == self)
            .map_or("", |(_, t)| t)
    }
}

/// A Cloud name split into its root (none for API files) and the path
/// under it.
#[derive(Debug, PartialEq, Eq)]
pub struct Name<'a> {
    pub root: Option<Root>,
    pub path: &'a str,
}

/// Split a Cloud name; `Err` says why it can't be placed here.
pub fn split(name: &str) -> Result<Name<'_>, String> {
    let Some(rest) = name.strip_prefix('%') else {
        return Ok(Name {
            root: None,
            path: name,
        });
    };
    let (token, path) = rest
        .split_once('%')
        .ok_or_else(|| format!("unreadable name {name:?}"))?;
    let root = Root::parse(token).ok_or_else(|| format!("unknown location %{token}%"))?;
    Ok(Name {
        root: Some(root),
        path,
    })
}

/// The name of `path` (relative, `/`-separated) under `root`.
pub fn join(root: Option<Root>, path: &str) -> String {
    match root {
        Some(r) => format!("%{}%{path}", r.token()),
        None => path.to_string(),
    }
}

/// A relative path that stays inside its folder: no absolute paths, no
/// `..`. Windows separators are accepted.
pub fn safe_relative(path: &str) -> Result<PathBuf, String> {
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|p| !p.is_empty() && *p != ".")
        .collect();
    let escapes = parts.iter().any(|p| *p == ".." || p.contains(':'));
    if parts.is_empty() || escapes || path.starts_with(['/', '\\']) {
        return Err(format!("unsafe path {path:?}"));
    }
    Ok(parts.iter().collect())
}

/// `dir` and `rest` joined with one `/` (`dir` may be empty).
pub fn under(dir: &str, rest: &str) -> String {
    let dir = dir.trim_end_matches(['/', '\\']);
    if dir.is_empty() {
        rest.to_string()
    } else {
        format!("{dir}/{rest}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_auto_cloud_and_api_names() {
        let n = split("%GameInstall%saves/1.sav").unwrap();
        assert_eq!((n.root, n.path), (Some(Root::GameInstall), "saves/1.sav"));
        let n = split("%winmydocuments%My Games/x").unwrap();
        assert_eq!(n.root, Some(Root::WinMyDocuments));
        let n = split("save.dat").unwrap();
        assert_eq!((n.root, n.path), (None, "save.dat"));
        assert!(split("%Amiga%x").unwrap_err().contains("unknown location"));
        assert!(split("%broken").is_err());
    }

    #[test]
    fn roots_round_trip() {
        for (root, token) in ROOTS {
            assert_eq!(Root::parse(token), Some(*root));
            assert_eq!(root.token(), *token);
        }
        assert_eq!(join(Some(Root::GameInstall), "a/b"), "%GameInstall%a/b");
        assert_eq!(join(None, "a"), "a");
    }

    #[test]
    fn only_safe_relative_paths() {
        assert_eq!(safe_relative("a/./b\\c").unwrap(), PathBuf::from("a/b/c"));
        for bad in ["", "/etc/passwd", "a/../../x", "..", "\\x", "C:/x", "a/c:b"] {
            assert!(safe_relative(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn joins_under_a_folder() {
        assert_eq!(under("tf/cfg", "a.cfg"), "tf/cfg/a.cfg");
        assert_eq!(under("tf/cfg/", "a.cfg"), "tf/cfg/a.cfg");
        assert_eq!(under("", "a.cfg"), "a.cfg");
    }
}
