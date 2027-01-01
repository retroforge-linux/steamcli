//! Installable content: Tiny Game (500) on the fake CM and fake CDN.
//!
//! - 501 Linux: public 5011 (bin/game, data/a.pak, data/old.txt); beta 5012
//!   changes one chunk of bin/game, drops old.txt and adds new.txt (app
//!   info gives its download size, 777)
//! - 502 Windows: public 5021 (game.exe)
//! - 503 DLC 600 (any OS): public 5031 (dlc/pack.pak)
//! - 504 Linux: not included in the account's license
//! - branches: public (build 1), beta (build 2), secret (password), staging
//!   (build 4, same files as public)
//! - Steam Cloud: `*.sav` in `saves/` of the game folder; everything under
//!   `WinMyDocuments/Tiny Game/`, which the Linux version keeps in
//!   `$XDG_DATA_HOME/TinyGame/Tiny Game/`

use fakecdn::FakeCdn;
use fakecm::{FakeCm, Reply};
use net::emsg;
use proto::*;

pub const KEY: [u8; 32] = [9; 32];
pub const REQUEST_CODE: u64 = 555;
pub const NOT_INCLUDED: u32 = 504;

/// PICS text for app 500, spliced into `"common" { … }` (see library.rs).
pub const TINY_GAME: &str = r#""oslist" "windows,linux" }
    "config" { "installdir" "Tiny Game" }
    "depots" {
        "501" { "name" "Tiny Linux" "config" { "oslist" "linux" }
                "manifests" { "public" { "gid" "5011" } "beta" { "gid" "5012" "download" "777" } } }
        "502" { "config" { "oslist" "windows" } "manifests" { "public" { "gid" "5021" } } }
        "503" { "dlcappid" "600" "manifests" { "public" { "gid" "5031" } } }
        "504" { "config" { "oslist" "linux" } "manifests" { "public" { "gid" "5041" } } }
        "branches" { "public" { "buildid" "1" } "beta" { "buildid" "2" }
                     "secret" { "buildid" "3" "pwdrequired" "1" }
                     "staging" { "buildid" "4" } }
    }
    "ufs" { "quota" "100000" "maxnumfiles" "10"
        "savefiles" {
            "0" { "root" "gameinstall" "path" "saves" "pattern" "*.sav" }
            "1" { "root" "WinMyDocuments" "path" "Tiny Game/" "pattern" "*" "recursive" "1" }
        }
        "rootoverrides" {
            "0" { "root" "WinMyDocuments" "os" "Linux" "oscompare" "=" "useinstead" "LinuxXdgDataHome" "addpath" "TinyGame/" }
        }
    }
    "extended" { "x" "y""#;

/// PICS text for app 520 (Ubi Game, not owned: only its depots' keys matter), as Assassin's
/// Creed Mirage's: its own depot 521; 522, app 710's (a publisher's launcher) with its manifest in
/// this entry, into the game's folder; 523, a shared install of app 700 (the redistributables),
/// whose manifest only 700 has; 524, 700's for macOS.
pub const UBI_GAME: &str = r#""oslist" "linux" }
    "config" { "installdir" "Ubi Game" }
    "depots" {
        "521" { "manifests" { "public" { "gid" "5211" } } }
        "522" { "manifests" { "public" { "gid" "5221" } } "depotfromapp" "710" }
        "523" { "depotfromapp" "700" "sharedinstall" "1" }
        "524" { "config" { "oslist" "macos" } "depotfromapp" "700" "sharedinstall" "1" }
        "branches" { "public" { "buildid" "1" } }
    }
    "extended" { "x" "y""#;

/// PICS text for app 700, shaped like the Steamworks Common Redistributables (228980).
pub const SHARED_REDIST: &str = r#""oslist" "windows,macos,linux" }
    "config" { "installdir" "Shared Stuff" "requiredefaultinstallfolder" "1" }
    "depots" { "onlymountshareddepots" "1"
        "523" { "manifests" { "public" { "gid" "5231" "size" "700" } } }
        "524" { "config" { "oslist" "macos" } "manifests" { "public" { "gid" "5241" } } }
        "525" { "manifests" { "public" { "gid" "5251" } } }
        "branches" { "public" { "buildid" "7" } }
    }
    "extended" { "x" "y""#;

pub fn ubi_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![("ubi.bin", bytes(7, 3_000))]
}

pub fn launcher_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![("Support/Launcher/setup.exe", bytes(8, 1_500))]
}

pub fn redist_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "_CommonRedist/vcredist/2022/VC_redist.x64.exe",
            bytes(9, 700),
        ),
        (
            "_CommonRedist/vcredist/2022/installscript.vdf",
            bytes(10, 60),
        ),
    ]
}

