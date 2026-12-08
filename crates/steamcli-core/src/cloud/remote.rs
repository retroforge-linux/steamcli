//! Steam Cloud over the CM (file lists, transfer grants, upload batches)
//! and HTTP (the files themselves, from and to the storage hosts Steam
//! names).

use super::diff::Sha;
use super::local::MAX_FILE;
use crate::{Error, Result};
use net::Connection;
use proto::{
    CCloudBeginAppUploadBatchRequest, CCloudBeginAppUploadBatchResponse,
    CCloudClientBeginFileUploadRequest, CCloudClientBeginFileUploadResponse,
    CCloudClientCommitFileUploadRequest, CCloudClientCommitFileUploadResponse,
    CCloudClientDeleteFileRequest, CCloudClientDeleteFileResponse, CCloudClientFileDownloadRequest,
    CCloudClientFileDownloadResponse, CCloudClientGetAppQuotaUsageRequest,
    CCloudClientGetAppQuotaUsageResponse, CCloudCompleteAppUploadBatchRequest,
    CCloudCompleteAppUploadBatchResponse, CCloudGetAppFileChangelistRequest,
    CCloudGetAppFileChangelistResponse, ClientCloudFileUploadBlockDetails,
};
use serde::Serialize;
use std::io::Read;
use std::net::IpAddr;

/// `ECloudStoragePersistState`.
const PERSISTED: i32 = 0;
const FORGOTTEN: i32 = 1;
const DELETED: i32 = 2;
/// `EHTTPMethod`.
const HTTP_POST: i32 = 3;
const HTTP_PUT: i32 = 4;
const ERESULT_OK: u32 = 1;
const ERESULT_FAIL: u32 = 2;
/// Upload replies carry nothing steamcli needs.
const REPLY_LIMIT: u64 = 1 << 20;

/// A file in the Cloud.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteFile {
    pub name: String,
    pub sha: Sha,
    pub size: u64,
    /// Unix seconds.
    pub time: u64,
}

