//! A library folder, laid out like Steam's: `steamapps/common/<game>`,
//! `steamapps/appmanifest_<appid>.acf`, and `depotcache/` for the manifests
//! of what's installed (updates compare against them).

use super::acf::{self, AppState};
use crate::{Error, Result};
use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Library {
    root: PathBuf,
}

/// Held while an app is installed, updated or removed.
#[derive(Debug)]
pub struct AppLock {
    _file: File,
}

impl Library {
    /// The library at `root` (created when something is installed).
    pub fn new(root: impl Into<PathBuf>) -> Library {
        Library { root: root.into() }
    }

    /// steamcli's own library: `$XDG_DATA_HOME/steamcli/library`.
    pub fn default_root() -> Result<PathBuf> {
        Ok(crate::paths::data_dir()?.join("library"))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn steamapps(&self) -> PathBuf {
        self.root.join("steamapps")
    }

    pub fn common(&self) -> PathBuf {
        self.steamapps().join("common")
    }

    pub fn app_manifest(&self, app_id: u32) -> PathBuf {
        self.steamapps().join(format!("appmanifest_{app_id}.acf"))
    }

    fn depotcache(&self) -> PathBuf {
        self.root.join("depotcache")
    }

    fn cached_manifest_path(&self, depot: u32, gid: u64) -> PathBuf {
        self.depotcache().join(format!("{depot}_{gid}.manifest"))
    }

    /// The game folder for `install_dir`, checked to be a plain folder name
    /// inside `steamapps/common`.
    pub fn app_dir(&self, install_dir: &str) -> Result<PathBuf> {
        let name = depot::install::validate_folder_name(install_dir)?;
        Ok(depot::install::resolve_inside(&self.common(), &name)?)
    }

    /// Like [`Library::app_dir`], but the folder may be a symlink (to a
    /// game moved to another disk): for removing the link itself.
    pub fn app_entry(&self, install_dir: &str) -> Result<PathBuf> {
        let name = depot::install::validate_folder_name(install_dir)?;
        Ok(depot::install::resolve_inside_allow_link(
            &self.common(),
            &name,
        )?)
    }

    /// The install record of `app_id`, if it's installed here. An error for
    /// a record that can't be read or is about another app.
    pub fn app_state(&self, app_id: u32) -> Result<Option<AppState>> {
        let path = self.app_manifest(app_id);
        match acf::read(&path).map_err(|e| io_error(&path, e))? {
            Some(s) if s.app_id != app_id => Err(io_error(
                &path,
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("the record is about app {}", s.app_id),
                ),
            )),
            state => Ok(state),
        }
    }

    /// Every app installed here (finished or not), by name. Records that
    /// can't be read are skipped with a warning.
    pub fn installed(&self) -> Result<Vec<AppState>> {
        let dir = self.steamapps();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(io_error(&dir, e)),
        };
        let mut apps: Vec<AppState> = entries
            .flatten()
            .filter_map(|e| record_id(&e.file_name().to_string_lossy()))
            .filter_map(|id| self.app_state(id).unwrap_or_else(warn_skipped))
            .collect();
        apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.app_id));
        Ok(apps)
    }

    /// Only one steamcli at a time works on an app. Released when dropped
    /// (also when the process dies).
    pub fn lock(&self, app_id: u32) -> Result<AppLock> {
        let dir = self.steamapps();
        std::fs::create_dir_all(&dir).map_err(|e| io_error(&dir, e))?;
        let path = dir.join(format!(".steamcli-{app_id}.lock"));
        let file = File::create(&path).map_err(|e| io_error(&path, e))?;
        match file.try_lock() {
            Ok(()) => Ok(AppLock { _file: file }),
            Err(TryLockError::WouldBlock) => Err(Error::Busy(app_id)),
            Err(TryLockError::Error(e)) => Err(io_error(&path, e)),
        }
    }

    /// The manifest of an installed depot version, if it was kept.
    pub fn cached_manifest(&self, depot: u32, gid: u64) -> Option<depot::Manifest> {
        let bytes = std::fs::read(self.cached_manifest_path(depot, gid)).ok()?;
        depot::Manifest::parse(&bytes)
            .ok()
            .filter(|m| m.depot == depot && m.gid == gid)
    }

    /// Steam's `InstallScripts` for these depots: each one's install script (the first file, by
    /// name, its cached manifest flags as one), as a path under the app's folder with `\`
    /// separators. A depot whose manifest isn't cached is left out.
    pub fn install_scripts(&self, depots: &[acf::InstalledDepot]) -> Vec<(u32, String)> {
        let mut scripts: Vec<(u32, String)> = depots
            .iter()
            .filter_map(|d| {
                let manifest = self.cached_manifest(d.depot, d.manifest)?;
                let name = manifest
                    .files
                    .iter()
                    .filter(|f| f.install_script && !f.directory)
                    .map(|f| f.name.as_str())
                    .min()?;
                Some((d.depot, name.replace('/', "\\")))
            })
            .collect();
        scripts.sort_unstable();
        scripts
    }

    /// Keep a manifest (atomically: a temp file renamed into place).
    pub fn cache_manifest(&self, manifest: &depot::Manifest) -> Result<()> {
        let dir = self.depotcache();
        std::fs::create_dir_all(&dir).map_err(|e| io_error(&dir, e))?;
        let path = self.cached_manifest_path(manifest.depot, manifest.gid);
        let tmp = path.with_extension("manifest.tmp");
        std::fs::write(&tmp, manifest.to_bytes())
            .and_then(|()| std::fs::rename(&tmp, &path))
            .map_err(|e| io_error(&path, e))
    }

    pub fn forget_manifest(&self, depot: u32, gid: u64) {
        let _ = std::fs::remove_file(self.cached_manifest_path(depot, gid));
    }
}