pub fn mac_redist_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![("_CommonRedist/mac/setup.pkg", bytes(11, 400))]
}

/// Deterministic, non-repeating bytes.
pub fn bytes(seed: u32, len: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x as u8
        })
        .collect()
}

pub fn game_v1() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("bin/game", bytes(1, 10_000)),
        ("data/a.pak", bytes(2, 9_000)),
        ("data/old.txt", bytes(3, 100)),
    ]
}

pub fn game_beta() -> Vec<(&'static str, Vec<u8>)> {
    let mut game = bytes(1, 10_000);
    game[5_000] ^= 0xff; // second chunk only
    vec![
        ("bin/game", game),
        ("data/a.pak", bytes(2, 9_000)),
        ("data/new.txt", bytes(4, 300)),
    ]
}

pub fn windows_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![("game.exe", bytes(5, 2_000))]
}

pub fn dlc_files() -> Vec<(&'static str, Vec<u8>)> {
    vec![("dlc/pack.pak", bytes(6, 5_000))]
}

/// Chunks of a fresh Linux install with the DLC: 3 + 3 + 1 + 2.
pub const FRESH_CHUNKS: usize = 9;

fn borrowed<'a>(files: &'a [(&'static str, Vec<u8>)]) -> Vec<(&'static str, &'a [u8])> {
    files.iter().map(|(n, d)| (*n, d.as_slice())).collect()
}

/// Put every depot version on the CDN.
pub fn publish(cdn: &FakeCdn) {
    cdn.publish(501, 5011, &KEY, REQUEST_CODE, &borrowed(&game_v1()));
    cdn.publish(501, 5012, &KEY, REQUEST_CODE, &borrowed(&game_beta()));
    cdn.publish(502, 5021, &KEY, REQUEST_CODE, &borrowed(&windows_files()));
    cdn.publish(503, 5031, &KEY, REQUEST_CODE, &borrowed(&dlc_files()));
    cdn.publish(521, 5211, &KEY, REQUEST_CODE, &borrowed(&ubi_files()));
    cdn.publish(522, 5221, &KEY, REQUEST_CODE, &borrowed(&launcher_files()));
    cdn.publish(523, 5231, &KEY, REQUEST_CODE, &borrowed(&redist_files()));
    cdn.publish(
        524,
        5241,
        &KEY,
        REQUEST_CODE,
        &borrowed(&mac_redist_files()),
    );
}

/// Content servers (the fake CDN), manifest request codes and depot keys.
pub fn script_content(cm: &FakeCm, cdn_host: String) {
    cm.on_method(
        "ContentServerDirectory.GetServersForSteamPipe#1",
        move |_: CContentServerDirectoryGetServersForSteamPipeRequest| {
            Ok(CContentServerDirectoryGetServersForSteamPipeResponse {
                servers: vec![CContentServerDirectoryServerInfo {
                    r#type: Some("CDN".into()),
                    host: Some(cdn_host.clone()),
                    https_support: Some("none".into()),
                    ..Default::default()
                }],
                ..Default::default()
            })
        },
    );
    cm.on_method(
        "ContentServerDirectory.GetManifestRequestCode#1",
        |_: CContentServerDirectoryGetManifestRequestCodeRequest| {
            Ok(CContentServerDirectoryGetManifestRequestCodeResponse {
                manifest_request_code: Some(REQUEST_CODE),
            })
        },
    );
    cm.on_emsg(emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY, |req| {
        let r: CMsgClientGetDepotDecryptionKey = req.body().unwrap();
        let denied = r.depot_id() == NOT_INCLUDED;
        vec![Reply::to_job(
            emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY_RESPONSE,
            req,
            &CMsgClientGetDepotDecryptionKeyResponse {
                eresult: Some(if denied { 15 } else { 1 }),
                depot_id: r.depot_id,
                depot_encryption_key: (!denied).then(|| KEY.to_vec()),
            },
        )]
    });
}