/// The app's files in the Cloud.
#[derive(Debug, Default)]
pub struct Listing {
    pub files: Vec<RemoteFile>,
    /// Taken out of the Cloud but meant to stay on each computer.
    pub forgotten: Vec<String>,
    /// Listed in a way steamcli can't use (name, why): left alone, and
    /// never taken as deleted.
    pub unreadable: Vec<(String, String)>,
    /// Some names couldn't be told: a file missing from the list may still
    /// be in the Cloud.
    pub incomplete: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Quota {
    pub files: u32,
    pub bytes: u64,
    pub max_files: u32,
    pub max_bytes: u64,
}

pub async fn listing(conn: &Connection, app_id: u32) -> Result<Listing> {
    let r: CCloudGetAppFileChangelistResponse = conn
        .call(
            "Cloud.GetAppFileChangelist#1",
            &CCloudGetAppFileChangelistRequest {
                appid: Some(app_id),
                synced_change_number: None,
            },
        )
        .await?;
    if r.is_only_delta() {
        return Err(Error::Cloud("Steam sent a partial file list".into()));
    }
    Ok(classify(&r))
}

/// Files kept, forgotten (deleted ones are left out) and unusable.
fn classify(r: &CCloudGetAppFileChangelistResponse) -> Listing {
    let mut out = Listing::default();
    for f in &r.files {
        let prefix = match f.path_prefix_index {
            None => Some(""),
            Some(i) => r.path_prefixes.get(i as usize).map(String::as_str),
        };
        let Some(prefix) = prefix else {
            out.incomplete = true;
            let why = "its folder is missing from Steam's list".to_string();
            out.unreadable.push((f.file_name().to_string(), why));
            continue;
        };
        let name = with_prefix(prefix, f.file_name());
        match (
            f.persist_state.unwrap_or(PERSISTED),
            <Sha>::try_from(f.sha_file()),
        ) {
            (PERSISTED, Ok(sha)) => out.files.push(RemoteFile {
                name,
                sha,
                size: u64::from(f.raw_file_size()),
                time: f.time_stamp(),
            }),
            (PERSISTED, Err(_)) => out.unreadable.push((name, "no usable checksum".into())),
            (FORGOTTEN, _) => out.forgotten.push(name),
            (DELETED, _) => {}
            (state, _) => out
                .unreadable
                .push((name, format!("unknown state {state}"))),
        }
    }
    out
}

/// A prefix (`%GameInstall%saves/`) and a file name joined into a Cloud name.
fn with_prefix(prefix: &str, file: &str) -> String {
    if prefix.is_empty() || prefix.ends_with(['/', '%']) || file.starts_with('/') {
        format!("{prefix}{file}")
    } else {
        format!("{prefix}/{file}")
    }
}

pub async fn quota(conn: &Connection, app_id: u32) -> Result<Quota> {
    let r: CCloudClientGetAppQuotaUsageResponse = conn
        .call(
            "Cloud.ClientGetAppQuotaUsage#1",
            &CCloudClientGetAppQuotaUsageRequest {
                appid: Some(app_id),
            },
        )
        .await?;
    Ok(Quota {
        files: r.existing_files(),
        bytes: r.existing_bytes(),
        max_files: r.max_num_files(),
        max_bytes: r.max_num_bytes(),
    })
}

/// A file's content, checked against its SHA-1.
pub async fn download(
    conn: &Connection,
    http: &reqwest::Client,
    app_id: u32,
    name: &str,
) -> Result<Vec<u8>> {
    let r: CCloudClientFileDownloadResponse = conn
        .call(
            "Cloud.ClientFileDownload#1",
            &CCloudClientFileDownloadRequest {
                appid: Some(app_id),
                filename: Some(name.to_string()),
                ..Default::default()
            },
        )
        .await?;
    if r.encrypted() {
        return Err(Error::Cloud(format!(
            "{name:?} is encrypted, which steamcli can't read"
        )));
    }
    let (size, raw) = (u64::from(r.file_size()), u64::from(r.raw_file_size()));
    if size.max(raw) > MAX_FILE {
        return Err(Error::Cloud(format!(
            "{name:?} is bigger than {} MiB",
            MAX_FILE >> 20
        )));
    }
    let headers = r.request_headers.iter().map(|h| (h.name(), h.value()));
    let req = with_headers(
        http.get(url(
            r.url_host(),
            r.url_path(),
            r.use_https(),
            local_http(conn),
        )?),
        headers,
    );
    let body = send(req, name, size).await?;
    let data = if r.raw_file_size() == r.file_size() {
        body
    } else {
        unzip(&body, u64::from(r.raw_file_size()))
            .map_err(|e| Error::Cloud(format!("unpacking {name:?}: {e}")))?
    };
    if sha1(&data).as_slice() != r.sha_file() {
        return Err(Error::Cloud(format!(
            "{name:?} arrived damaged (checksum mismatch)"
        )));
    }
    Ok(data)
}

/// Steam keeps bigger files zipped; the one entry is the file.
fn unzip(body: &[u8], size: u64) -> std::io::Result<Vec<u8>> {
    let mut zip =
        zip::ZipArchive::new(std::io::Cursor::new(body)).map_err(std::io::Error::other)?;
    if zip.len() != 1 {
        return Err(std::io::Error::other("not a single file"));
    }
    let entry = zip.by_index(0).map_err(std::io::Error::other)?;
    if entry.size() != size {
        return Err(std::io::Error::other("unexpected size"));
    }
    let mut out = Vec::new();
    // No more than announced: a damaged or hostile archive can't fill memory.
    entry.take(size.saturating_add(1)).read_to_end(&mut out)?;
    if out.len() as u64 != size {
        return Err(std::io::Error::other("unexpected size"));
    }
    Ok(out)
}

/// Starts uploads and deletions; returns the batch id.
pub async fn begin_batch(
    conn: &Connection,
    app_id: u32,
    uploads: &[String],
    deletes: &[String],
) -> Result<u64> {
    let r: CCloudBeginAppUploadBatchResponse = conn
        .call(
            "Cloud.BeginAppUploadBatch#1",
            &CCloudBeginAppUploadBatchRequest {
                appid: Some(app_id),
                machine_name: Some(machine_name()),
                files_to_upload: uploads.to_vec(),
                files_to_delete: deletes.to_vec(),
                ..Default::default()
            },
        )
        .await?;
    Ok(r.batch_id())
}

pub async fn complete_batch(conn: &Connection, app_id: u32, batch: u64, ok: bool) -> Result<()> {
    let _: CCloudCompleteAppUploadBatchResponse = conn
        .call(
            "Cloud.CompleteAppUploadBatchBlocking#1",
            &CCloudCompleteAppUploadBatchRequest {
                appid: Some(app_id),
                batch_id: Some(batch),
                batch_eresult: Some(if ok { ERESULT_OK } else { ERESULT_FAIL }),
            },
        )
        .await?;
    Ok(())
}

/// One file to upload.
pub struct Upload<'a> {
    pub name: &'a str,
    pub data: &'a [u8],
    /// Unix seconds.
    pub time: u64,
}

