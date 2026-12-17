//! Steam's legacy CD keys, which `ISteamApps` calls "proof of purchase" keys: the key a
//! game's publisher activates in its own launcher. A Ubisoft game bought on Steam comes with
//! a Ubisoft Connect key, which Steam's client shows as the game's "CD key", and Ubisoft
//! Connect asks for it with `RequestAllProofOfPurchaseKeys` before the game may start.
//!
//! Steam is asked with `ClientGetLegacyGameKey` (EMsg 730) and answers with
//! `ClientGetLegacyGameKeyResponse` (785), both in Steam's older, non-protobuf format
//! (SteamKit2's `MsgClientGetLegacyGameKey`/`MsgClientGetLegacyGameKeyResponse` in
//! `steammsg.steamd`; the EMsg numbers as in Valve's `enums_clientserver.proto`):
//!
//! ```text
//! request:   u32 app id
//! response:  u32 app id, i32 EResult, u32 key length, then the key (NUL-terminated)
//! ```
//!
//! A game only gets its own key and its DLC's, as with Steam. Keys are kept for starts
//! without Steam ([`offline::legacy_key`]) and never logged: only app, result and length.

use crate::protocol::{LegacyKey, Secret};
use crate::{AppId, SteamId, offline};
use futures_util::{StreamExt, stream};
use net::{Connection, emsg, eresult};

/// EResult `NoConnection`: Steam couldn't be asked and no key is kept.
const NO_CONNECTION: i32 = 3;
/// Keys asked at once (a game with many DLC).
const IN_FLIGHT: usize = 8;

/// The request's body.
pub fn request_body(app_id: AppId) -> [u8; 4] {
    app_id.to_le_bytes()
}

/// The response's (app id, EResult, key). Steam's length counts the key's NUL; the key ends
/// at its first NUL either way.
pub fn parse_response(body: &[u8]) -> Option<(AppId, i32, String)> {
    let u32_at = |at: usize| -> Option<u32> {
        Some(u32::from_le_bytes(body.get(at..at + 4)?.try_into().ok()?))
    };
    let (app, result, len) = (u32_at(0)?, u32_at(4)? as i32, u32_at(8)? as usize);
    let rest = &body[12..];
    let key = &rest[..len.min(rest.len())];
    let key = key.split(|b| *b == 0).next().unwrap_or_default();
    Some((app, result, String::from_utf8_lossy(key).into_owned()))
}

/// Ask Steam for one app's key: (EResult, key; empty unless OK). `Err` when Steam couldn't
/// be asked or answered nonsense.
pub async fn fetch(conn: &Connection, app_id: AppId) -> Result<(i32, String), String> {
    let reply = conn
        .request_plain(emsg::CLIENT_GET_LEGACY_GAME_KEY, &request_body(app_id))
        .await
        .map_err(|e| e.to_string())?;
    if reply.emsg != emsg::CLIENT_GET_LEGACY_GAME_KEY_RESPONSE {
        return Err(format!("answered with {}", emsg::name(reply.emsg)));
    }
    match parse_response(&reply.body) {
        Some((app, result, key)) if app == app_id => Ok((result, key)),
        Some((app, ..)) => Err(format!("answered for app {app}")),
        None => Err("answer cut short".into()),
    }
}

/// The keys of `apps`, in order, for a game that may see those in `allowed` (itself and
/// its DLC): from Steam, kept for later; the kept key when Steam can't be asked.
pub async fn answer(
    conn: &Connection,
    me: SteamId,
    allowed: &[AppId],
    apps: &[AppId],
) -> Vec<LegacyKey> {
    stream::iter(apps.iter().copied())
        .map(|app| async move {
            if !allowed.contains(&app) {
                return refused(app);
            }
            let k = match fetch(conn, app).await {
                Ok((result, key)) => {
                    if result == eresult::OK && !key.is_empty() {
                        offline::remember_legacy_key(me, app, &key);
                    }
                    key_of(app, result, key)
                }
                Err(e) => kept_or_none(me, app, &e),
            };
            logged(k)
        })
        .buffered(IN_FLIGHT)
        .collect()
        .await
}

/// Without Steam: the keys kept from the last time Steam gave them.
pub fn kept(me: SteamId, allowed: &[AppId], apps: &[AppId]) -> Vec<LegacyKey> {
    apps.iter()
        .map(|&app| {
            if allowed.contains(&app) {
                logged(kept_or_none(me, app, "not connected to Steam"))
            } else {
                refused(app)
            }
        })
        .collect()
}

fn key_of(app_id: AppId, eresult: i32, key: String) -> LegacyKey {
    LegacyKey {
        app_id,
        eresult,
        key: Secret(key),
    }
}

fn kept_or_none(me: SteamId, app: AppId, why: &str) -> LegacyKey {
    let kept = offline::legacy_key(me, app);
    tracing::info!(
        "app {app}: legacy key not from Steam ({why}){}",
        if kept.is_some() { ", the kept one" } else { "" }
    );
    match kept {
        Some(key) => key_of(app, eresult::OK, key),
        None => key_of(app, NO_CONNECTION, String::new()),
    }
}

