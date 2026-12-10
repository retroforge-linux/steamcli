//! PICS, Steam's product info service: licenses → package info (binary
//! KeyValues listing app ids) → app access tokens → app info (text
//! KeyValues, inline or over HTTPS for large entries).
//! Ported from SteamInRust's `client/src/pics.rs`.

use super::License;
use super::appinfo::{self, AppInfo};
use crate::Result;
use futures_util::stream::{self, StreamExt, TryStreamExt};
use net::{Connection, emsg};
use proto::{
    CMsgClientPicsAccessTokenRequest, CMsgClientPicsAccessTokenResponse,
    CMsgClientPicsProductInfoRequest, CMsgClientPicsProductInfoResponse,
    c_msg_client_pics_product_info_request::{AppInfo as AppRequest, PackageInfo},
};
use sha1::{Digest, Sha1};
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::fmt::Write;
use std::io::Read;
use std::net::Ipv4Addr;
use std::time::Duration;

/// Packages per product info request.
const PACKAGE_BATCH: usize = 500;
/// Apps per access token request.
const TOKEN_BATCH: usize = 500;
/// Apps per product info request.
const APP_BATCH: usize = 200;
/// Product info requests in flight at once.
const APP_REQUESTS_IN_FLIGHT: usize = 4;
/// HTTP app info downloads at once.
const HTTP_IN_FLIGHT: usize = 8;
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// Real app info is a few MiB at most; these bound memory (×HTTP_IN_FLIGHT).
const MAX_COMPRESSED_BYTES: usize = 8 * 1024 * 1024;
const MAX_DECOMPRESSED_BYTES: usize = 32 * 1024 * 1024;
const SHA1_LEN: usize = 20;

/// The app ids in these licenses' packages.
pub(crate) async fn package_apps(conn: &Connection, licenses: &[License]) -> Result<BTreeSet<u32>> {
    let mut out = BTreeSet::new();
    for chunk in licenses.chunks(PACKAGE_BATCH) {
        let req = CMsgClientPicsProductInfoRequest {
            packages: chunk
                .iter()
                .map(|l| PackageInfo {
                    packageid: Some(l.package_id),
                    access_token: Some(l.access_token),
                })
                .collect(),
            ..Default::default()
        };
        for resp in product_info(conn, &req).await? {
            for pkg in resp.packages {
                out.extend(package_buffer_apps(
                    pkg.buffer.as_deref().unwrap_or_default(),
                ));
            }
        }
    }
    Ok(out)
}

/// A package buffer is a u32 package id followed by binary KeyValues:
/// `{ "<id>" { "appids" { "0" <appid> … } } }`.
fn package_buffer_apps(buf: &[u8]) -> Vec<u32> {
    let Some(kv) = buf.get(4..).and_then(|b| vdf::binary::parse(b).ok()) else {
        return Vec::new();
    };
    kv.iter()
        .filter_map(|(_, pkg)| pkg.get("appids")?.as_obj())
        .flat_map(|apps| apps.iter().filter_map(|(_, a)| a.as_str()?.parse().ok()))
        .collect()
}

/// Access tokens for the apps that need one (owned, non-public info).
pub(crate) async fn app_tokens(conn: &Connection, ids: &[u32]) -> Result<HashMap<u32, u64>> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(TOKEN_BATCH) {
        let req = CMsgClientPicsAccessTokenRequest {
            appids: chunk.to_vec(),
            packageids: vec![],
        };
        let reply = conn
            .request(emsg::CLIENT_PICS_ACCESS_TOKEN_REQUEST, &req)
            .await?;
        let resp: CMsgClientPicsAccessTokenResponse = reply.body()?;
        out.extend(
            resp.app_access_tokens
                .iter()
                .map(|t| (t.appid(), t.access_token())),
        );
    }
    Ok(out)
}

/// What [`app_infos`] found.
#[derive(Debug, Default)]
pub(crate) struct Fetched {
    pub apps: Vec<AppInfo>,
    /// Known to Steam, but the info couldn't be fetched, verified or parsed.
    pub unreadable: Vec<u32>,
}

/// Large app info Steam serves over HTTP instead of inline.
struct Remote {
    id: u32,
    host: String,
    sha: Vec<u8>,
}

