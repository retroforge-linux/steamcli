//! `shaders fetch`: Steam's shader pre-cache for Tiny Game (500) from the
//! fake CM and CDN into a temporary library. A bucket is a version of
//! depot 500 (the app's own id).

mod common;

use common::content::{self, KEY, REQUEST_CODE};
use common::{STEAM_ID, script_logon};
use fakecdn::FakeCdn;
use fakecm::FakeCm;
use proto::{CShaderGetBucketManifestRequest, CShaderGetBucketManifestResponse};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use steamcli_core::install::Library;
use steamcli_core::session::{self, Endpoint, Session};
use steamcli_core::shaders::{self, BucketState, DRIVER, Report};
use steamcli_core::{Credentials, Error};

const GAME: u32 = 500;
const HASH: &str = "0123456789abcdef";
const SHARED_FOZ: &str = "fozpipelinesv6\\steam_pipeline_cache.foz";

/// What Steam answers per driver_desc: (manifest id, size), or an EResult.
type Buckets = Arc<Mutex<HashMap<String, Result<(u64, u64), i32>>>>;

struct Env {
    _cm: FakeCm,
    cdn: FakeCdn,
    _dir: tempfile::TempDir,
    library: Library,
    session: Session,
    buckets: Buckets,
    asked: Arc<Mutex<Vec<CShaderGetBucketManifestRequest>>>,
}

async fn env() -> Env {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);
    let cdn = FakeCdn::start().await;
    content::script_content(&cm, cdn.host());
    let buckets: Buckets = Arc::default();
    let asked: Arc<Mutex<Vec<_>>> = Arc::default();
    let (b, a) = (buckets.clone(), asked.clone());
    cm.on_method(
        "Shader.GetBucketManifest#1",
        move |req: CShaderGetBucketManifestRequest| {
            a.lock().unwrap().push(req.clone());
            let answer = b.lock().unwrap().get(req.driver_desc()).cloned();
            match answer.unwrap_or(Err(net::eresult::NO_MATCH)) {
                Ok((id, size)) => Ok(CShaderGetBucketManifestResponse {
                    manifestid: Some(id),
                    depotsize: Some(size),
                    bucketid: Some(77),
                }),
                Err(code) => Err(code),
            }
        },
    );
    let creds = Credentials {
        account_name: "alice".into(),
        steam_id: STEAM_ID,
        refresh_token: "t".into(),
        guard_data: None,
    };
    let (conn, events) = session::connect(&Endpoint::Url(cm.url())).await.unwrap();
    let session = Session::logon(conn, events, &creds).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let library = Library::new(dir.path());
    Env {
        _cm: cm,
        cdn,
        _dir: dir,
        library,
        session,
        buckets,
        asked,
    }
}

impl Env {
    /// Steam's bucket for `driver_desc` is depot version `gid` with `files`.
    fn bucket(&self, driver_desc: &str, gid: u64, files: &[(&str, &[u8])]) {
        let m = self.cdn.publish(GAME, gid, &KEY, REQUEST_CODE, files);
        self.answer(driver_desc, Ok((gid, m.original_size)));
    }

    fn answer(&self, driver_desc: &str, answer: Result<(u64, u64), i32>) {
        self.buckets
            .lock()
            .unwrap()
            .insert(driver_desc.to_string(), answer);
    }

    async fn fetch(&self) -> Result<Report, Error> {
        shaders::fetch(&self.session, &self.library, GAME, Arc::default()).await
    }

    fn cache(&self) -> PathBuf {
        shaders::cache_dir(&self.library, GAME)
    }

    fn engine_dir(&self) -> PathBuf {
        self.cache()
            .join(format!("fozpipelinesv6/steamapprun_pipeline_cache.{HASH}"))
    }
}

fn states(r: &Report) -> Vec<(&str, u64, BucketState)> {
    r.buckets
        .iter()
        .map(|b| (b.driver_desc.as_str(), b.manifest_id, b.state))
        .collect()
}

#[tokio::test]
async fn downloads_the_shared_bucket_where_steam_keeps_it() {
    let env = env().await;
    let foz = content::bytes(10, 9_000);
    env.bucket(DRIVER, 7001, &[(SHARED_FOZ, &foz)]);

    let r = env.fetch().await.unwrap();

    assert_eq!(states(&r), vec![(DRIVER, 7001, BucketState::Downloaded)]);
    assert_eq!(r.buckets[0].bytes, 9_000);
    assert_eq!(r.buckets[0].engine_hash, None);
    assert_eq!(
        r.dir,
        env.library.root().join("steamapps/shadercache/500"),
        "Steam's layout"
    );
    let got = std::fs::read(r.dir.join("fozpipelinesv6/steam_pipeline_cache.foz")).unwrap();
    assert!(got == foz, "the cache differs");
    assert!(!r.dir.join(depot::resume::FILE_NAME).exists());
    let asked = env.asked.lock().unwrap();
    assert_eq!(
        (asked[0].appid(), asked[0].gpu_desc()),
        (GAME, shaders::SHARED_GPU)
    );
}

