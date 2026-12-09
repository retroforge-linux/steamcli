//! Steam's shader pre-cache: the Vulkan pipeline caches Steam hands out
//! per game, as Steam's client downloads them.
//!
//! The `Shader.GetBucketManifest` service names a bucket's current version
//! (a manifest of the depot whose id is the app id). There is one shared
//! bucket for every GPU (`SteamSwarm`, `G7:VulkanPipelinesV6`) and one per
//! Fossilize engine bucket the game has recorded
//! (`G7:VulkanPipelinesV6_<hash>`, the hash being the suffix of the game's
//! own `fozpipelinesv6/steamapprun_pipeline_cache.<hash>` folders). Files go
//! to `steamapps/shadercache/<appid>/`, as Steam keeps them; the manifest
//! id fetched for each bucket is noted there, so an unchanged bucket is not
//! fetched again.

use crate::install::Library;
use crate::install::content;
use crate::install::layout::io_error;
use crate::{Error, Result, Session};
use proto::{CShaderGetBucketManifestRequest, CShaderGetBucketManifestResponse};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// The GPU of the shared bucket: the same for every GPU.
pub const SHARED_GPU: &str = "SteamSwarm";
/// The driver of the shared bucket; an engine bucket's adds `_<hash>`.
pub const DRIVER: &str = "G7:VulkanPipelinesV6";
/// Where Fossilize and Steam keep the pipeline caches.
const FOZ_DIR: &str = "fozpipelinesv6";
/// A game's recording folder: this prefix, then the engine bucket's hash.
const ENGINE_PREFIX: &str = "steamapprun_pipeline_cache.";
/// The cache in a bucket.
const FOZ_FILE: &str = "steam_pipeline_cache.foz";
/// Fossilize's description of an engine bucket: the game's, never replaced.
const BUCKET_JSON: &str = "bucket.json";
/// The manifest ids fetched, in the app's shadercache folder.
const STATE_FILE: &str = ".steamcli-shaders.json";
/// Chunk downloads in flight.
const CONCURRENCY: u32 = 16;

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub app_id: u32,
    /// `steamapps/shadercache/<appid>`.
    pub dir: PathBuf,
    pub buckets: Vec<Bucket>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Bucket {
    pub driver_desc: String,
    /// The engine bucket's hash; none for the shared bucket.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub engine_hash: Option<String>,
    /// 0 when Steam has no bucket.
    pub manifest_id: u64,
    /// The bucket's size.
    pub bytes: u64,
    pub state: BucketState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum BucketState {
    Downloaded,
    /// Already here at this version.
    Unchanged,
    /// Steam has no such bucket for the game.
    None,
}

/// The manifest id fetched per bucket (by driver_desc).
#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    buckets: BTreeMap<String, u64>,
}

/// The app's shader cache folder in `library`.
pub fn cache_dir(library: &Library, app_id: u32) -> PathBuf {
    library
        .steamapps()
        .join("shadercache")
        .join(app_id.to_string())
}

/// The engine bucket hashes the game has recorded in `dir` (its
/// `fozpipelinesv6/steamapprun_pipeline_cache.<16 hex>` folders), sorted.
pub fn engine_hashes(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir.join(FOZ_DIR)) else {
        return Vec::new();
    };
    let mut hashes: Vec<String> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let hash = name.strip_prefix(ENGINE_PREFIX)?;
            (hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| hash.to_string())
        })
        .collect();
    hashes.sort();
    hashes
}

/// Fetch the shared bucket and every engine bucket the game has recorded.
/// A bucket Steam doesn't have is no error (`BucketState::None`).
pub async fn fetch(
    session: &Session,
    library: &Library,
    app_id: u32,
    progress: Arc<depot::Progress>,
) -> Result<Report> {
    let _lock = library.lock(app_id)?;
    let dir = cache_dir(library, app_id);
    for d in [dir.parent().unwrap_or(&dir), &dir] {
        depot::install::ensure_real_dir(d)?;
    }
    let mut wanted = vec![(DRIVER.to_string(), None)];
    wanted.extend(
        engine_hashes(&dir)
            .into_iter()
            .map(|h| (format!("{DRIVER}_{h}"), Some(h))),
    );
    let state_path = dir.join(STATE_FILE);
    let mut state = load(&state_path);
    let mut job = Job {
        session,
        app_id,
        dir: &dir,
        cdn: None,
        key: None,
        progress,
    };
    let mut buckets = Vec::new();
    for (driver_desc, engine_hash) in wanted {
        let (manifest_id, size) = bucket_manifest(session, app_id, &driver_desc).await?;
        let foz = foz_path(&dir, engine_hash.as_deref());
        let bucket_state = if manifest_id == 0 {
            BucketState::None
        } else if state.buckets.get(&driver_desc) == Some(&manifest_id) && foz.is_file() {
            BucketState::Unchanged
        } else {
            job.download(manifest_id).await?;
            state.buckets.insert(driver_desc.clone(), manifest_id);
            save(&state_path, &state)?;
            BucketState::Downloaded
        };
        buckets.push(Bucket {
            driver_desc,
            engine_hash,
            manifest_id,
            bytes: size,
            state: bucket_state,
        });
    }
    Ok(Report {
        app_id,
        dir,
        buckets,
    })
}

