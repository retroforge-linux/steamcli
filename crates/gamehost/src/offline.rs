//! What a game started offline needs, kept per account under
//! `<steamcli config>/offline/<account id>/` (from SteamInRust's
//! `client/src/offline.rs`; the library, friends and Cloud caches are left out):
//!
//! - `playtime.json`: play sessions while not connected to Steam.
//! - `stats/<app>.json`: a game's stats and achievements as Steam last sent them,
//!   with changes made offline that still need sending.
//! - `tickets/<app>.bin`: the app's ownership ticket as Steam last gave it, which
//!   a game wrapped in Steam's DRM (SteamStub) checks at every start.
//! - `legacy_keys/<app>`: the app's legacy CD key as Steam last gave it, which a
//!   publisher's launcher (Ubisoft Connect) asks for at every start.
//!
//! Nothing here is a login: an ownership ticket only says, signed by Steam, that
//! this account owns the app, until it expires. A legacy key is a secret, though (it
//! activates the game with its publisher): like every file here it is only readable
//! by its owner (0600), and it never goes into a log.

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

fn ticket_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    dir(steam_id).join("tickets").join(format!("{app_id}.bin"))
}

/// Keep the ownership ticket Steam gave, for starts without Steam.
pub fn remember_ticket(steam_id: SteamId, app_id: AppId, ticket: &[u8]) {
    let path = ticket_path(steam_id, app_id);
    if let Err(e) = write_private(&path, ticket) {
        tracing::warn!("couldn't save {}: {e}", path.display());
    }
}

/// The ownership ticket kept for the app, while it hasn't expired (Steam's
/// offline mode hands out the one it kept the same way).
pub fn ticket(steam_id: SteamId, app_id: AppId) -> Option<Vec<u8>> {
    let t = std::fs::read(ticket_path(steam_id, app_id)).ok()?;
    (u64::from(ticket_expiry(&t)?) > now()).then_some(t)
}

/// When an ownership ticket expires (unix time): after its length, version,
/// SteamID, app id, two IP addresses, flags and the time it was issued.
fn ticket_expiry(t: &[u8]) -> Option<u32> {
    t.get(36..40)
        .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn legacy_key_path(steam_id: SteamId, app_id: AppId) -> PathBuf {
    dir(steam_id).join("legacy_keys").join(app_id.to_string())
}

/// Keep the legacy CD key Steam gave, for starts without Steam.
pub fn remember_legacy_key(steam_id: SteamId, app_id: AppId, key: &str) {
    let path = legacy_key_path(steam_id, app_id);
    if let Err(e) = write_private(&path, key.as_bytes()) {
        tracing::warn!("couldn't save {}: {e}", path.display());
    }
}

/// The legacy CD key kept for the app (a key doesn't change, so it never expires).
pub fn legacy_key(steam_id: SteamId, app_id: AppId) -> Option<String> {
    std::fs::read_to_string(legacy_key_path(steam_id, app_id))
        .ok()
        .filter(|k| !k.is_empty())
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
    fn ticket_kept_until_it_expires() {
        // The root may already be set by another test: this account's folder is its own.
        set_root(&std::env::temp_dir().join(format!("steamcli-ticket-{}", std::process::id())));
        let me = 76561197960287931;
        let make = |expires: u64| {
            let mut t = vec![0u8; 40 + 128];
            t[..4].copy_from_slice(&40u32.to_le_bytes());
            t[36..40].copy_from_slice(&(expires as u32).to_le_bytes());
            t
        };
        assert_eq!(ticket(me, 10), None);
        let fresh = make(now() + 3600);
        remember_ticket(me, 10, &fresh);
        assert_eq!(ticket(me, 10), Some(fresh));
        remember_ticket(me, 11, &make(now() - 1));
        assert_eq!(ticket(me, 11), None);
        let _ = std::fs::remove_dir_all(dir(me));
    }

    #[test]
    fn legacy_keys_kept_private() {
        use std::os::unix::fs::PermissionsExt;
        set_root(&std::env::temp_dir().join(format!("steamcli-keys-{}", std::process::id())));
        let me = 76561197960287932;
        assert_eq!(legacy_key(me, 10), None);
        remember_legacy_key(me, 10, "AAAA-BBBB-CCCC-DDDD");
        assert_eq!(legacy_key(me, 10).as_deref(), Some("AAAA-BBBB-CCCC-DDDD"));
        let mode = std::fs::metadata(legacy_key_path(me, 10))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(legacy_key(me, 11), None);
        let _ = std::fs::remove_dir_all(dir(me));
    }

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