#[tokio::test]
async fn no_bucket_is_no_error() {
    let env = env().await;
    // NoMatch: the fake's answer for a bucket it doesn't know.
    let r = env.fetch().await.unwrap();
    assert_eq!(states(&r), vec![(DRIVER, 0, BucketState::None)]);

    env.answer(DRIVER, Ok((0, 0)));
    let r = env.fetch().await.unwrap();
    assert_eq!(states(&r), vec![(DRIVER, 0, BucketState::None)]);
    assert_eq!(env.cdn.chunk_requests(), 0);
    assert!(!env.cache().join("fozpipelinesv6").exists());
}

#[tokio::test]
async fn other_errors_fail() {
    let env = env().await;
    env.answer(DRIVER, Err(net::eresult::SERVICE_UNAVAILABLE));
    assert!(matches!(env.fetch().await, Err(Error::Net(_))));
}

#[tokio::test]
async fn an_unchanged_bucket_is_not_fetched_again() {
    let env = env().await;
    let foz = content::bytes(11, 5_000);
    env.bucket(DRIVER, 7001, &[(SHARED_FOZ, &foz)]);
    env.fetch().await.unwrap();
    let chunks = env.cdn.chunk_requests();

    let again = env.fetch().await.unwrap();

    assert_eq!(states(&again), vec![(DRIVER, 7001, BucketState::Unchanged)]);
    assert_eq!(env.cdn.chunk_requests(), chunks, "nothing downloaded");

    // A new version is.
    let newer = content::bytes(12, 5_000);
    env.bucket(DRIVER, 7002, &[(SHARED_FOZ, &newer)]);
    let r = env.fetch().await.unwrap();
    assert_eq!(states(&r), vec![(DRIVER, 7002, BucketState::Downloaded)]);
    let got = std::fs::read(r.dir.join("fozpipelinesv6/steam_pipeline_cache.foz")).unwrap();
    assert!(got == newer);

    // And a cache deleted here is fetched again.
    std::fs::remove_file(r.dir.join("fozpipelinesv6/steam_pipeline_cache.foz")).unwrap();
    let r = env.fetch().await.unwrap();
    assert_eq!(states(&r), vec![(DRIVER, 7002, BucketState::Downloaded)]);
}

#[tokio::test]
async fn fetches_the_engine_bucket_of_a_recording_folder() {
    let env = env().await;
    std::fs::create_dir_all(env.engine_dir()).unwrap();
    std::fs::write(env.engine_dir().join("bucket.json"), "the game's").unwrap();
    let shared = content::bytes(13, 3_000);
    env.bucket(DRIVER, 7001, &[(SHARED_FOZ, &shared)]);
    let engine_foz = content::bytes(14, 6_000);
    let engine = format!("fozpipelinesv6\\steamapprun_pipeline_cache.{HASH}");
    let foz_name = format!("{engine}\\steam_pipeline_cache.foz");
    let json_name = format!("{engine}\\bucket.json");
    let desc = format!("{DRIVER}_{HASH}");
    env.bucket(
        &desc,
        8001,
        &[(&foz_name, &engine_foz), (&json_name, b"Steam's")],
    );

    let r = env.fetch().await.unwrap();

    assert_eq!(
        states(&r),
        vec![
            (DRIVER, 7001, BucketState::Downloaded),
            (desc.as_str(), 8001, BucketState::Downloaded),
        ]
    );
    assert_eq!(r.buckets[1].engine_hash.as_deref(), Some(HASH));
    let got = std::fs::read(env.engine_dir().join("steam_pipeline_cache.foz")).unwrap();
    assert!(got == engine_foz);
    assert_eq!(
        std::fs::read_to_string(env.engine_dir().join("bucket.json")).unwrap(),
        "the game's",
        "the game's own bucket.json stays"
    );
}

#[tokio::test]
async fn refuses_paths_outside_the_cache() {
    let env = env().await;
    env.bucket(DRIVER, 7001, &[("..\\..\\evil", b"x")]);

    let err = env.fetch().await.unwrap_err();

    assert!(err.to_string().contains("unexpected file"), "{err}");
    assert!(!env.library.steamapps().join("evil").exists());
    assert!(!env.library.root().join("evil").exists());
    assert_eq!(env.cdn.chunk_requests(), 0);
}

#[tokio::test]
async fn fails_busy_while_the_game_is_installing() {
    let env = env().await;
    let _install = env.library.lock(GAME).unwrap();
    assert!(matches!(env.fetch().await, Err(Error::Busy(GAME))));
}
