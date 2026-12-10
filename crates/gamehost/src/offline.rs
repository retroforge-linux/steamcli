//! What a game started offline needs, kept per account under
//! `<steamcli config>/offline/<account id>/` (from SteamInRust's
//! `client/src/offline.rs`; the library, friends and Cloud caches are left out):
//!
//! - `playtime.json`: play sessions while not connected to Steam.
//! - `stats/<app>.json`: a game's stats and achievements as Steam last sent them,
//!   with changes made offline that still need sending.
//!
//! Nothing here is a credential.

use crate::protocol::Stats;
use crate::{AppId, SteamId};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Send play time and stats recorded offline to Steam once back online
/// (`Player.RecordDisconnectedPlaytime`, `ClientStoreUserStats2`), as
/// Steam's own client does.
pub const SEND_TO_STEAM: bool = true;

/// steamcli's config folder, set once by the host before anything is read or written.
static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

pub fn set_root(config_dir: &Path) {
    let _ = ROOT.set(config_dir.to_path_buf());
}

fn dir(steam_id: SteamId) -> PathBuf {
    ROOT.get()
        .cloned()
        .unwrap_or_else(std::env::temp_dir)
        .join("offline")
        .join(crate::account_id(steam_id).to_string())
}

fn read<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Write through a private (0600) unique temporary file so a crash never leaves half a file.
pub(crate) fn write<T: Serialize>(path: &Path, value: &T) {
    let Ok(json) = serde_json::to_string(value) else {
        return;
    };
    if let Err(e) = write_private(path, json.as_bytes()) {
        tracing::warn!("couldn't save {}: {e}", path.display());
    }
}

/// 0600 temporary file in the same folder, then rename over `path`.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path
        .parent()
        .ok_or_else(|| std::io::Error::other("no folder"))?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("f");
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// One stretch of play while not connected to Steam.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaySession {
    pub app_id: AppId,
    /// Unix seconds.
    pub start: u64,
    pub seconds: u64,
    /// Played in offline mode (`false`: the connection dropped while playing).
    pub offline: bool,
    /// Sent to Steam since.
    #[serde(default)]
    pub reported: bool,
}

fn playtime_path(steam_id: SteamId) -> PathBuf {
    dir(steam_id).join("playtime.json")
}

pub fn play_sessions(steam_id: SteamId) -> Vec<PlaySession> {
    read(&playtime_path(steam_id)).unwrap_or_default()
}

pub fn record_play(steam_id: SteamId, s: PlaySession) {
    if s.seconds == 0 {
        return;
    }
    let mut list = play_sessions(steam_id);
    list.push(s);
    write(&playtime_path(steam_id), &list);
}

/// Mark these sessions as sent to Steam.
pub fn mark_reported(steam_id: SteamId, sent: &[PlaySession]) {
    let mut list = play_sessions(steam_id);
    for s in list.iter_mut() {
        if sent
            .iter()
            .any(|x| x.app_id == s.app_id && x.start == s.start && x.seconds == s.seconds)
        {
            s.reported = true;
        }
    }
    write(&playtime_path(steam_id), &list);
}

/// Per game: (seconds played while not connected, of those not on Steam yet).
pub fn playtime_totals(sessions: &[PlaySession]) -> Vec<(AppId, u64, u64)> {
    let mut by_app: BTreeMap<AppId, (u64, u64)> = BTreeMap::new();
    for s in sessions {
        let e = by_app.entry(s.app_id).or_default();
        e.0 += s.seconds;
        if !s.reported {
            e.1 += s.seconds;
        }
    }
    by_app
        .into_iter()
        .map(|(a, (total, pending))| (a, total, pending))
        .collect()
}

/// A game's stats as last loaded from Steam, plus changes made offline.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct GameStats {
    pub stats: Option<Stats>,
    /// Stat id -> value, stored by the game while offline.
    pub pending: BTreeMap<u32, u32>,
    /// The game asked for a reset while offline.
    pub reset: bool,
}

fn snapshot_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    dir(steam_id).join("session").join(format!("{app_id}.json"))
}

/// What the last online start of a game told it about the account (name, country, owned
/// apps and DLC, friends), for the next start without Steam. Stats are kept on their own.
pub fn save_snapshot(steam_id: SteamId, app_id: AppId, session: &crate::protocol::Session) {
    let mut s = session.clone();
    s.stats = None;
    s.offline = false;
    write(&snapshot_path(steam_id, app_id), &s);
}