/// A bucket's manifest id and size; (0, 0) when Steam has none.
async fn bucket_manifest(session: &Session, app_id: u32, driver_desc: &str) -> Result<(u64, u64)> {
    let req = CShaderGetBucketManifestRequest {
        appid: Some(app_id),
        gpu_desc: Some(SHARED_GPU.to_string()),
        driver_desc: Some(driver_desc.to_string()),
    };
    match session
        .connection()
        .call::<_, CShaderGetBucketManifestResponse>("Shader.GetBucketManifest#1", &req)
        .await
    {
        Ok(r) if r.manifestid() == 0 => Ok((0, 0)),
        Ok(r) => Ok((r.manifestid(), r.depotsize())),
        Err(net::Error::EResult(net::eresult::NO_MATCH, _)) => Ok((0, 0)),
        Err(e) => Err(e.into()),
    }
}

/// Where a bucket's cache lands.
fn foz_path(dir: &Path, engine_hash: Option<&str>) -> PathBuf {
    let base = dir.join(FOZ_DIR);
    match engine_hash {
        Some(h) => base.join(format!("{ENGINE_PREFIX}{h}")).join(FOZ_FILE),
        None => base.join(FOZ_FILE),
    }
}

/// The downloads of one fetch: the content servers and the depot key are
/// asked for once, when the first bucket needs them.
struct Job<'a> {
    session: &'a Session,
    app_id: u32,
    dir: &'a Path,
    cdn: Option<Arc<depot::Cdn>>,
    key: Option<Vec<u8>>,
    progress: Arc<depot::Progress>,
}

impl Job<'_> {
    async fn download(&mut self, gid: u64) -> Result<()> {
        let conn = self.session.connection();
        // The bucket is a version of the depot whose id is the app's.
        let depot = self.app_id;
        let cdn = match &self.cdn {
            Some(c) => c.clone(),
            None => {
                // Plain-http content servers only when talking to a local test CM.
                let local_http = conn.endpoint().starts_with("ws://");
                let c = Arc::new(content::servers(conn, self.session.cell_id, local_http).await?);
                self.cdn = Some(c.clone());
                c
            }
        };
        let key = match &self.key {
            Some(k) => k.clone(),
            None => {
                let k = match content::depot_key(conn, self.app_id, depot).await {
                    Ok(k) => k,
                    Err(content::KeyError::NotIncluded) => {
                        return Err(Error::NoShaderAccess(self.app_id));
                    }
                    Err(content::KeyError::Other(e)) => return Err(e),
                };
                self.key = Some(k.clone());
                k
            }
        };
        let code = content::request_code(conn, self.app_id, depot, gid, "public").await;
        let mut manifest = content::manifest(&cdn, depot, gid, code, &key).await?;
        keep_game_files(&mut manifest, self.dir)?;
        if self.progress.stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        let _ = self.progress.concurrency.compare_exchange(
            0,
            CONCURRENCY,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        let job = depot::DepotJob {
            depot,
            manifest,
            key,
            old: None,
        };
        depot::install(cdn, self.dir, vec![job], self.progress.clone())
            .await
            .map_err(|e| match e {
                depot::Error::Stopped => Error::Stopped,
                depot::Error::Cancelled => Error::Cancelled,
                e => Error::Depot(e),
            })?;
        Ok(())
    }
}

