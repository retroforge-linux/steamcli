//! Whether an install or update fits on the disk, asked before it writes
//! anything.

use super::layout::Library;
use crate::format::size;
use crate::{Error, Result};
use serde::Serialize;
use std::fmt;
use std::path::Path;

/// The figures of a download that doesn't fit, in bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Space {
    /// What it takes at its fullest, beyond what is on disk already.
    pub needed: u64,
    pub free: u64,
    /// What has to stay free ([`super::Options::keep_free`]).
    pub keep_free: u64,
    /// What other downloads running in this library still have to write.
    pub others: u64,
}

impl Space {
    fn fits(&self) -> bool {
        let taken = self.needed.saturating_add(self.others);
        // With nothing to write, nothing is made worse.
        self.needed == 0 || taken.saturating_add(self.keep_free) <= self.free
    }
}

impl fmt::Display for Space {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} needed", size(self.needed))?;
        if self.keep_free > 0 {
            write!(f, " and {} to stay free", size(self.keep_free))?;
        }
        if self.others > 0 {
            write!(f, ", {} for other downloads", size(self.others))?;
        }
        write!(f, "; {} is free", size(self.free))
    }
}

/// An error when writing `needed` more bytes into `dir` leaves less than
/// `keep_free`. `ours`: the apps this install has locked itself.
pub(super) fn check(
    library: &Library,
    dir: &Path,
    needed: u64,
    keep_free: u64,
    ours: &[u32],
) -> Result<()> {
    let disk = match depot::space::disk(dir) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(
                code = "free_space_unknown",
                "can't tell how much space is free in {}: {e}",
                dir.display()
            );
            return Ok(());
        }
    };
    let space = Space {
        needed,
        free: disk.free,
        keep_free,
        others: others(library, ours)?,
    };
    if space.fits() {
        Ok(())
    } else {
        Err(Error::NoSpace(space))
    }
}

/// What the other installs and updates running in this library (their app
/// is locked and its record unfinished) still have to write.
fn others(library: &Library, ours: &[u32]) -> Result<u64> {
    let running = library
        .installed()?
        .into_iter()
        .filter(|a| !a.complete && !ours.contains(&a.app_id))
        .filter(|a| matches!(library.lock(a.app_id), Err(Error::Busy(_))));
    Ok(running
        .filter_map(|a| library.app_dir(&a.install_dir).ok())
        .map(|dir| depot::space::unwritten(&dir))
        .sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPACE: Space = Space {
        needed: 10,
        free: 20,
        keep_free: 4,
        others: 6,
    };

    #[test]
    fn everything_asked_for_has_to_fit() {
        assert!(SPACE.fits());
        assert!(
            !Space {
                needed: 11,
                ..SPACE
            }
            .fits()
        );
        assert!(!Space { others: 7, ..SPACE }.fits());
        let huge = Space {
            keep_free: u64::MAX,
            ..SPACE
        };
        assert!(!huge.fits());
        assert!(Space { needed: 0, ..huge }.fits(), "nothing to write");
    }

    #[test]
    fn says_what_is_missing() {
        let space = Space {
            needed: 3 << 30,
            free: 1 << 30,
            keep_free: 0,
            others: 0,
        };
        assert_eq!(space.to_string(), "3.0 GiB needed; 1.0 GiB is free");
        let all = Space {
            keep_free: 2 << 30,
            others: 512 << 20,
            ..space
        };
        assert_eq!(
            all.to_string(),
            "3.0 GiB needed and 2.0 GiB to stay free, 512.0 MiB for other downloads; 1.0 GiB is free"
        );
    }
}
