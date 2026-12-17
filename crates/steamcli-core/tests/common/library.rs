//! A fake account library for the fake CM: two licenses and PICS answers.
//!
//! - package 100 (token 7): 440 TF2 (game), 441 TF2 Pack (dlc), 70 Half-Life
//!   (game, needs app token 1234, info served over HTTP), 50 Broken (HTTP,
//!   bad checksum), 999 (unknown to Steam), 500 Tiny Game and 600 Tiny DLC
//!   (installable, see `content.rs`)
//! - package 200 (no token): 440 again
//! - package 300 (expired): 10
//! - 10 Counter-Strike: not owned, public info only

use fakecm::{FakeCm, Reply};
use net::emsg;
use proto::c_msg_client_pics_product_info_request as request;
use proto::c_msg_client_pics_product_info_response as response;
use proto::*;
use sha1::{Digest, Sha1};
use std::io::Write;

pub const PACKAGE_TOKEN: u64 = 7;
/// Where the fake store's and app info's art is.
pub const ART: &str = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/";
pub const HALF_LIFE_TOKEN: u64 = 1234;

pub fn license_list() -> CMsgClientLicenseList {
    let license = |id, token| c_msg_client_license_list::License {
        package_id: Some(id),
        access_token: Some(token),
        ..Default::default()
    };
    CMsgClientLicenseList {
        eresult: Some(1),
        licenses: vec![
            license(100, PACKAGE_TOKEN),
            license(200, 0),
            // An ended free weekend: not owned any more.
            c_msg_client_license_list::License {
                flags: Some(0x08),
                ..license(300, 0)
            },
        ],
    }
}

