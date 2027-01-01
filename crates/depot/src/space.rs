//! Disk space: what is free, and what a download takes at its fullest.
//!
//! Unfinished files have their full length from the start (sparse), so
//! lengths say nothing here: everything counts the blocks on disk.

use crate::install::PART;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

/// Assumed where the filesystem doesn't say.
const BLOCK: u64 = 4096;
/// The unit of `st_blocks`, whatever the filesystem's own block size.
const STAT_BLOCK: u64 = 512;

/// The filesystem a folder is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disk {
    /// Bytes an ordinary user can still write.
    pub free: u64,
    /// Files take whole blocks of this size.
    pub block: u64,
}

/// The filesystem `dir` is on, or will be once it's created.
pub fn disk(dir: &Path) -> io::Result<Disk> {
    let there = dir
        .ancestors()
        .find(|a| a.exists())
        .unwrap_or(Path::new("."));
    let fs = rustix::fs::statvfs(there)?;
    let block = if fs.f_frsize == 0 { BLOCK } else { fs.f_frsize };
    Ok(Disk {
        free: fs.f_bavail.saturating_mul(block),
        block,
    })
}

/// [`Disk::block`] for `dir`.
pub(crate) fn block_size(dir: &Path) -> u64 {
    disk(dir).map_or(BLOCK, |d| d.block)
}

/// What a file of `size` bytes takes.
pub(crate) fn on_blocks(size: u64, block: u64) -> u64 {
    size.div_ceil(block).saturating_mul(block)
}

/// Bytes `path` takes on disk; 0 when it isn't a file.
fn on_disk(path: &Path) -> u64 {
    std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map_or(0, |m| m.blocks().saturating_mul(STAT_BLOCK))
}

/// How much more disk a download takes, file after file: each is written
/// beside the one it replaces, which goes once the new one is complete.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Growth {
    now: i64,
    peak: i64,
}

impl Growth {
    /// Next, `path` (`size` bytes) is written into `part`, which may hold
    /// some of it already, and then takes its place.
    pub(crate) fn file(&mut self, path: &Path, part: &Path, size: u64, block: u64) {
        let full = on_blocks(size, block);
        self.now += signed(full.saturating_sub(on_disk(part)));
        self.peak = self.peak.max(self.now);
        self.now -= signed(on_disk(path));
    }

    /// The most it takes at any point, beyond what is on disk now.
    pub fn peak(&self) -> u64 {
        self.peak.unsigned_abs() // never below 0, where it starts
    }
}

fn signed(bytes: u64) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX / 4)
}

/// Bytes the files in `dir` take on disk: what removing it frees.
pub fn used(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    entries
        .flatten()
        .map(|e| match e.file_type() {
            Ok(kind) if kind.is_dir() => used(&e.path()),
            _ => on_disk(&e.path()),
        })
        .sum()
}

/// What a download running in `dir` still has to write, by its unfinished
/// files (all of them are there, at full length, from its start).
pub fn unwritten(dir: &Path) -> u64 {
    let mut growth = Growth::default();
    add_unfinished(dir, block_size(dir), &mut growth);
    growth.peak()
}

fn add_unfinished(dir: &Path, block: u64, growth: &mut Growth) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            add_unfinished(&path, block, growth);
        } else if kind.is_file()
            && let Some(name) = entry.file_name().to_string_lossy().strip_suffix(PART)
        {
            let size = entry.metadata().map_or(0, |m| m.len());
            growth.file(&path.with_file_name(name), &path, size, block);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::os::unix::fs::FileExt;
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("steamcli-space-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A file of `blocks` blocks, the first `written` of them on disk.
    fn sparse(path: &Path, block: u64, blocks: u64, written: u64) {
        let f = File::create(path).unwrap();
        f.write_all_at(&vec![7; (written * block) as usize], 0)
            .unwrap();
        f.set_len(blocks * block).unwrap();
        f.sync_all().unwrap();
    }

    #[test]
    fn a_folder_not_there_yet_is_on_its_parents_disk() {
        let dir = temp("disk");
        let here = disk(&dir).unwrap();
        let later = disk(&dir.join("steamapps/common/Game")).unwrap();
        assert!(here.free > 0 && here.block >= 512);
        assert_eq!(later.block, here.block);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn whole_blocks_count_and_written_ones_do_not() {
        let dir = temp("growth");
        let b = block_size(&dir);
        let (path, part) = (dir.join("a"), dir.join("a.steamcli-part"));
        let mut fresh = Growth::default();
        fresh.file(&path, &part, 9 * b + 1, b);
        assert_eq!(fresh.peak(), 10 * b);

        // The unfinished file has its full length, but only 4 blocks of it.
        sparse(&part, b, 10, 4);
        let mut resumed = Growth::default();
        resumed.file(&path, &part, 10 * b, b);
        assert_eq!(resumed.peak(), 6 * b);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn replaced_files_make_room_for_the_next_ones() {
        let dir = temp("replace");
        let b = block_size(&dir);
        for name in ["a", "b"] {
            sparse(&dir.join(name), b, 8, 8);
        }
        let mut g = Growth::default();
        for name in ["a", "b", "new"] {
            g.file(&dir.join(name), &dir.join(format!("{name}.part")), 8 * b, b);
        }
        // Never more than one file beside the one it replaces.
        assert_eq!(g.peak(), 8 * b);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_running_downloads_rest_is_read_from_its_unfinished_files() {
        let dir = temp("unwritten");
        let b = block_size(&dir);
        fs::create_dir_all(dir.join("data")).unwrap();
        sparse(&dir.join("game.steamcli-part"), b, 10, 3);
        sparse(&dir.join("data/a.pak.steamcli-part"), b, 5, 0);
        sparse(&dir.join("done.bin"), b, 20, 20);
        assert_eq!(unwritten(&dir), 7 * b + 5 * b);
        assert_eq!(unwritten(&dir.join("nowhere")), 0);
        // What it has written so far, and the finished file.
        assert_eq!(used(&dir), 23 * b);
        assert_eq!(used(&dir.join("nowhere")), 0);
        let _ = fs::remove_dir_all(&dir);
    }
}
