//! In-process fake Steam Cloud for tests. Answers the `Cloud.*` service
//! methods on a [`FakeCm`] and keeps file contents behind plain http on
//! 127.0.0.1, as Steam's storage hosts do: downloads and uploads are
//! granted over the CM, then go over HTTP (uploads in blocks). Downloads
//! can be served zipped (as Steam does for bigger files) or damaged.

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, put};
use fakecm::FakeCm;
use proto::*;
use sha1::{Digest, Sha1};
use std::collections::{BTreeMap, HashMap};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// Every transfer must carry this header, as Steam's grants require theirs.
const AUTH_HEADER: &str = "x-fake-cloud";
/// `EResult::FileNotFound`.
const FILE_NOT_FOUND: i32 = 9;
/// `EResult::Fail`.
const FAIL: i32 = 2;
const DELETED: i32 = 2;
const HTTP_PUT: i32 = 4;

/// A file in the fake Cloud.
#[derive(Debug, Clone)]
struct Stored {
    data: Vec<u8>,
    time: u64,
    deleted: bool,
}

/// An upload being received.
struct Pending {
    batch: u64,
    name: String,
    sha: Vec<u8>,
    time: u64,
    data: Vec<u8>,
}

/// What a client asked of an upload batch.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Batch {
    pub uploads: Vec<String>,
    pub deletes: Vec<String>,
    /// From `CompleteAppUploadBatchBlocking`, once completed.
    pub result: Option<u32>,
}

/// A file's name and how it was before a batch changed it.
type Before = (String, Option<Stored>);

#[derive(Default)]
struct Shared {
    host: String,
    files: Mutex<BTreeMap<String, Stored>>,
    /// Download token → body to serve.
    grants: Mutex<HashMap<u64, Vec<u8>>>,
    pending: Mutex<HashMap<u64, Pending>>,
    batches: Mutex<Vec<Batch>>,
    next_token: AtomicU64,
    zip: AtomicBool,
    tamper: AtomicBool,
    /// Completing a batch fails, and undoes it.
    fail_batches: AtomicBool,
    /// Batch id → what its files were before it (to undo it).
    undo: Mutex<HashMap<u64, Vec<Before>>>,
}

impl Shared {
    /// Change a file within a batch, keeping how it was.
    fn change(
        &self,
        batch: u64,
        name: &str,
        to: impl FnOnce(Option<&mut Stored>) -> Option<Stored>,
    ) {
        let mut files = self.files.lock().unwrap();
        let before = files.get(name).cloned();
        if let Some(new) = to(files.get_mut(name)) {
            files.insert(name.to_string(), new);
        }
        let mut undo = self.undo.lock().unwrap();
        undo.entry(batch)
            .or_default()
            .push((name.to_string(), before));
    }

    fn undo(&self, batch: u64) {
        let changes = self.undo.lock().unwrap().remove(&batch).unwrap_or_default();
        let mut files = self.files.lock().unwrap();
        for (name, before) in changes.into_iter().rev() {
            match before {
                Some(f) => files.insert(name, f),
                None => files.remove(&name),
            };
        }
    }
}

pub struct FakeCloud {
    shared: Arc<Shared>,
}