/// Checks a bucket's file list: relative paths inside the folder only, no
/// links; and an engine bucket's `bucket.json` already here (the game's,
/// written by Fossilize) is left as it is.
fn keep_game_files(manifest: &mut depot::Manifest, dir: &Path) -> Result<()> {
    for f in &manifest.files {
        depot::install::validate_rel_path(&f.name).map_err(|_| unexpected(&f.name))?;
        if f.link.is_some() {
            return Err(unexpected(&f.name));
        }
    }
    manifest.files.retain(|f| {
        let rel = f.name.replace('\\', "/");
        let is_bucket_json = rel
            .rsplit('/')
            .next()
            .is_some_and(|n| n.eq_ignore_ascii_case(BUCKET_JSON));
        !(is_bucket_json && !f.directory && dir.join(&rel).exists())
    });
    Ok(())
}

fn unexpected(name: &str) -> Error {
    Error::Depot(depot::Error::Format(format!(
        "unexpected file in a shader bucket: {name:?}"
    )))
}

/// The record; empty when there is none or it can't be read (then every
/// bucket is fetched again: the safe side).
fn load(path: &Path) -> State {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

/// Write the record (whole or not at all).
fn save(path: &Path, state: &State) -> Result<()> {
    let json = serde_json::to_vec_pretty(state).map_err(std::io::Error::other);
    let tmp = path.with_extension("json.tmp");
    json.and_then(|j| std::fs::write(&tmp, j))
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| io_error(path, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str) -> depot::manifest::FileEntry {
        depot::manifest::FileEntry {
            name: name.into(),
            size: 0,
            sha: Vec::new(),
            chunks: Vec::new(),
            directory: false,
            executable: false,
            install_script: false,
            link: None,
        }
    }

    #[test]
    fn finds_engine_hashes_in_recording_folders() {
        let tmp = tempfile::tempdir().unwrap();
        let foz = tmp.path().join(FOZ_DIR);
        for d in [
            "steamapprun_pipeline_cache.0123456789abcdef",
            "steamapprun_pipeline_cache.short",
            "other.0123456789abcdef",
        ] {
            std::fs::create_dir_all(foz.join(d)).unwrap();
        }
        std::fs::write(foz.join("steamapprun_pipeline_cache.fedcba9876543210"), "").unwrap();
        assert_eq!(engine_hashes(tmp.path()), vec!["0123456789abcdef"]);
        assert!(engine_hashes(&tmp.path().join("none")).is_empty());
    }

    #[test]
    fn bucket_paths() {
        let d = Path::new("/c");
        assert_eq!(
            foz_path(d, None),
            Path::new("/c/fozpipelinesv6/steam_pipeline_cache.foz")
        );
        assert_eq!(
            foz_path(d, Some("ab")),
            Path::new("/c/fozpipelinesv6/steamapprun_pipeline_cache.ab/steam_pipeline_cache.foz")
        );
    }

    #[test]
    fn refuses_paths_outside_and_keeps_the_games_bucket_json() {
        let tmp = tempfile::tempdir().unwrap();
        for bad in ["..\\x", "/etc/x", "a/../../x", ""] {
            let mut m = depot::Manifest {
                files: vec![entry(bad)],
                ..Default::default()
            };
            assert!(keep_game_files(&mut m, tmp.path()).is_err(), "{bad:?}");
        }
        let engine = "fozpipelinesv6\\steamapprun_pipeline_cache.0123456789abcdef";
        std::fs::create_dir_all(tmp.path().join(engine.replace('\\', "/"))).unwrap();
        std::fs::write(
            tmp.path()
                .join(format!("{}/bucket.json", engine.replace('\\', "/"))),
            "{}",
        )
        .unwrap();
        let mut m = depot::Manifest {
            files: vec![
                entry(&format!("{engine}\\bucket.json")),
                entry(&format!("{engine}\\steam_pipeline_cache.foz")),
            ],
            ..Default::default()
        };
        keep_game_files(&mut m, tmp.path()).unwrap();
        let names: Vec<&str> = m.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec![format!("{engine}\\steam_pipeline_cache.foz")]);
    }

    #[test]
    fn a_damaged_record_is_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join(STATE_FILE);
        assert!(load(&path).buckets.is_empty());
        std::fs::write(&path, "{nope").unwrap();
        assert!(load(&path).buckets.is_empty());
        let mut s = State::default();
        s.buckets.insert(DRIVER.into(), 7);
        save(&path, &s).unwrap();
        assert_eq!(load(&path).buckets.get(DRIVER), Some(&7));
    }
}