/// App info for `ids`. Apps Steam doesn't know are left out; apps whose
/// info can't be read are listed in [`Fetched::unreadable`].
pub(crate) async fn app_infos(
    conn: &Connection,
    ids: &[u32],
    tokens: &HashMap<u32, u64>,
) -> Result<Fetched> {
    let replies = request_apps(conn, ids, tokens).await?;
    let (mut fetched, remote) = split_replies(replies);
    if !remote.is_empty() {
        // Plain-http app info only when talking to a local test CM.
        let allow_local_http = conn.endpoint().starts_with("ws://");
        let http = http_client()?;
        let results: Vec<(u32, Option<AppInfo>)> = stream::iter(remote)
            .map(|r| fetch_remote(&http, r, allow_local_http))
            .buffer_unordered(HTTP_IN_FLIGHT)
            .collect()
            .await;
        for (id, app) in results {
            match app {
                Some(a) => fetched.apps.push(a),
                None => fetched.unreadable.push(id),
            }
        }
    }
    if !fetched.unreadable.is_empty() {
        tracing::warn!(
            code = "apps_unreadable",
            "skipped {} apps whose info could not be read: {:?}",
            fetched.unreadable.len(),
            fetched.unreadable
        );
    }
    Ok(fetched)
}

async fn request_apps(
    conn: &Connection,
    ids: &[u32],
    tokens: &HashMap<u32, u64>,
) -> Result<Vec<CMsgClientPicsProductInfoResponse>> {
    let requests = ids
        .chunks(APP_BATCH)
        .map(|chunk| CMsgClientPicsProductInfoRequest {
            apps: chunk
                .iter()
                .map(|&id| AppRequest {
                    appid: Some(id),
                    access_token: tokens.get(&id).copied(),
                    only_public_obsolete: None,
                })
                .collect(),
            ..Default::default()
        });
    let replies: Vec<Vec<_>> = stream::iter(requests)
        .map(|req| async move { product_info(conn, &req).await })
        .buffer_unordered(APP_REQUESTS_IN_FLIGHT)
        .try_collect()
        .await?;
    Ok(replies.into_iter().flatten().collect())
}

/// Parse inline app info; collect what must be fetched over HTTP.
fn split_replies(replies: Vec<CMsgClientPicsProductInfoResponse>) -> (Fetched, Vec<Remote>) {
    let mut fetched = Fetched::default();
    let mut remote = Vec::new();
    for resp in replies {
        let host = resp.http_host.filter(|h| !h.is_empty());
        for app in resp.apps {
            let id = app.appid();
            match (app.buffer.filter(|b| !b.is_empty()), &host, app.sha) {
                (Some(buf), _, _) => {
                    let text = String::from_utf8_lossy(&buf);
                    match appinfo::parse(id, &text) {
                        Some(a) => fetched.apps.push(a),
                        None => {
                            tracing::debug!("app {id}: {}", appinfo::why_unreadable(&text));
                            fetched.unreadable.push(id);
                        }
                    }
                }
                (None, Some(h), Some(sha)) => remote.push(Remote {
                    id,
                    host: h.clone(),
                    sha,
                }),
                _ => tracing::debug!("app {id}: Steam sent no info"),
            }
        }
    }
    (fetched, remote)
}

/// One request; Steam may answer in several parts (`response_pending`).
async fn product_info(
    conn: &Connection,
    req: &CMsgClientPicsProductInfoRequest,
) -> Result<Vec<CMsgClientPicsProductInfoResponse>> {
    let pending = |p: &net::Packet| {
        p.body::<CMsgClientPicsProductInfoResponse>()
            .map(|r| r.response_pending())
            .unwrap_or(false)
    };
    let replies = conn
        .request_many(emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST, req, |p| !pending(p))
        .await?;
    replies.iter().map(|p| Ok(p.body()?)).collect()
}

fn http_client() -> Result<reqwest::Client> {
    net::ensure_crypto_provider();
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        // The URL is checked before the request; a redirect would skip that.
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| crate::Error::Net(net::Error::from(e)))
}

/// Fetch and verify one app's info against the SHA-1 the CM sent.
async fn fetch_remote(
    http: &reqwest::Client,
    r: Remote,
    allow_local_http: bool,
) -> (u32, Option<AppInfo>) {
    let id = r.id;
    let text = fetch_text(http, &r, allow_local_http).await;
    (id, text.and_then(|t| appinfo::parse(id, &t)))
}