impl FakeCloud {
    /// Serve files over http and answer the Cloud methods on `cm`.
    pub async fn start(cm: &FakeCm) -> FakeCloud {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let shared = Arc::new(Shared {
            host: listener.local_addr().unwrap().to_string(),
            ..Shared::default()
        });
        let app = Router::new()
            .route("/dl/{token}", get(serve))
            .route("/ul/{token}/{offset}", put(receive))
            .with_state(shared.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        script(cm, &shared);
        FakeCloud { shared }
    }

    /// Put a file in the Cloud (as another computer would).
    pub fn put(&self, name: &str, data: &[u8], time: u64) {
        let stored = Stored {
            data: data.to_vec(),
            time,
            deleted: false,
        };
        self.shared
            .files
            .lock()
            .unwrap()
            .insert(name.to_string(), stored);
    }

    /// Delete a file from the Cloud (as another computer would).
    pub fn delete(&self, name: &str) {
        if let Some(f) = self.shared.files.lock().unwrap().get_mut(name) {
            f.deleted = true;
        }
    }

    /// A file's content, unless it isn't there (or was deleted).
    pub fn get(&self, name: &str) -> Option<Vec<u8>> {
        let files = self.shared.files.lock().unwrap();
        files
            .get(name)
            .filter(|f| !f.deleted)
            .map(|f| f.data.clone())
    }

    /// The time a file was uploaded with.
    pub fn time(&self, name: &str) -> Option<u64> {
        self.shared.files.lock().unwrap().get(name).map(|f| f.time)
    }

    /// Serve downloads zipped.
    pub fn zip_downloads(&self, on: bool) {
        self.shared.zip.store(on, Ordering::SeqCst);
    }

    /// Serve damaged downloads.
    pub fn tamper(&self, on: bool) {
        self.shared.tamper.store(on, Ordering::SeqCst);
    }

    /// Fail batch completions, dropping what the batch changed.
    pub fn fail_batches(&self, on: bool) {
        self.shared.fail_batches.store(on, Ordering::SeqCst);
    }

    pub fn batches(&self) -> Vec<Batch> {
        self.shared.batches.lock().unwrap().clone()
    }
}

fn script(cm: &FakeCm, shared: &Arc<Shared>) {
    let s = shared.clone();
    cm.on_method(
        "Cloud.GetAppFileChangelist#1",
        move |_: CCloudGetAppFileChangelistRequest| Ok(changelist(&s.files.lock().unwrap())),
    );
    let s = shared.clone();
    cm.on_method(
        "Cloud.ClientFileDownload#1",
        move |r: CCloudClientFileDownloadRequest| grant_download(&s, r.filename()),
    );
    let s = shared.clone();
    cm.on_method(
        "Cloud.BeginAppUploadBatch#1",
        move |r: CCloudBeginAppUploadBatchRequest| {
            let mut batches = s.batches.lock().unwrap();
            batches.push(Batch {
                uploads: r.files_to_upload,
                deletes: r.files_to_delete,
                result: None,
            });
            Ok(CCloudBeginAppUploadBatchResponse {
                batch_id: Some(batches.len() as u64),
                ..Default::default()
            })
        },
    );
    let s = shared.clone();
    cm.on_method(
        "Cloud.ClientBeginFileUpload#1",
        move |r: CCloudClientBeginFileUploadRequest| Ok(grant_upload(&s, &r)),
    );
    let s = shared.clone();
    cm.on_method(
        "Cloud.ClientCommitFileUpload#1",
        move |r: CCloudClientCommitFileUploadRequest| Ok(commit(&s, &r)),
    );
    script_batches(cm, shared);
}

fn script_batches(cm: &FakeCm, shared: &Arc<Shared>) {
    let s = shared.clone();
    cm.on_method(
        "Cloud.ClientDeleteFile#1",
        move |r: CCloudClientDeleteFileRequest| {
            if !s.files.lock().unwrap().contains_key(r.filename()) {
                return Err(FILE_NOT_FOUND);
            }
            s.change(r.upload_batch_id(), r.filename(), |f| {
                if let Some(f) = f {
                    f.deleted = true;
                }
                None
            });
            Ok(CCloudClientDeleteFileResponse {})
        },
    );
    let s = shared.clone();
    cm.on_method(
        "Cloud.CompleteAppUploadBatchBlocking#1",
        move |r: CCloudCompleteAppUploadBatchRequest| {
            let mut batches = s.batches.lock().unwrap();
            let i = (r.batch_id() as usize)
                .checked_sub(1)
                .ok_or(FILE_NOT_FOUND)?;
            let batch = batches.get_mut(i).ok_or(FILE_NOT_FOUND)?;
            batch.result = Some(r.batch_eresult());
            if s.fail_batches.load(Ordering::SeqCst) {
                s.undo(r.batch_id());
                return Err(FAIL);
            }
            s.undo.lock().unwrap().remove(&r.batch_id());
            Ok(CCloudCompleteAppUploadBatchResponse {})
        },
    );
    let s = shared.clone();
    cm.on_method(
        "Cloud.ClientGetAppQuotaUsage#1",
        move |_: CCloudClientGetAppQuotaUsageRequest| {
            let files = s.files.lock().unwrap();
            let live: Vec<&Stored> = files.values().filter(|f| !f.deleted).collect();
            Ok(CCloudClientGetAppQuotaUsageResponse {
                existing_files: Some(live.len() as u32),
                existing_bytes: Some(live.iter().map(|f| f.data.len() as u64).sum()),
                max_num_files: Some(10),
                max_num_bytes: Some(100_000),
            })
        },
    );
}

/// Names split as Steam does: a shared folder prefix, then the file name.
fn changelist(files: &BTreeMap<String, Stored>) -> CCloudGetAppFileChangelistResponse {
    let mut out = CCloudGetAppFileChangelistResponse {
        current_change_number: Some(files.len() as u64),
        ..Default::default()
    };
    for (name, f) in files {
        let (prefix, file) = match name.rfind('/') {
            Some(i) => (&name[..=i], &name[i + 1..]),
            None => ("", name.as_str()),
        };
        let index = (!prefix.is_empty()).then(|| {
            match out.path_prefixes.iter().position(|p| p == prefix) {
                Some(i) => i as u32,
                None => {
                    out.path_prefixes.push(prefix.to_string());
                    out.path_prefixes.len() as u32 - 1
                }
            }
        });
        out.files.push(CCloudAppFileInfo {
            file_name: Some(file.to_string()),
            sha_file: Some(Sha1::digest(&f.data).to_vec()),
            time_stamp: Some(f.time),
            raw_file_size: Some(f.data.len() as u32),
            persist_state: f.deleted.then_some(DELETED),
            path_prefix_index: index,
            ..Default::default()
        });
    }
    out
}

fn grant_download(s: &Shared, name: &str) -> Result<CCloudClientFileDownloadResponse, i32> {
    let file = s
        .files
        .lock()
        .unwrap()
        .get(name)
        .filter(|f| !f.deleted)
        .cloned()
        .ok_or(FILE_NOT_FOUND)?;
    let zipped = s.zip.load(Ordering::SeqCst);
    let mut body = if zipped {
        zip(&file.data)
    } else {
        file.data.clone()
    };
    // Same length, other bytes: only the checksum tells.
    if s.tamper.load(Ordering::SeqCst)
        && let Some(last) = body.last_mut()
    {
        *last ^= 0xff;
    }
    let token = s.next_token.fetch_add(1, Ordering::SeqCst);
    let size = body.len() as u32;
    s.grants.lock().unwrap().insert(token, body);
    Ok(CCloudClientFileDownloadResponse {
        file_size: Some(if zipped { size } else { file.data.len() as u32 }),
        raw_file_size: Some(file.data.len() as u32),
        sha_file: Some(Sha1::digest(&file.data).to_vec()),
        time_stamp: Some(file.time),
        url_host: Some(s.host.clone()),
        url_path: Some(format!("/dl/{token}")),
        use_https: Some(false),
        request_headers: vec![c_cloud_client_file_download_response::HttpHeaders {
            name: Some(AUTH_HEADER.into()),
            value: Some("1".into()),
        }],
        ..Default::default()
    })
}

/// Two blocks (when there is more than one byte), to check offsets.
fn grant_upload(
    s: &Shared,
    r: &CCloudClientBeginFileUploadRequest,
) -> CCloudClientBeginFileUploadResponse {
    let token = s.next_token.fetch_add(1, Ordering::SeqCst);
    s.pending.lock().unwrap().insert(
        token,
        Pending {
            batch: r.upload_batch_id(),
            name: r.filename().to_string(),
            sha: r.file_sha().to_vec(),
            time: r.time_stamp(),
            data: vec![0; r.file_size() as usize],
        },
    );
    let size = r.file_size();
    let half = size / 2;
    let parts = if half == 0 {
        vec![(0, size)]
    } else {
        vec![(0, half), (half, size - half)]
    };
    let block_requests = parts
        .into_iter()
        .map(|(offset, len)| ClientCloudFileUploadBlockDetails {
            url_host: Some(s.host.clone()),
            url_path: Some(format!("/ul/{token}/{offset}")),
            use_https: Some(false),
            http_method: Some(HTTP_PUT),
            request_headers: vec![client_cloud_file_upload_block_details::HttpHeaders {
                name: Some(AUTH_HEADER.into()),
                value: Some("1".into()),
            }],
            block_offset: Some(u64::from(offset)),
            block_length: Some(len),
            ..Default::default()
        })
        .collect();
    CCloudClientBeginFileUploadResponse {
        encrypt_file: Some(false),
        block_requests,
    }
}

fn commit(
    s: &Shared,
    r: &CCloudClientCommitFileUploadRequest,
) -> CCloudClientCommitFileUploadResponse {
    let mut pending = s.pending.lock().unwrap();
    let token = pending
        .iter()
        .find(|(_, p)| p.name == r.filename() && p.sha == r.file_sha())
        .map(|(t, _)| *t);
    let upload = token.and_then(|t| pending.remove(&t));
    let committed = match upload {
        Some(p) if r.transfer_succeeded() && Sha1::digest(&p.data).as_slice() == p.sha => {
            let stored = Stored {
                data: p.data,
                time: p.time,
                deleted: false,
            };
            s.change(p.batch, &p.name, |_| Some(stored));
            true
        }
        _ => false,
    };
    CCloudClientCommitFileUploadResponse {
        file_committed: Some(committed),
    }
}

fn authorized(headers: &HeaderMap) -> bool {
    headers.get(AUTH_HEADER).is_some_and(|v| v == "1")
}

async fn serve(
    State(s): State<Arc<Shared>>,
    Path(token): Path<u64>,
    headers: HeaderMap,
) -> Result<Vec<u8>, StatusCode> {
    if !authorized(&headers) {
        return Err(StatusCode::FORBIDDEN);
    }
    s.grants
        .lock()
        .unwrap()
        .remove(&token)
        .ok_or(StatusCode::NOT_FOUND)
}

async fn receive(
    State(s): State<Arc<Shared>>,
    Path((token, offset)): Path<(u64, usize)>,
    headers: HeaderMap,
    body: Bytes,
) -> StatusCode {
    if !authorized(&headers) {
        return StatusCode::FORBIDDEN;
    }
    let mut pending = s.pending.lock().unwrap();
    let Some(p) = pending.get_mut(&token) else {
        return StatusCode::NOT_FOUND;
    };
    match p.data.get_mut(offset..offset + body.len()) {
        Some(slot) => {
            slot.copy_from_slice(&body);
            StatusCode::OK
        }
        None => StatusCode::BAD_REQUEST,
    }
}

fn zip(data: &[u8]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut w = zip::ZipWriter::new(&mut buf);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    w.start_file("file", opts).unwrap();
    w.write_all(data).unwrap();
    w.finish().unwrap();
    buf.into_inner()
}