/// Another game's key: Steam only gives a game its own and its DLC's.
fn refused(app: AppId) -> LegacyKey {
    tracing::warn!("the game asked for the legacy key of app {app}, not its own or its DLC's");
    key_of(app, eresult::ACCESS_DENIED, String::new())
}

fn logged(k: LegacyKey) -> LegacyKey {
    tracing::info!(
        "app {}: legacy key: result {}, {} chars",
        k.app_id,
        k.eresult,
        k.key.0.len()
    );
    k
}

#[cfg(test)]
mod tests {
    use super::*;
    use fakecm::{FakeCm, Reply};

    fn response(app: AppId, result: i32, key: &[u8], len: u32) -> Vec<u8> {
        let mut b = app.to_le_bytes().to_vec();
        b.extend_from_slice(&result.to_le_bytes());
        b.extend_from_slice(&len.to_le_bytes());
        b.extend_from_slice(key);
        b
    }

    #[test]
    fn reads_steams_answer() {
        assert_eq!(request_body(3035570), [0xB2, 0x51, 0x2E, 0x00]);
        // Steam's length counts the NUL (SteamKit2 reads length - 1 bytes).
        let r = response(3035570, 1, b"ABCD-EFGH-IJKL-MNOP\0", 20);
        assert_eq!(
            parse_response(&r),
            Some((3035570, 1, "ABCD-EFGH-IJKL-MNOP".into()))
        );
        // Without the NUL counted, or with the length past the end, the key is the same.
        let r = response(10, 1, b"ABCD\0", 4);
        assert_eq!(parse_response(&r).unwrap().2, "ABCD");
        let r = response(10, 1, b"ABCD", 64);
        assert_eq!(parse_response(&r).unwrap().2, "ABCD");
        // No key: Steam's EResult, nothing else.
        let r = response(10, 2, b"", 0);
        assert_eq!(parse_response(&r), Some((10, 2, String::new())));
        assert_eq!(parse_response(&r[..11]), None);
    }

    #[test]
    fn keys_never_show_in_debug_output() {
        let k = key_of(10, 1, "ABCD-EFGH".into());
        let shown = format!(
            "{k:?} {:?}",
            crate::protocol::Reply::LegacyKeys {
                keys: vec![k.clone()]
            }
        );
        assert!(!shown.contains("ABCD"), "{shown}");
        assert!(shown.contains("9 bytes"), "{shown}");
        // ... but cross the socket whole.
        let json = serde_json::to_string(&k).unwrap();
        assert!(json.contains("\"key\":\"ABCD-EFGH\""), "{json}");
        let back: LegacyKey = serde_json::from_str(&json).unwrap();
        assert_eq!(back, k);
    }

    #[tokio::test]
    async fn asks_steam_keeps_keys_and_refuses_other_games() {
        offline::set_root(
            &std::env::temp_dir().join(format!("steamcli-lk-{}", std::process::id())),
        );
        let me = 76561197960287933;
        let cm = FakeCm::start().await;
        cm.on_emsg(emsg::CLIENT_GET_LEGACY_GAME_KEY, |req| {
            let app = u32::from_le_bytes(req.body[..4].try_into().unwrap());
            let body = match app {
                100 => response(100, 1, b"GAME-KEY-0001\0", 14),
                // A DLC without a key: Steam's failure comes back as it is.
                101 => response(101, 2, b"", 0),
                _ => response(app, 15, b"", 0),
            };
            vec![Reply::plain_to_job(
                emsg::CLIENT_GET_LEGACY_GAME_KEY_RESPONSE,
                req,
                &body,
            )]
        });
        let (conn, _events) = Connection::connect_url(&cm.url()).await.unwrap();
        conn.set_session(me, 1);

        let keys = answer(&conn, me, &[100, 101], &[100, 101, 200]).await;
        let got: Vec<(AppId, i32, &str)> = keys
            .iter()
            .map(|k| (k.app_id, k.eresult, k.key.0.as_str()))
            .collect();
        assert_eq!(
            got,
            [(100, 1, "GAME-KEY-0001"), (101, 2, ""), (200, 15, "")]
        );
        // App 200 isn't the game or its DLC: Steam was never asked for it.
        let asked = cm
            .received()
            .iter()
            .filter(|p| p.emsg == emsg::CLIENT_GET_LEGACY_GAME_KEY)
            .count();
        assert_eq!(asked, 2);
        assert_eq!(
            offline::legacy_key(me, 100).as_deref(),
            Some("GAME-KEY-0001")
        );
        assert_eq!(offline::legacy_key(me, 101), None);

        // Steam gone: the kept key, or NoConnection without one.
        let closed = Connection::closed();
        let keys = answer(&closed, me, &[100, 101], &[100, 101]).await;
        assert_eq!(
            (keys[0].eresult, keys[0].key.0.as_str()),
            (1, "GAME-KEY-0001")
        );
        assert_eq!((keys[1].eresult, keys[1].key.0.as_str()), (3, ""));
        let keys = kept(me, &[100], &[100, 101]);
        assert_eq!(
            (keys[0].eresult, keys[0].key.0.as_str()),
            (1, "GAME-KEY-0001")
        );
        assert_eq!(keys[1].eresult, 15);
    }
}