pub fn load_snapshot(steam_id: SteamId, app_id: AppId) -> Option<crate::protocol::Session> {
    read(&snapshot_path(steam_id, app_id))
}

fn stats_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    dir(steam_id).join("stats").join(format!("{app_id}.json"))
}

pub fn load_stats(steam_id: SteamId, app_id: AppId) -> GameStats {
    read(&stats_path(steam_id, app_id)).unwrap_or_default()
}

pub fn save_stats(steam_id: SteamId, app_id: AppId, s: &GameStats) {
    write(&stats_path(steam_id, app_id), s);
}

/// Remember stats Steam just sent (keeps pending offline changes).
pub fn remember_stats(steam_id: SteamId, app_id: AppId, stats: &Stats) {
    let mut g = load_stats(steam_id, app_id);
    g.stats = Some(stats.clone());
    save_stats(steam_id, app_id, &g);
}

/// The game stored stats while offline: keep them for later and show them
/// to the game next time it starts offline.
pub fn store_offline(steam_id: SteamId, app_id: AppId, values: &[(u32, u32)], reset: bool) {
    let mut g = load_stats(steam_id, app_id);
    if reset {
        g.reset = true;
        g.pending.clear();
    }
    for &(id, v) in values {
        g.pending.insert(id, v);
    }
    save_stats(steam_id, app_id, &g);
}

/// Cached stats with offline changes applied, for a game starting offline.
pub fn offline_view(g: &GameStats) -> Option<Stats> {
    let mut s = g.stats.clone()?;
    if g.reset {
        for st in &mut s.stats {
            st.value = st.default;
        }
        for a in &mut s.achievements {
            a.unlocked = false;
            a.unlock_time = 0;
        }
    }
    for st in &mut s.stats {
        if let Some(v) = g.pending.get(&st.id) {
            st.value = *v;
        }
    }
    for a in &mut s.achievements {
        if let Some(bits) = g.pending.get(&a.block) {
            let on = (bits >> a.bit) & 1 == 1;
            if on && !a.unlocked {
                a.unlock_time = now() as u32;
            }
            a.unlocked = on;
        }
    }
    Some(s)
}

/// Every game with stats waiting to be sent.
pub fn stats_pending(steam_id: SteamId) -> Vec<AppId> {
    let Ok(entries) = std::fs::read_dir(dir(steam_id).join("stats")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.path().file_stem()?.to_str()?.parse::<AppId>().ok())
        .filter(|app| {
            let g = load_stats(steam_id, *app);
            !g.pending.is_empty() || g.reset
        })
        .collect()
}

/// The pending changes were sent: forget them.
pub fn stats_sent(steam_id: SteamId, app_id: AppId) {
    let mut g = load_stats(steam_id, app_id);
    g.pending.clear();
    g.reset = false;
    save_stats(steam_id, app_id, &g);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Achievement, Stat};

    #[test]
    fn totals_split_reported() {
        let s = |app, secs, reported| PlaySession {
            app_id: app,
            start: 1,
            seconds: secs,
            offline: true,
            reported,
        };
        let t = playtime_totals(&[s(10, 60, true), s(10, 120, false), s(20, 30, false)]);
        assert_eq!(t, vec![(10, 180, 120), (20, 30, 30)]);
    }

    #[test]
    fn offline_changes_show_on_top_of_cache() {
        let g = GameStats {
            stats: Some(Stats {
                crc: 1,
                stats: vec![
                    Stat {
                        id: 1,
                        name: "Wins".into(),
                        kind: 1,
                        value: 3,
                        ..Default::default()
                    },
                    Stat {
                        id: 21,
                        kind: 4,
                        ..Default::default()
                    },
                ],
                achievements: vec![Achievement {
                    name: "A".into(),
                    block: 21,
                    bit: 1,
                    ..Default::default()
                }],
            }),
            pending: [(1, 5), (21, 0b10)].into_iter().collect(),
            reset: false,
        };
        let v = offline_view(&g).unwrap();
        assert_eq!(v.stats[0].value, 5);
        assert!(v.achievements[0].unlocked);
        assert!(offline_view(&GameStats::default()).is_none());
    }
}