pub async fn upload(
    conn: &Connection,
    http: &reqwest::Client,
    app_id: u32,
    batch: u64,
    file: &Upload<'_>,
) -> Result<()> {
    let size = u32::try_from(file.data.len())
        .map_err(|_| Error::Cloud(format!("{:?} is too big for Steam Cloud", file.name)))?;
    let sha = sha1(file.data).to_vec();
    let begin: CCloudClientBeginFileUploadResponse = conn
        .call(
            "Cloud.ClientBeginFileUpload#1",
            &CCloudClientBeginFileUploadRequest {
                appid: Some(app_id),
                file_size: Some(size),
                raw_file_size: Some(size),
                file_sha: Some(sha.clone()),
                time_stamp: Some(file.time),
                filename: Some(file.name.to_string()),
                can_encrypt: Some(false),
                upload_batch_id: Some(batch),
                ..Default::default()
            },
        )
        .await?;
    let sent = send_blocks(http, &begin.block_requests, file, local_http(conn)).await;
    let commit: CCloudClientCommitFileUploadResponse = conn
        .call(
            "Cloud.ClientCommitFileUpload#1",
            &CCloudClientCommitFileUploadRequest {
                transfer_succeeded: Some(sent.is_ok()),
                appid: Some(app_id),
                file_sha: Some(sha),
                filename: Some(file.name.to_string()),
            },
        )
        .await?;
    sent?;
    if !commit.file_committed() {
        return Err(Error::Cloud(format!("Steam didn't keep {:?}", file.name)));
    }
    Ok(())
}

async fn send_blocks(
    http: &reqwest::Client,
    blocks: &[ClientCloudFileUploadBlockDetails],
    file: &Upload<'_>,
    local_http: bool,
) -> Result<()> {
    for b in blocks {
        let method = match b.http_method() {
            HTTP_PUT => reqwest::Method::PUT,
            HTTP_POST => reqwest::Method::POST,
            m => return Err(Error::Cloud(format!("unexpected upload method {m}"))),
        };
        let body = match &b.explicit_body_data {
            Some(explicit) => explicit.clone(),
            None => block(file.data, b.block_offset(), b.block_length())
                .ok_or_else(|| Error::Cloud(format!("bad upload block for {:?}", file.name)))?
                .to_vec(),
        };
        let req = http
            .request(
                method,
                url(b.url_host(), b.url_path(), b.use_https(), local_http)?,
            )
            .body(body);
        let headers = b.request_headers.iter().map(|h| (h.name(), h.value()));
        send(with_headers(req, headers), file.name, REPLY_LIMIT).await?;
    }
    Ok(())
}

