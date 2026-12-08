//! Save files here. Each is reached from its folder (a root such as the
//! game's folder or the Proton prefix) and touched only if nothing below
//! that folder is a symbolic link and it is a regular file of a sensible
//! size: names come from the Cloud, which other computers write to, so a
//! name must not lead a sync to read, write or delete anything else.

use sha1::{Digest, Sha1};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

/// Bigger files are left alone (Steam Cloud saves are far smaller).
pub const MAX_FILE: u64 = 256 << 20;
/// Suffix of a download being written; never uploaded.
pub const PART: &str = ".steamcli-part";

/// A file below a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub base: PathBuf,
    /// Relative, without `..` (see `names::safe_relative`).
    pub rel: PathBuf,
}

/// A file's version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// SHA-1, hex.
    pub sha: String,
    pub size: u64,
    /// Unix seconds.
    pub time: u64,
}

impl Target {
    pub fn path(&self) -> PathBuf {
        self.base.join(&self.rel)
    }

    /// Whether the file's folder exists. Without it, a missing file says
    /// nothing about a deletion: a reinstalled game, a new prefix.
    pub fn folder_exists(&self) -> bool {
        self.path().parent().is_some_and(Path::is_dir)
    }

    /// The file's version; `None` when there is none.
    pub fn version(&self) -> io::Result<Option<Found>> {
        self.check()?;
        let path = self.path();
        let meta = match fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        too_big(meta.len())?;
        let mut file = File::open(&path)?;
        let mut sha = Sha1::new();
        let mut buf = vec![0; 64 * 1024];
        let mut size = 0;
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            size += n as u64;
            too_big(size)?;
            sha.update(&buf[..n]);
        }
        let time = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        Ok(Some(Found {
            sha: depot::chunk::hex(&sha.finalize()),
            size,
            time,
        }))
    }

    /// The file's content (for an upload).
    pub fn read(&self) -> io::Result<Vec<u8>> {
        self.check()?;
        let mut data = Vec::new();
        File::open(self.path())?
            .take(MAX_FILE + 1)
            .read_to_end(&mut data)?;
        too_big(data.len() as u64)?;
        Ok(data)
    }

    /// Write the file whole, with `time` on it: into a new temporary file
    /// first, renamed over the old one.
    pub fn write(&self, data: &[u8], time: u64) -> io::Result<()> {
        self.check()?;
        let path = self.path();
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        self.check()?;
        let mut part = path.as_os_str().to_owned();
        part.push(PART);
        let part = PathBuf::from(part);
        // A leftover (or a planted link) is removed, never followed.
        match fs::remove_file(&part) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = File::options().write(true).create_new(true).open(&part)?;
        file.write_all(data)?;
        file.set_modified(UNIX_EPOCH + Duration::from_secs(time))?;
        // On disk before it replaces the old save: a crash leaves one whole.
        file.sync_all()?;
        drop(file);
        fs::rename(&part, &path)
    }

    pub fn remove(&self) -> io::Result<()> {
        self.check()?;
        match fs::remove_file(self.path()) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Below the folder: no symbolic links, folders on the way, a regular
    /// file at the end (when they exist).
    fn check(&self) -> io::Result<()> {
        let parts: Vec<Component> = self.rel.components().collect();
        let mut at = self.base.clone();
        for (i, part) in parts.iter().enumerate() {
            if !matches!(part, Component::Normal(_)) {
                return Err(refuse(&at, "is not a plain relative path"));
            }
            at.push(part);
            let kind = match fs::symlink_metadata(&at) {
                Ok(m) => m.file_type(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e) => return Err(e),
            };
            let last = i + 1 == parts.len();
            if kind.is_symlink() {
                return Err(refuse(&at, "is a symbolic link"));
            }
            if last && !kind.is_file() {
                return Err(refuse(&at, "is not a regular file"));
            }
            if !last && !kind.is_dir() {
                return Err(refuse(&at, "is not a folder"));
            }
        }
        Ok(())
    }
}

fn too_big(size: u64) -> io::Result<()> {
    if size > MAX_FILE {
        return Err(io::Error::other(format!(
            "bigger than {} MiB",
            MAX_FILE >> 20
        )));
    }
    Ok(())
}

fn refuse(path: &Path, why: &str) -> io::Error {
    io::Error::other(format!("{} {why}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(base: &Path, rel: &str) -> Target {
        Target {
            base: base.to_path_buf(),
            rel: rel.into(),
        }
    }

    #[test]
    fn writes_reads_and_removes() {
        let tmp = tempfile::tempdir().unwrap();
        let t = target(tmp.path(), "a/b/save.sav");
        assert!(!t.folder_exists());
        assert_eq!(t.version().unwrap(), None);
        t.write(b"data", 1_700_000_000).unwrap();
        let found = t.version().unwrap().unwrap();
        assert_eq!((found.size, found.time), (4, 1_700_000_000));
        assert_eq!(found.sha, "a17c9aaa61e80a1bf71d0d850af4e5baa9800bbd");
        assert_eq!(t.read().unwrap(), b"data");
        assert!(t.folder_exists());
        assert!(!tmp.path().join("a/b/save.sav.steamcli-part").exists());
        t.remove().unwrap();
        t.remove().unwrap();
        assert_eq!(t.version().unwrap(), None);
    }

    #[test]
    fn never_goes_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), b"key").unwrap();
        let base = tmp.path().join("saves");
        fs::create_dir_all(&base).unwrap();
        std::os::unix::fs::symlink(outside.join("secret"), base.join("a.sav")).unwrap();
        std::os::unix::fs::symlink(&outside, base.join("dir")).unwrap();

        assert!(target(&base, "a.sav").version().is_err());
        assert!(target(&base, "a.sav").read().is_err());
        assert!(target(&base, "a.sav").remove().is_err());
        assert!(target(&base, "dir/secret").version().is_err());
        assert!(target(&base, "dir/new").write(b"x", 0).is_err());
        assert!(!outside.join("new").exists());
        assert_eq!(fs::read(outside.join("secret")).unwrap(), b"key");
    }

    #[test]
    fn a_planted_temporary_link_is_not_followed() {
        let tmp = tempfile::tempdir().unwrap();
        let victim = tmp.path().join("victim");
        fs::write(&victim, b"keep").unwrap();
        let base = tmp.path().join("saves");
        fs::create_dir_all(&base).unwrap();
        std::os::unix::fs::symlink(&victim, base.join("a.sav.steamcli-part")).unwrap();

        target(&base, "a.sav").write(b"new", 0).unwrap();

        assert_eq!(fs::read(&victim).unwrap(), b"keep");
        assert_eq!(fs::read(base.join("a.sav")).unwrap(), b"new");
    }

    #[test]
    fn folders_and_huge_files_are_not_saves() {
        let tmp = tempfile::tempdir().unwrap();
        fs::create_dir_all(tmp.path().join("dir.sav")).unwrap();
        assert!(target(tmp.path(), "dir.sav").version().is_err());
        let big = File::create(tmp.path().join("big.sav")).unwrap();
        big.set_len(MAX_FILE + 1).unwrap();
        let e = target(tmp.path(), "big.sav").version().unwrap_err();
        assert!(e.to_string().contains("bigger than"), "{e}");
    }
}