/// One app's whole app info as Steam's text KeyValues (`"appinfo" { ... }`), inline or over
/// HTTP, checked against its SHA-1. For callers that need fields [`AppInfo`] leaves out (a
/// running game's controller configurations). `None` when Steam doesn't know the app.
pub async fn app_info_text(conn: &Connection, app_id: u32) -> Result<Option<String>> {
    let tokens = app_tokens(conn, &[app_id]).await?;
    // One app: no batching stream (its borrowed futures aren't Send in a spawned task).
    let req = CMsgClientPicsProductInfoRequest {
        apps: vec![AppRequest {
            appid: Some(app_id),
            access_token: tokens.get(&app_id).copied(),
            only_public_obsolete: None,
        }],
        ..Default::default()
    };
    for resp in product_info(conn, &req).await? {
        let host = resp.http_host.filter(|h| !h.is_empty());
        let Some(app) = resp.apps.into_iter().find(|a| a.appid() == app_id) else {
            continue;
        };
        if let Some(buf) = app.buffer.filter(|b| !b.is_empty()) {
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
        let (Some(host), Some(sha)) = (host, app.sha) else {
            return Ok(None);
        };
        let allow_local_http = conn.endpoint().starts_with("ws://");
        let remote = Remote {
            id: app_id,
            host,
            sha,
        };
        return Ok(fetch_text(&http_client()?, &remote, allow_local_http).await);
    }
    Ok(None)
}

/// Download and verify one app's remote app info text.
async fn fetch_text(http: &reqwest::Client, r: &Remote, allow_local_http: bool) -> Option<String> {
    let Some(url) = app_info_url(r, allow_local_http) else {
        tracing::warn!(
            code = "app_info_unavailable",
            "app {}: refusing app info location {:?}",
            r.id,
            r.host
        );
        return None;
    };
    let bytes = match download(http, &url).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(
                code = "app_info_unavailable",
                "app {}: cannot fetch app info: {e}",
                r.id
            );
            return None;
        }
    };
    let Some(text) = decode_and_verify(&bytes, &r.sha) else {
        tracing::warn!(
            code = "app_info_unavailable",
            "app {}: app info failed its checksum",
            r.id
        );
        return None;
    };
    Some(text)
}

/// `https://<host>/appinfo/<id>/sha/<sha>.txt.gz`. Hosts on this machine or
/// the local network are refused, except plain http to this machine when
/// `allow_local_http` (tests against a local CM).
fn app_info_url(r: &Remote, allow_local_http: bool) -> Option<String> {
    if r.sha.len() != SHA1_LEN || !is_valid_http_host(&r.host) {
        return None;
    }
    let name = r.host.split_once(':').map_or(r.host.as_str(), |(h, _)| h);
    let scheme = if allow_local_http && is_loopback(name) {
        "http"
    } else if is_internal(name) {
        return None;
    } else {
        "https"
    };
    let sha_hex = r.sha.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    });
    Some(format!(
        "{scheme}://{}/appinfo/{}/sha/{sha_hex}.txt.gz",
        r.host, r.id
    ))
}

#[derive(Debug, thiserror::Error)]
enum DownloadError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("larger than {} MiB", MAX_COMPRESSED_BYTES / (1024 * 1024))]
    TooLarge,
}