/// The app id in `appmanifest_<id>.acf`.
fn record_id(file_name: &str) -> Option<u32> {
    file_name
        .strip_prefix("appmanifest_")?
        .strip_suffix(".acf")?
        .parse()
        .ok()
}

fn warn_skipped(e: Error) -> Option<AppState> {
    tracing::warn!(
        code = "bad_install_record",
        "skipped an install record: {e}"
    );
    None
}

pub(crate) fn io_error(path: &Path, source: std::io::Error) -> Error {
    Error::Io {
        context: path.display().to_string(),
        source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_steams_layout() {
        let lib = Library::new("/games");
        assert_eq!(
            lib.app_manifest(440),
            Path::new("/games/steamapps/appmanifest_440.acf")
        );
        assert_eq!(
            lib.app_dir("Team Fortress 2").unwrap(),
            Path::new("/games/steamapps/common/Team Fortress 2")
        );
        for bad in ["", "..", "a/b", "/abs"] {
            assert!(lib.app_dir(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn lists_installed_apps_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::new(dir.path());
        assert!(lib.installed().unwrap().is_empty(), "no steamapps yet");
        std::fs::create_dir_all(lib.steamapps()).unwrap();
        let acf = |id: u32, name: &str| {
            format!(r#""AppState" {{ "appid" "{id}" "name" "{name}" "installdir" "{name}" }}"#)
        };
        std::fs::write(lib.app_manifest(2), acf(2, "beta")).unwrap();
        std::fs::write(lib.app_manifest(1), acf(1, "Alpha")).unwrap();
        std::fs::write(lib.steamapps().join("appmanifest_3.acf"), "junk").unwrap();
        std::fs::write(lib.app_manifest(4), acf(5, "Other")).unwrap();
        std::fs::write(lib.steamapps().join("libraryfolders.vdf"), "x").unwrap();

        let names: Vec<String> = lib
            .installed()
            .unwrap()
            .into_iter()
            .map(|a| a.name)
            .collect();

        assert_eq!(names, vec!["Alpha", "beta"]);
        assert_eq!(lib.app_state(1).unwrap().unwrap().install_dir, "Alpha");
        assert!(lib.app_state(9).unwrap().is_none());
        assert!(lib.app_state(3).is_err(), "junk");
        assert!(lib.app_state(4).is_err(), "about app 5");
    }

    #[test]
    fn one_lock_per_app() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::new(dir.path());

        let first = lib.lock(440).unwrap();

        assert!(matches!(lib.lock(440), Err(Error::Busy(440))));
        assert!(lib.lock(441).is_ok());
        drop(first);
        assert!(lib.lock(440).is_ok());
    }

    #[test]
    fn caches_manifests() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::new(dir.path());
        let manifest = depot::Manifest {
            depot: 5,
            gid: 6,
            ..Default::default()
        };

        lib.cache_manifest(&manifest).unwrap();

        assert_eq!(lib.cached_manifest(5, 6).unwrap().gid, 6);
        assert!(!lib.depotcache().join("5_6.manifest.tmp").exists());
        std::fs::copy(
            lib.cached_manifest_path(5, 6),
            lib.cached_manifest_path(5, 7),
        )
        .unwrap();
        assert!(lib.cached_manifest(5, 7).is_none(), "not the version named");
        lib.forget_manifest(5, 6);
        assert!(lib.cached_manifest(5, 6).is_none());
    }

    #[test]
    fn install_scripts_come_from_the_cached_manifests() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::new(dir.path());
        let file = |name: &str, directory: bool, install_script: bool| depot::manifest::FileEntry {
            name: name.into(),
            size: 0,
            sha: Vec::new(),
            chunks: Vec::new(),
            directory,
            executable: false,
            install_script,
            link: None,
        };
        lib.cache_manifest(&depot::Manifest {
            depot: 228988,
            gid: 1,
            files: vec![
                file("_CommonRedist/DirectX/Jun2010/DXSETUP.exe", false, false),
                file(
                    "_CommonRedist/DirectX/Jun2010/installscript.vdf",
                    false,
                    true,
                ),
                file("_CommonRedist/DirectX", true, true),
            ],
            ..Default::default()
        })
        .unwrap();
        lib.cache_manifest(&depot::Manifest {
            depot: 441,
            gid: 2,
            files: vec![file("game.exe", false, false)],
            ..Default::default()
        })
        .unwrap();
        let depot = |depot, manifest| acf::InstalledDepot {
            depot,
            manifest,
            size: 0,
            dlc_app: None,
        };

        let scripts = lib.install_scripts(&[depot(441, 2), depot(228988, 1), depot(442, 3)]);

        // 441 has none; 442's manifest isn't cached.
        assert_eq!(
            scripts,
            vec![(
                228988,
                r"_CommonRedist\DirectX\Jun2010\installscript.vdf".to_string()
            )]
        );
    }
}