fn block(data: &[u8], offset: u64, len: u32) -> Option<&[u8]> {
    let start = usize::try_from(offset).ok()?;
    data.get(start..start.checked_add(len as usize)?)
}

pub async fn delete(conn: &Connection, app_id: u32, batch: u64, name: &str) -> Result<()> {
    let _: CCloudClientDeleteFileResponse = conn
        .call(
            "Cloud.ClientDeleteFile#1",
            &CCloudClientDeleteFileRequest {
                appid: Some(app_id),
                filename: Some(name.to_string()),
                is_explicit_delete: Some(true),
                upload_batch_id: Some(batch),
            },
        )
        .await?;
    Ok(())
}

/// The response body, of at most `limit` bytes.
async fn send(req: reqwest::RequestBuilder, name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut resp = req
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(|e| transfer(name, e))?;
    let too_big = || Error::Cloud(format!("{name:?}: the storage host sent too much"));
    if resp.content_length().is_some_and(|n| n > limit) {
        return Err(too_big());
    }
    let mut body = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| transfer(name, e))? {
        if (body.len() + chunk.len()) as u64 > limit {
            return Err(too_big());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The request with the headers Steam asks for, except those that would
/// change how it is sent.
fn with_headers<'a>(
    mut req: reqwest::RequestBuilder,
    headers: impl Iterator<Item = (&'a str, &'a str)>,
) -> reqwest::RequestBuilder {
    const RESERVED: &[&str] = &[
        "host",
        "content-length",
        "transfer-encoding",
        "connection",
        "upgrade",
        "te",
        "trailer",
        "keep-alive",
        "proxy-authorization",
        "proxy-connection",
    ];
    for (name, value) in headers {
        if !RESERVED.iter().any(|r| r.eq_ignore_ascii_case(name)) {
            req = req.header(name, value);
        }
    }
    req
}

/// The error without the URL (it may carry Steam's access token).
fn transfer(name: &str, e: reqwest::Error) -> Error {
    Error::Cloud(format!("transferring {name:?}: {}", e.without_url()))
}

/// Talking to a local fake CM (tests): its storage hosts are on this
/// machine, over plain http.
fn local_http(conn: &Connection) -> bool {
    conn.endpoint().starts_with("ws://")
}

/// HTTPS to a host name. Steam names the hosts, so nothing else: no
/// addresses, no user names, nothing but a host (and port). With
/// `local_http` (tests), only this machine, plain http or not.
fn url(host: &str, path: &str, https: bool, local_http: bool) -> Result<reqwest::Url> {
    let refuse = || Error::Cloud(format!("refusing to transfer via {host:?}"));
    if host.is_empty() || host.contains(['/', '?', '#', '@', '\\', ' ']) {
        return Err(refuse());
    }
    let scheme = if https { "https" } else { "http" };
    let slash = if path.starts_with('/') { "" } else { "/" };
    let url =
        reqwest::Url::parse(&format!("{scheme}://{host}{slash}{path}")).map_err(|_| refuse())?;
    let name = url.host_str().unwrap_or_default();
    let ip = name.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    let local = name == "localhost" || ip.is_some_and(|ip| ip.is_loopback());
    let plain = url.username().is_empty() && url.password().is_none();
    let allowed = if local_http {
        local
    } else {
        https && ip.is_none() && !local
    };
    (plain && allowed).then_some(url).ok_or_else(refuse)
}

pub fn sha1(data: &[u8]) -> Sha {
    use sha1::{Digest, Sha1};
    Sha1::digest(data).into()
}

/// This computer's name, shown on Steam's Cloud pages.
fn machine_name() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_string())
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "steamcli".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn names_from_prefixes() {
        assert_eq!(
            with_prefix("%GameInstall%saves/", "1.sav"),
            "%GameInstall%saves/1.sav"
        );
        assert_eq!(
            with_prefix("%GameInstall%saves", "1.sav"),
            "%GameInstall%saves/1.sav"
        );
        assert_eq!(with_prefix("%GameInstall%", "1.sav"), "%GameInstall%1.sav");
        assert_eq!(with_prefix("", "api.dat"), "api.dat");
    }

    #[test]
    fn https_except_locally() {
        let ok = |host: &str, https: bool, local: bool| {
            url(host, "/a", https, local).map(|u| u.to_string())
        };
        assert_eq!(ok("h.example", true, false).unwrap(), "https://h.example/a");
        assert_eq!(
            ok("127.0.0.1:8080", false, true).unwrap(),
            "http://127.0.0.1:8080/a"
        );
        assert_eq!(
            ok("[::1]:8080", false, true).unwrap(),
            "http://[::1]:8080/a"
        );
        assert_eq!(url("localhost", "a", false, true).unwrap().path(), "/a");
        for (host, https, local) in [
            ("h.example", false, false),
            ("", true, false),
            ("127.0.0.1:8080", false, false),
            ("127.0.0.1:8080", true, false),
            ("localhost", true, false),
            ("h.example", true, true),
            ("127.0.0.1:x@evil.com", false, true),
            ("127.0.0.1:@evil.com", false, true),
            ("127.0.0.1.evil.com", false, true),
            ("evil.com/127.0.0.1", false, true),
            ("10.0.0.1", true, false),
            ("169.254.169.254", true, false),
            ("[fe80::1]", true, false),
            ("h.example?x", true, false),
        ] {
            assert!(
                url(host, "/a", https, local).is_err(),
                "{host} {https} {local}"
            );
        }
    }

    #[test]
    fn listings_keep_what_they_cannot_use_apart() {
        use proto::CCloudAppFileInfo;
        let file =
            |name: &str, prefix: Option<u32>, state: Option<i32>, sha: Vec<u8>| CCloudAppFileInfo {
                file_name: Some(name.into()),
                sha_file: Some(sha),
                path_prefix_index: prefix,
                persist_state: state,
                ..Default::default()
            };
        let r = CCloudGetAppFileChangelistResponse {
            path_prefixes: vec!["%GameInstall%saves/".into()],
            files: vec![
                file("1.sav", Some(0), None, vec![1; 20]),
                file("api.dat", None, Some(PERSISTED), vec![2; 20]),
                file("bad.sav", Some(0), None, vec![3; 4]),
                file("lost.sav", Some(7), None, vec![4; 20]),
                file("old.sav", Some(0), Some(FORGOTTEN), vec![5; 20]),
                file("gone.sav", Some(0), Some(DELETED), vec![6; 20]),
                file("new.sav", Some(0), Some(9), vec![7; 20]),
            ],
            ..Default::default()
        };
        let l = classify(&r);
        assert!(l.incomplete);
        let names: Vec<&str> = l.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["%GameInstall%saves/1.sav", "api.dat"]);
        assert_eq!(l.forgotten, ["%GameInstall%saves/old.sav"]);
        let unreadable: Vec<&str> = l.unreadable.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            unreadable,
            [
                "%GameInstall%saves/bad.sav",
                "lost.sav",
                "%GameInstall%saves/new.sav"
            ]
        );
    }

    #[test]
    fn blocks_stay_inside_the_file() {
        let data = [1u8, 2, 3, 4];
        assert_eq!(block(&data, 1, 2), Some(&data[1..3]));
        assert_eq!(block(&data, 3, 2), None);
        assert_eq!(block(&data, u64::MAX, 1), None);
    }

    #[test]
    fn zipped_files() {
        let mut buf = std::io::Cursor::new(Vec::new());
        let mut w = zip::ZipWriter::new(&mut buf);
        w.start_file("f", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(b"hello hello hello").unwrap();
        w.finish().unwrap();
        let zipped = buf.into_inner();
        assert_eq!(unzip(&zipped, 17).unwrap(), b"hello hello hello");
        assert!(unzip(&zipped, 5).is_err(), "longer than announced");
        assert!(unzip(b"not a zip", 5).is_err());
    }
}
