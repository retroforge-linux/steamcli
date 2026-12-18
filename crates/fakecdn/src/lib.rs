//! In-process fake Steam CDN for tests. Publishes depot versions built from
//! in-memory files in Steam's real formats (zipped binary manifests,
//! encrypted and zipped chunks) and serves them over plain http on
//! 127.0.0.1. It can stall after a number of chunk requests, to test
//! interrupted downloads.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Router, routing::get};
use depot::manifest::{Chunk, FileEntry, Manifest};
use sha1::{Digest, Sha1};
use std::collections::HashMap;
use std::io::Write;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// Small chunks, so test files span several.
pub const CHUNK_SIZE: usize = 4096;

/// A zipped manifest and the request code it needs.
type Served = (Vec<u8>, u64);

#[derive(Default)]
struct Shared {
    /// (depot, gid) → zipped manifest, and the request code it needs.
    manifests: Mutex<HashMap<(u32, u64), Served>>,
    /// (depot, sha hex) → encrypted chunk.
    chunks: Mutex<HashMap<(u32, String), Vec<u8>>>,
    chunk_requests: AtomicUsize,
    /// Every request: server checks, manifests and chunks.
    requests: AtomicUsize,
    /// Chunk requests after this many hang until `release`.
    stall_after: Mutex<Option<usize>>,
    released: Notify,
}

pub struct FakeCdn {
    host: String,
    shared: Arc<Shared>,
}

impl FakeCdn {
    pub async fn start() -> FakeCdn {
        let shared = Arc::new(Shared::default());
        let app = Router::new()
            .route("/", get(ping))
            .route("/depot/{depot}/manifest/{gid}/5/{code}", get(manifest))
            .route("/depot/{depot}/chunk/{sha}", get(chunk))
            .with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move { axum::serve(listener, app).await });
        FakeCdn { host, shared }
    }

    /// `127.0.0.1:<port>`.
    pub fn host(&self) -> String {
        self.host.clone()
    }

    /// Publish depot `depot` version `gid` with these files; the manifest
    /// is only served with `request_code`. Returns the manifest.
    pub fn publish(
        &self,
        depot: u32,
        gid: u64,
        key: &[u8; 32],
        request_code: u64,
        files: &[(&str, &[u8])],
    ) -> Manifest {
        let entries: Vec<FileEntry> = files
            .iter()
            .map(|(name, data)| self.add_file(depot, key, name, data))
            .collect();
        let manifest = Manifest {
            depot,
            gid,
            encrypted_names: false,
            original_size: entries.iter().map(|f| f.size).sum(),
            compressed_size: entries
                .iter()
                .flat_map(|f| &f.chunks)
                .map(|c| u64::from(c.compressed))
                .sum(),
            files: entries,
        };
        let zipped = zip_one("manifest", &manifest.to_bytes());
        self.shared
            .manifests
            .lock()
            .unwrap()
            .insert((depot, gid), (zipped, request_code));
        manifest
    }

    fn add_file(&self, depot: u32, key: &[u8; 32], name: &str, data: &[u8]) -> FileEntry {
        let chunks = data
            .chunks(CHUNK_SIZE)
            .enumerate()
            .map(|(i, part)| {
                let sha = Sha1::digest(part).to_vec();
                let encrypted =
                    depot::crypto::symmetric_encrypt(&zip_one("chunk", part), key, rand::random());
                let chunk = Chunk {
                    sha: sha.clone(),
                    offset: (i * CHUNK_SIZE) as u64,
                    size: part.len() as u32,
                    compressed: encrypted.len() as u32,
                };
                self.shared
                    .chunks
                    .lock()
                    .unwrap()
                    .insert((depot, depot::chunk::hex(&sha)), encrypted);
                chunk
            })
            .collect();
        FileEntry {
            name: name.to_string(),
            size: data.len() as u64,
            sha: Sha1::digest(data).to_vec(),
            chunks,
            directory: false,
            executable: false,
            // As a depot build flags the file its `InstallScript` names.
            install_script: name.rsplit('/').next() == Some("installscript.vdf"),
            link: None,
        }
    }

    /// Chunk requests so far (including stalled ones).
    pub fn chunk_requests(&self) -> usize {
        self.shared.chunk_requests.load(Ordering::SeqCst)
    }

    /// Requests of any kind so far (server checks, manifests, chunks).
    pub fn requests(&self) -> usize {
        self.shared.requests.load(Ordering::SeqCst)
    }

    /// Requests after the first `n` chunk requests hang until [`release`].
    pub fn stall_after(&self, n: usize) {
        *self.shared.stall_after.lock().unwrap() = Some(n);
    }

    /// Serve normally again, including requests that are hanging.
    pub fn release(&self) {
        *self.shared.stall_after.lock().unwrap() = None;
        self.shared.released.notify_waiters();
    }
}

