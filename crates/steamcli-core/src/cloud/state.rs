//! The record of the last sync of an app: each file's version and where
//! it was put. A file is only taken as deleted on one side if it's still
//! expected at the same place: when a save moves (another version of the
//! game, another prefix), the old record doesn't count.

use crate::Result;
use crate::install::layout::io_error;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// By Cloud name.
    pub files: BTreeMap<String, Synced>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Synced {
    /// SHA-1, hex.
    pub sha: String,
    pub path: PathBuf,
}

impl State {
    /// The last-synced SHA of `name`, if it was synced to `path`.
    pub fn base(&self, name: &str, path: Option<&Path>) -> Option<String> {
        let s = self.files.get(name)?;
        (Some(s.path.as_path()) == path).then(|| s.sha.clone())
    }
}

/// The record at `path`; empty when there is none, or when it can't be
/// read (then nothing is taken as deleted: the safe side).
pub fn load(path: &Path) -> State {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return State::default(),
        Err(e) => {
            tracing::warn!(code = "bad_sync_record", "ignoring {}: {e}", path.display());
            return State::default();
        }
    };
    serde_json::from_str(&text).unwrap_or_else(|e| {
        tracing::warn!(code = "bad_sync_record", "ignoring {}: {e}", path.display());
        State::default()
    })
}

/// Write the record (whole or not at all).
pub fn save(path: &Path, state: &State) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| io_error(dir, e))?;
    let json = serde_json::to_vec_pretty(state).map_err(std::io::Error::other);
    let tmp = path.with_extension("json.tmp");
    json.and_then(|j| write_synced(&tmp, &j))
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| io_error(path, e))
}

/// Written and on disk (before it replaces the old record).
fn write_synced(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::File::create(path)?;
    file.write_all(data)?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_and_loads() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("u/.steamcli-cloud.json");
        assert_eq!(load(&path), State::default());
        let mut state = State::default();
        state.files.insert(
            "a.sav".into(),
            Synced {
                sha: "ab".into(),
                path: "/x/a.sav".into(),
            },
        );
        save(&path, &state).unwrap();
        assert_eq!(load(&path), state);
        assert_eq!(
            state.base("a.sav", Some(Path::new("/x/a.sav"))),
            Some("ab".into())
        );
        assert_eq!(
            state.base("a.sav", Some(Path::new("/y/a.sav"))),
            None,
            "moved"
        );
        assert_eq!(state.base("b.sav", Some(Path::new("/x/b.sav"))), None);
    }

    #[test]
    fn a_damaged_record_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("r.json");
        std::fs::write(&path, "{not json").unwrap();
        assert_eq!(load(&path), State::default());
    }
}