fn app_text(id: u32) -> Option<String> {
    let (name, kind, extra) = match id {
        440 => (
            "Team Fortress 2",
            "Game",
            r#""oslist" "windows,linux"
               "header_image" { "english" "header.jpg" }
               "library_assets_full" { "library_capsule" { "image" { "english" "abc123/library_600x900.jpg" } }
                                       "library_logo" { "image" { "english" "def456/logo.png" } } } }
               "config" { "installdir" "Team Fortress 2" }
               "depots" { "441" { "config" { "oslist" "linux" } "manifests" { "public" { "gid" "11" "size" "2048" } } }
               "branches" { "public" { "buildid" "100" "timeupdated" "1700000000" } } }
               "ufs" { "quota" "1000" "maxnumfiles" "10" "#,
        ),
        441 => ("TF2 Pack", "DLC", r#""parent" "440""#),
        500 => ("Tiny Game", "Game", super::content::TINY_GAME),
        520 => ("Ubi Game", "Game", super::content::UBI_GAME),
        700 => ("Shared Redist", "Tool", super::content::SHARED_REDIST),
        600 => ("Tiny DLC", "DLC", r#""parent" "500""#),
        70 => ("Half-Life", "Game", r#""oslist" "windows""#),
        50 => ("Broken", "Game", ""),
        10 => ("Counter-Strike", "Game", ""),
        _ => return None,
    };
    Some(format!(
        "\"appinfo\" {{ \"appid\" \"{id}\" \"common\" {{ \"name\" \"{name}\" \"type\" \"{kind}\" {extra} }} }}\n\0"
    ))
}

/// Package buffer: u32 package id, then binary KeyValues listing app ids.
fn package_buffer(id: u32, apps: &[u32]) -> Vec<u8> {
    fn key(b: &mut Vec<u8>, kind: u8, k: &str) {
        b.push(kind);
        b.extend_from_slice(k.as_bytes());
        b.push(0);
    }
    let mut b = id.to_le_bytes().to_vec();
    key(&mut b, 0, &id.to_string());
    key(&mut b, 0, "appids");
    for (i, app) in apps.iter().enumerate() {
        key(&mut b, 2, &i.to_string());
        b.extend_from_slice(&(*app as i32).to_le_bytes());
    }
    b.extend_from_slice(&[8, 8, 8]);
    b
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

/// Steam hashes the text without its trailing NUL.
fn sha(text: &str) -> Vec<u8> {
    Sha1::digest(text.trim_end_matches('\0')).to_vec()
}

/// Serve `/appinfo/<id>/sha/<hex>.txt.gz` for the HTTP-only apps; returns
/// `host:port`.
async fn start_http() -> String {
    use axum::{Router, extract::Path, http::StatusCode, routing::get};
    let app = Router::new().route(
        "/appinfo/{id}/sha/{file}",
        get(|Path((id, _file)): Path<(u32, String)>| async move {
            match id {
                70 => Ok(gzip(app_text(70).unwrap().as_bytes())),
                // Not what the CM's hash promises.
                50 => Ok(gzip(br#""appinfo" { "common" { "name" "Tampered" } }"#)),
                _ => Err(StatusCode::NOT_FOUND),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    addr.to_string()
}

/// Answer PICS requests from the fake library.
pub async fn script_library(cm: &FakeCm) {
    script_tokens(cm);
    let http_host = start_http().await;
    cm.on_emsg(emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST, move |req| {
        let r: CMsgClientPicsProductInfoRequest = req.body().unwrap();
        let mut parts = Vec::new();
        if !r.packages.is_empty() {
            parts.push(CMsgClientPicsProductInfoResponse {
                packages: r.packages.iter().map(package_reply).collect(),
                ..Default::default()
            });
        }
        // One app per part: exercises `response_pending`.
        for a in &r.apps {
            parts.push(CMsgClientPicsProductInfoResponse {
                apps: app_reply(a).into_iter().collect(),
                http_host: Some(http_host.clone()),
                ..Default::default()
            });
        }
        let last = parts.len().saturating_sub(1);
        parts
            .into_iter()
            .enumerate()
            .map(|(i, mut p)| {
                p.response_pending = Some(i != last);
                Reply::to_job(emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE, req, &p)
            })
            .collect()
    });
}

fn package_reply(p: &request::PackageInfo) -> response::PackageInfo {
    let apps: &[u32] = match (p.packageid(), p.access_token()) {
        (100, PACKAGE_TOKEN) => &[440, 441, 70, 50, 999, 500, 600],
        (200, _) => &[440],
        (300, _) => &[10],
        _ => &[],
    };
    response::PackageInfo {
        packageid: p.packageid,
        buffer: (!apps.is_empty()).then(|| package_buffer(p.packageid(), apps)),
        ..Default::default()
    }
}

fn app_reply(a: &request::AppInfo) -> Option<response::AppInfo> {
    let id = a.appid();
    let text = app_text(id)?;
    let reply = |buffer, sha| response::AppInfo {
        appid: Some(id),
        buffer,
        sha,
        ..Default::default()
    };
    Some(match id {
        70 if a.access_token() != HALF_LIFE_TOKEN => reply(None, None),
        70 | 50 => reply(None, Some(sha(&text))),
        _ => reply(Some(text.into_bytes()), None),
    })
}

/// Access tokens: Half-Life needs one; Counter-Strike (not owned) is denied.
fn script_tokens(cm: &FakeCm) {
    cm.on_emsg(emsg::CLIENT_PICS_ACCESS_TOKEN_REQUEST, |req| {
        let r: CMsgClientPicsAccessTokenRequest = req.body().unwrap();
        let (owned, denied): (Vec<u32>, Vec<u32>) = r.appids.iter().partition(|&&id| id != 10);
        let token = |id| c_msg_client_pics_access_token_response::AppToken {
            appid: Some(id),
            access_token: Some(if id == 70 { HALF_LIFE_TOKEN } else { 0 }),
        };
        vec![Reply::to_job(
            emsg::CLIENT_PICS_ACCESS_TOKEN_RESPONSE,
            req,
            &CMsgClientPicsAccessTokenResponse {
                app_access_tokens: owned.into_iter().map(token).collect(),
                app_denied_tokens: denied,
                ..Default::default()
            },
        )]
    });
}

/// The store, as Steam's answers `StoreBrowse.GetItems`: Half-Life (70) is sold, with the portrait
/// Valve made for old games; TF2 (440) with a header; every other app is not sold. The countries
/// asked for go into `countries`.
pub fn script_store(cm: &FakeCm) -> std::sync::Arc<std::sync::Mutex<Vec<String>>> {
    let countries = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = countries.clone();
    cm.on_method(
        "StoreBrowse.GetItems#1",
        move |req: CStoreBrowseGetItemsRequest| {
            let country = req.context.as_ref().map(|c| c.country_code().to_string());
            seen.lock().unwrap().push(country.unwrap_or_default());
            let item = |id: u32| {
                let assets = |capsule: &str| store_item::Assets {
                    asset_url_format: Some(format!("steam/apps/{id}/${{FILENAME}}?t=9")),
                    library_capsule: Some(capsule.into()).filter(|c: &String| !c.is_empty()),
                    header: Some("store_header.jpg".into()),
                    ..Default::default()
                };
                match id {
                    70 => StoreItem {
                        appid: Some(70),
                        assets_without_overrides: Some(assets("portrait.png")),
                        ..Default::default()
                    },
                    440 => StoreItem {
                        appid: Some(440),
                        assets: Some(assets("")),
                        ..Default::default()
                    },
                    _ => StoreItem {
                        id: Some(id),
                        success: Some(15),
                        ..Default::default()
                    },
                }
            };
            Ok(CStoreBrowseGetItemsResponse {
                store_items: req.ids.iter().map(|i| item(i.appid())).collect(),
            })
        },
    );
    countries
}