async fn ping(State(shared): State<Arc<Shared>>) -> &'static str {
    shared.requests.fetch_add(1, Ordering::SeqCst);
    "ok"
}

async fn manifest(
    State(shared): State<Arc<Shared>>,
    Path((depot, gid, code)): Path<(u32, u64, u64)>,
) -> Result<Vec<u8>, StatusCode> {
    shared.requests.fetch_add(1, Ordering::SeqCst);
    let manifests = shared.manifests.lock().unwrap();
    match manifests.get(&(depot, gid)) {
        Some((zipped, needed)) if *needed == code => Ok(zipped.clone()),
        Some(_) => Err(StatusCode::UNAUTHORIZED),
        None => Err(StatusCode::NOT_FOUND),
    }
}

async fn chunk(
    State(shared): State<Arc<Shared>>,
    Path((depot, sha)): Path<(u32, String)>,
) -> Result<Vec<u8>, StatusCode> {
    shared.requests.fetch_add(1, Ordering::SeqCst);
    let n = shared.chunk_requests.fetch_add(1, Ordering::SeqCst) + 1;
    loop {
        // Register before checking, so a release in between isn't missed.
        let released = shared.released.notified();
        let stalled = shared
            .stall_after
            .lock()
            .unwrap()
            .is_some_and(|max| n > max);
        if !stalled {
            break;
        }
        released.await;
    }
    let chunks = shared.chunks.lock().unwrap();
    chunks
        .get(&(depot, sha))
        .cloned()
        .ok_or(StatusCode::NOT_FOUND)
}

/// A zip archive holding one deflated entry, like Steam's manifests and
/// chunks.
fn zip_one(name: &str, data: &[u8]) -> Vec<u8> {
    let mut buf = std::io::Cursor::new(Vec::new());
    let mut z = zip::ZipWriter::new(&mut buf);
    z.start_file(
        name,
        zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated),
    )
    .unwrap();
    z.write_all(data).unwrap();
    z.finish().unwrap();
    buf.into_inner()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn serves_what_the_depot_crate_reads() {
        let cdn = FakeCdn::start().await;
        let key = [7u8; 32];
        let data: Vec<u8> = (0..10_000u32).map(|i| i as u8).collect();
        let published = cdn.publish(5, 99, &key, 42, &[("bin/game", &data)]);
        let client = depot::Cdn::with_local_http(vec![depot::Server {
            host: cdn.host(),
            https: false,
            load: 0.0,
        }])
        .unwrap();

        let raw = client.manifest(5, 99, 42).await.unwrap();
        let manifest = Manifest::from_cdn(&raw).unwrap();
        let first = &manifest.files[0].chunks[0];
        let chunk = client.chunk(5, &first.sha).await.unwrap();

        assert_eq!(manifest.files[0].name, "bin/game");
        assert_eq!(manifest.files[0].chunks.len(), 3);
        assert_eq!(published.files[0].sha, manifest.files[0].sha);
        assert_eq!(
            depot::chunk::decode(&chunk, &key).unwrap(),
            &data[..CHUNK_SIZE]
        );
        assert_eq!(cdn.chunk_requests(), 1);
        assert!(
            client.manifest(5, 99, 1).await.is_err(),
            "wrong request code"
        );
    }
}