async fn download(
    http: &reqwest::Client,
    url: &str,
) -> std::result::Result<Vec<u8>, DownloadError> {
    let mut resp = http.get(url).send().await?.error_for_status()?;
    if resp
        .content_length()
        .is_some_and(|len| len > MAX_COMPRESSED_BYTES as u64)
    {
        return Err(DownloadError::TooLarge);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = resp.chunk().await? {
        if bytes.len() + chunk.len() > MAX_COMPRESSED_BYTES {
            return Err(DownloadError::TooLarge);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

/// `host` or `host:port`: letters, digits, dots and dashes only.
fn is_valid_http_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 255 {
        return false;
    }
    let name = match host.split_once(':') {
        Some((h, port)) => {
            if !port.bytes().all(|b| b.is_ascii_digit())
                || port.parse::<u16>().ok().is_none_or(|p| p == 0)
            {
                return false;
            }
            h
        }
        None => host,
    };
    name.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

fn is_loopback(name: &str) -> bool {
    matches!(name, "127.0.0.1" | "localhost")
}

/// This machine or a private/link-local network (IPv4 literals and
/// `localhost`; the host check already rules out IPv6 literals).
fn is_internal(name: &str) -> bool {
    match name.parse::<Ipv4Addr>() {
        Ok(ip) => {
            ip.is_loopback()
                || ip.is_private()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
        }
        Err(_) => name == "localhost" || name.ends_with(".localhost"),
    }
}

/// Gunzip (size-capped) and check the SHA-1, which Steam computes over the
/// text without its trailing NUL (some servers hash the file as served).
fn decode_and_verify(bytes: &[u8], sha: &[u8]) -> Option<String> {
    let decoded: Cow<[u8]> = if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes)
            .take(MAX_DECOMPRESSED_BYTES as u64 + 1)
            .read_to_end(&mut out)
            .ok()?;
        if out.len() > MAX_DECOMPRESSED_BYTES {
            return None;
        }
        Cow::Owned(out)
    } else {
        Cow::Borrowed(bytes)
    };
    let text = decoded.strip_suffix(b"\0").unwrap_or(&decoded);
    let matches = [text, &decoded[..], bytes]
        .iter()
        .any(|b| Sha1::digest(b).as_slice() == sha);
    if !matches {
        return None;
    }
    Some(match String::from_utf8(decoded.into_owned()) {
        Ok(s) => s,
        Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(data).unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn accepts_only_plain_hosts() {
        for good in [
            "clientconfig.akamai.steamstatic.com",
            "cache.local:8443",
            "127.0.0.1:443",
        ] {
            assert!(is_valid_http_host(good), "{good}");
        }
        for bad in [
            "",
            "evil.com/../x",
            "user:pass@evil.com",
            "evil.com?q=1",
            "evil.com#f",
            "evil..com",
            ".evil.com",
            "-evil.com",
            "evil.com:0",
            "evil.com:99999",
            "evil.com:80:80",
            "evil.com:",
        ] {
            assert!(!is_valid_http_host(bad), "{bad}");
        }
    }

    #[test]
    fn app_info_urls_avoid_local_hosts() {
        let remote = |host: &str| Remote {
            id: 440,
            host: host.into(),
            sha: vec![0xab; 20],
        };
        let url = app_info_url(&remote("cdn.steamstatic.com"), false).unwrap();
        assert_eq!(
            url,
            format!(
                "https://cdn.steamstatic.com/appinfo/440/sha/{}.txt.gz",
                "ab".repeat(20)
            )
        );
        for internal in [
            "127.0.0.1:80",
            "localhost",
            "10.0.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "a.localhost",
        ] {
            assert!(
                app_info_url(&remote(internal), false).is_none(),
                "{internal}"
            );
        }
        let local = app_info_url(&remote("127.0.0.1:8080"), true).unwrap();
        assert!(local.starts_with("http://127.0.0.1:8080/"), "{local}");
        assert!(
            app_info_url(&remote("10.0.0.1"), true).is_none(),
            "only this machine"
        );
        assert!(
            app_info_url(&remote("127.0.0.1.evil.com"), true)
                .unwrap()
                .starts_with("https://")
        );
        let mut short = remote("cdn.steamstatic.com");
        short.sha.pop();
        assert!(app_info_url(&short, false).is_none());
    }

    #[test]
    fn split_replies_sorts_inline_remote_and_unreadable() {
        use proto::c_msg_client_pics_product_info_response::AppInfo as AppReply;
        let reply = |id, buffer: Option<&str>, sha: Option<Vec<u8>>| AppReply {
            appid: Some(id),
            buffer: buffer.map(|b| b.as_bytes().to_vec()),
            sha,
            ..Default::default()
        };
        let resp = CMsgClientPicsProductInfoResponse {
            apps: vec![
                reply(1, Some(r#""appinfo" { "common" { "name" "One" } }"#), None),
                reply(2, Some("garbage {"), None),
                reply(3, None, Some(vec![1; 20])),
                reply(4, None, None),
            ],
            http_host: Some("cdn.example".into()),
            ..Default::default()
        };

        let (fetched, remote) = split_replies(vec![resp]);

        assert_eq!(fetched.apps[0].name, "One");
        assert_eq!(fetched.unreadable, vec![2]);
        assert_eq!(remote.iter().map(|r| r.id).collect::<Vec<_>>(), vec![3]);
    }

    #[test]
    fn refuses_decompression_bombs() {
        let bomb = gzip(&vec![0; MAX_DECOMPRESSED_BYTES + 1]);
        let sha: [u8; 20] = Sha1::digest(&bomb).into();

        assert!(bomb.len() < 1024 * 1024, "small on the wire");
        assert!(decode_and_verify(&bomb, &sha).is_none());
    }

    #[test]
    fn verifies_the_checksum() {
        let text = b"\"appinfo\" { }\n";
        let gz = gzip(&[&text[..], b"\0"].concat());
        let sha: [u8; 20] = Sha1::digest(text).into();

        assert_eq!(
            decode_and_verify(&gz, &sha).unwrap().trim_end_matches('\0'),
            "\"appinfo\" { }\n"
        );
        let gz_sha: [u8; 20] = Sha1::digest(&gz).into();
        assert!(
            decode_and_verify(&gz, &gz_sha).is_some(),
            "hash of the file as served"
        );
        assert!(decode_and_verify(text, &sha).is_some(), "not compressed");
        let mut wrong = sha;
        wrong[0] ^= 1;
        assert!(decode_and_verify(&gz, &wrong).is_none());
        assert!(
            decode_and_verify(&gz[..gz.len() - 4], &sha).is_none(),
            "truncated"
        );
    }

    #[test]
    fn reads_app_ids_from_package_buffers() {
        assert!(package_buffer_apps(&[]).is_empty());
        assert!(
            package_buffer_apps(&[1, 2, 3, 4, 5]).is_empty(),
            "not KeyValues"
        );
    }
}
