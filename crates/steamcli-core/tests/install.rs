//! `install`: Tiny Game (see `common/content.rs`) from the fake CM and CDN
//! into a temporary library.

mod common;

use common::content::{self, FRESH_CHUNKS, NOT_INCLUDED};
use common::library::script_library;
use common::{STEAM_ID, script_logon};
use fakecdn::FakeCdn;
use fakecm::FakeCm;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use steamcli_core::install::{self, AppState, Library, Options, Outcome};
use steamcli_core::session::{self, Endpoint, Session};
use steamcli_core::{Credentials, Error, library};

const GAME: u32 = 500;

struct Env {
    _cm: FakeCm,
    cdn: FakeCdn,
    _dir: tempfile::TempDir,
    library: Library,
    session: Session,
    owned: HashSet<u32>,
}

async fn env() -> Env {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);
    script_library(&cm).await;
    let cdn = FakeCdn::start().await;
    content::publish(&cdn);
    content::script_content(&cm, cdn.host());
    let creds = Credentials {
        account_name: "alice".into(),
        steam_id: STEAM_ID,
        refresh_token: "t".into(),
        guard_data: None,
    };
    let (conn, events) = session::connect(&Endpoint::Url(cm.url())).await.unwrap();
    let mut session = Session::logon(conn, events, &creds).await.unwrap();
    let licenses = library::licenses(&mut session).await.unwrap();
    let owned = library::owned_app_ids(&session, &licenses).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    let library = Library::new(dir.path());
    Env {
        _cm: cm,
        cdn,
        _dir: dir,
        library,
        session,
        owned,
    }
}

impl Env {
    async fn install(&self, opts: Options) -> Result<Outcome, Error> {
        self.install_with(opts, Arc::default()).await
    }

    async fn install_with(
        &self,
        opts: Options,
        progress: Arc<depot::Progress>,
    ) -> Result<Outcome, Error> {
        install::install(
            &self.session,
            &self.library,
            GAME,
            &self.owned,
            &opts,
            progress,
        )
        .await
    }

    fn game_dir(&self) -> PathBuf {
        self.library.common().join("Tiny Game")
    }

    fn assert_files(&self, files: &[(&str, Vec<u8>)]) {
        for (name, data) in files {
            let got = std::fs::read(self.game_dir().join(name)).unwrap();
            assert!(got == *data, "{name} differs");
        }
    }
}

fn on_branch(branch: &str) -> Options {
    Options {
        branch: Some(branch.into()),
        ..Options::default()
    }
}

fn beta() -> Options {
    on_branch("beta")
}

fn on_os(os: &str) -> Options {
    Options {
        os: Some(os.into()),
        ..Options::default()
    }
}

#[tokio::test]
async fn installs_the_linux_version_with_owned_dlc() {
    let env = env().await;

    let out = env.install(Options::default()).await.unwrap();

    assert!(!out.up_to_date);
    assert_eq!(
        (out.os.as_str(), out.branch.as_str(), out.build_id),
        ("linux", "public", 1)
    );
    assert_eq!(out.skipped_depots, vec![NOT_INCLUDED]);
    assert_eq!(out.files, 4);
    env.assert_files(&content::game_v1());
    env.assert_files(&content::dlc_files());
    assert!(
        !env.game_dir().join("game.exe").exists(),
        "no Windows depot"
    );
    assert_eq!(env.cdn.chunk_requests(), FRESH_CHUNKS);
    let state = env.library.app_state(GAME).unwrap().unwrap();
    let depots: Vec<(u32, u64)> = state.depots.iter().map(|d| (d.depot, d.manifest)).collect();
    assert_eq!(depots, vec![(501, 5011), (503, 5031)]);
    assert_eq!(state.depots[1].dlc_app, Some(600));
    assert_eq!(state.size_on_disk, 10_000 + 9_000 + 100 + 5_000);
    assert!(!env.game_dir().join(depot::resume::FILE_NAME).exists());
}

#[tokio::test]
async fn second_run_finds_it_up_to_date() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let again = env.install(Options::default()).await.unwrap();

    assert!(again.up_to_date);
    assert_eq!(again.skipped_depots, vec![NOT_INCLUDED]);
    assert_eq!(again.build_id, 1);
    assert_eq!(env.cdn.chunk_requests(), FRESH_CHUNKS, "nothing downloaded");
}

#[tokio::test]
async fn switching_branch_downloads_only_what_changed() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let out = env.install(beta()).await.unwrap();

    env.assert_files(&content::game_beta());
    assert!(!env.game_dir().join("data/old.txt").exists());
    assert_eq!(out.removed_files, 1);
    assert_eq!(out.build_id, 2);
    // One changed chunk of bin/game and the new file; the rest is reused.
    assert_eq!(env.cdn.chunk_requests(), FRESH_CHUNKS + 2);
    assert!(out.reused_bytes > 0);
    let state = env.library.app_state(GAME).unwrap().unwrap();
    assert_eq!(state.branch, "beta");
    assert!(
        state.depots.iter().any(|d| d.depot == 503),
        "DLC record kept"
    );
    // Later runs stay on the installed branch.
    assert!(env.install(Options::default()).await.unwrap().up_to_date);
}

#[tokio::test]
async fn verify_repairs_damaged_files() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    let pak = env.game_dir().join("data/a.pak");
    std::fs::write(&pak, vec![0u8; 9_000]).unwrap();
    std::fs::remove_file(env.game_dir().join("dlc/pack.pak")).unwrap();

    let out = env
        .install(Options {
            verify: true,
            ..Options::default()
        })
        .await
        .unwrap();

    env.assert_files(&content::game_v1());
    env.assert_files(&content::dlc_files());
    assert_eq!((out.files, out.unchanged_files), (4, 2));
}

#[tokio::test]
async fn a_stopped_download_resumes() {
    let env = env().await;
    env.cdn.stall_after(4);
    let progress = Arc::new(depot::Progress::default());
    // One at a time: chunks after the stalled one haven't started yet.
    progress.concurrency.store(1, Ordering::Relaxed);
    let first = env.install_with(Options::default(), progress.clone());
    let stop = async {
        // Wait for the resume record to note the first chunks (saved every 2 s).
        let record = env.game_dir().join(depot::resume::FILE_NAME);
        for _ in 0..100 {
            let saved = std::fs::read_to_string(&record).unwrap_or_default();
            if env.cdn.chunk_requests() > 4 && saved.lines().count() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        progress.stop.store(true, Ordering::Relaxed);
        env.cdn.release();
    };

    let (result, ()) = tokio::join!(first, stop);

    assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
    let unfinished = env.library.app_state(GAME).unwrap().unwrap();
    assert!(!unfinished.complete && unfinished.depots.is_empty());
    assert_eq!(env.library.installed().unwrap().len(), 1, "listed");
    let before = env.cdn.chunk_requests();
    env.install(Options::default()).await.unwrap();
    env.assert_files(&content::game_v1());
    assert!(env.library.app_state(GAME).unwrap().unwrap().complete);
    let resumed = env.cdn.chunk_requests() - before;
    assert!(resumed < FRESH_CHUNKS, "only the rest: {resumed}");
}

/// More than any disk has free: whatever still has to be written is refused.
fn no_room() -> Options {
    Options {
        keep_free: u64::MAX,
        ..Options::default()
    }
}

impl Env {
    /// Disk space a file of `len` bytes takes.
    fn blocks(&self, len: usize) -> u64 {
        let block = depot::space::disk(self.library.root()).unwrap().block;
        (len as u64).div_ceil(block) * block
    }

    fn blocks_of(&self, files: &[(&str, Vec<u8>)]) -> u64 {
        files.iter().map(|(_, data)| self.blocks(data.len())).sum()
    }
}

/// The figures of an install refused for lack of space.
fn refused(result: Result<Outcome, Error>) -> install::Space {
    match result {
        Err(Error::NoSpace(space)) => space,
        other => panic!("not refused: {other:?}"),
    }
}

#[tokio::test]
async fn an_install_that_does_not_fit_is_refused_before_the_download() {
    let env = env().await;

    let space = refused(env.install(no_room()).await);

    let whole = env.blocks_of(&content::game_v1()) + env.blocks_of(&content::dlc_files());
    assert_eq!((space.needed, space.others), (whole, 0));
    assert!(space.free > 0);
    assert_eq!(env.cdn.chunk_requests(), 0);
    assert!(env.library.app_state(GAME).unwrap().is_none(), "no record");
    assert!(!env.library.common().exists(), "no folder");
    // With room, the same install goes ahead.
    env.install(Options::default()).await.unwrap();
    env.assert_files(&content::game_v1());
}

#[tokio::test]
async fn a_resumed_install_needs_room_for_the_rest_only() {
    let env = env().await;
    let whole = refused(env.install(no_room()).await).needed;
    env.cdn.stall_after(4);
    let progress = Arc::new(depot::Progress::default());
    progress.concurrency.store(1, Ordering::Relaxed);
    let first = env.install_with(Options::default(), progress.clone());
    let stop = async {
        for _ in 0..100 {
            if env.cdn.chunk_requests() > 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        progress.stop.store(true, Ordering::Relaxed);
        env.cdn.release();
    };
    let (result, ()) = tokio::join!(first, stop);
    assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
    // bin/game is complete, data/a.pak has its full length and 2 chunks of 3.
    let part = env.game_dir().join("data/a.pak.steamcli-part");
    assert_eq!(std::fs::metadata(&part).unwrap().len(), 9_000);
    let chunks = env.cdn.chunk_requests();

    let space = refused(env.install(no_room()).await);

    let on_disk = env.blocks(10_000) + env.blocks(2 * fakecdn::CHUNK_SIZE);
    assert_eq!(space.needed, whole - on_disk);
    assert_eq!(env.cdn.chunk_requests(), chunks, "nothing downloaded");
    assert!(part.exists(), "what was downloaded stays");
    let listed = env.library.app_state(GAME).unwrap().unwrap();
    assert!(!listed.complete, "still to be resumed");
    env.install(Options::default()).await.unwrap();
    env.assert_files(&content::game_v1());
}

#[tokio::test]
async fn an_update_that_does_not_fit_leaves_the_game_as_it_was() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    let chunks = env.cdn.chunk_requests();
    let before = snapshot(&env.game_dir());

    let space = refused(
        env.install(Options {
            keep_free: u64::MAX,
            ..beta()
        })
        .await,
    );

    // bin/game is written beside the old one, which then makes room for new.txt.
    assert_eq!(space.needed, env.blocks(10_000));
    assert_eq!(env.cdn.chunk_requests(), chunks, "nothing downloaded");
    assert_eq!(snapshot(&env.game_dir()), before);
    let state = env.library.app_state(GAME).unwrap().unwrap();
    assert!(state.complete, "still installed");
    assert_eq!((state.branch.as_str(), state.build_id), ("public", 1));
}

#[tokio::test]
async fn nothing_to_write_always_fits() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let verified = env
        .install(Options {
            verify: true,
            ..no_room()
        })
        .await
        .unwrap();

    assert_eq!(verified.unchanged_files, verified.files);
    assert!(env.install(no_room()).await.unwrap().up_to_date);
}

#[tokio::test]
async fn another_running_download_keeps_its_space() {
    let env = env().await;
    let other = AppState {
        app_id: 530,
        name: "Other Game".into(),
        install_dir: "Other Game".into(),
        build_id: 0,
        size_on_disk: 0,
        last_updated: 0,
        depots: vec![],
        branch: "public".into(),
        language: "english".into(),
        os: "linux".into(),
        complete: false,
        disabled_dlc: vec![],
        shared_depots: vec![],
        install_scripts: Vec::new(),
    };
    let dir = env.library.common().join("Other Game");
    std::fs::create_dir_all(&dir).unwrap();
    install::acf::write(&env.library.app_manifest(530), &other, STEAM_ID).unwrap();
    let part = std::fs::File::create(dir.join("big.pak.steamcli-part")).unwrap();
    part.set_len(1 << 20).unwrap();

    let paused = refused(env.install(no_room()).await);
    let _running = env.library.lock(530).unwrap();
    let running = refused(env.install(no_room()).await);

    assert_eq!(paused.others, 0, "a paused one keeps nothing");
    assert_eq!(running.others, 1 << 20);
}

#[tokio::test]
async fn windows_version_on_request() {
    let env = env().await;

    let out = env
        .install(Options {
            os: Some("windows".into()),
            dlc: false,
            ..Options::default()
        })
        .await
        .unwrap();

    assert_eq!(out.os, "windows");
    env.assert_files(&content::windows_files());
    assert!(!env.game_dir().join("dlc").exists(), "--no-dlc");
    let state = env.library.app_state(GAME).unwrap().unwrap();
    assert_eq!(state.os, "windows");
    assert_eq!(state.depots.len(), 1);
}

#[tokio::test]
async fn dlc_bought_later_comes_with_the_next_update() {
    let mut env = env().await;
    env.owned.remove(&600);
    env.install(Options::default()).await.unwrap();
    assert!(!env.game_dir().join("dlc").exists());

    env.owned.insert(600);
    let check = install::check_update(&env.session, &env.library, GAME, &env.owned)
        .await
        .unwrap();
    assert!(check.update, "the DLC is an update");
    let out = env.install(Options::default()).await.unwrap();

    assert!(!out.up_to_date);
    env.assert_files(&content::dlc_files());
    let state = env.library.app_state(GAME).unwrap().unwrap();
    let dlc = state.depots.iter().find(|d| d.depot == 503).unwrap();
    assert_eq!(dlc.dlc_app, Some(600));
}

#[tokio::test]
async fn dlc_left_out_stays_out() {
    let env = env().await;
    env.install(Options {
        dlc: false,
        ..Options::default()
    })
    .await
    .unwrap();
    assert_eq!(
        env.library.app_state(GAME).unwrap().unwrap().disabled_dlc,
        vec![600]
    );

    let again = env.install(Options::default()).await.unwrap();

    assert!(again.up_to_date, "no DLC added");
    assert!(!env.game_dir().join("dlc").exists());
    let check = install::check_update(&env.session, &env.library, GAME, &env.owned)
        .await
        .unwrap();
    assert!(!check.update);
}

#[tokio::test]
async fn refuses_bad_requests() {
    let env = env().await;
    let with = |branch: &str| Options {
        branch: Some(branch.into()),
        ..Options::default()
    };

    let secret = env.install(with("secret")).await.unwrap_err();
    let missing = env.install(with("nope")).await.unwrap_err();
    let bad_os = env
        .install(Options {
            os: Some("amiga".into()),
            ..Options::default()
        })
        .await
        .unwrap_err();
    let _lock = env.library.lock(GAME).unwrap();
    let busy = env.install(Options::default()).await.unwrap_err();
    let unknown = install::install(
        &env.session,
        &env.library,
        999,
        &env.owned,
        &Options::default(),
        Arc::default(),
    )
    .await
    .unwrap_err();

    assert!(matches!(secret, Error::BranchPassword(_)), "{secret:?}");
    assert!(matches!(missing, Error::NoBranch(_)), "{missing:?}");
    assert!(matches!(bad_os, Error::Config(_)), "{bad_os:?}");
    assert!(matches!(busy, Error::Busy(GAME)), "{busy:?}");
    assert!(matches!(unknown, Error::UnknownApp(999)), "{unknown:?}");
}

#[tokio::test]
async fn uninstall_removes_files_and_record() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let removed = install::uninstall(&env.library, GAME).unwrap();

    assert_eq!(removed.name, "Tiny Game");
    assert!(!env.game_dir().exists());
    assert!(env.library.app_state(GAME).unwrap().is_none());
    assert!(env.library.cached_manifest(501, 5011).is_none());
    assert!(matches!(
        install::uninstall(&env.library, GAME),
        Err(Error::NotInstalled(GAME))
    ));
}

#[tokio::test]
async fn a_stop_before_the_download_changes_nothing() {
    let env = env().await;
    let progress = Arc::new(depot::Progress::default());
    progress.stop.store(true, Ordering::Relaxed);

    let result = env.install_with(Options::default(), progress).await;

    assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
    assert!(env.library.app_state(GAME).unwrap().is_none());
    assert_eq!(env.cdn.chunk_requests(), 0);
}

#[tokio::test]
async fn a_branch_with_the_same_files_updates_the_record() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let out = env.install(on_branch("staging")).await.unwrap();

    assert!(out.up_to_date);
    assert_eq!((out.branch.as_str(), out.build_id), ("staging", 4));
    let state = env.library.app_state(GAME).unwrap().unwrap();
    assert_eq!((state.branch.as_str(), state.build_id), ("staging", 4));
    assert_eq!(env.cdn.chunk_requests(), FRESH_CHUNKS, "nothing downloaded");
}

#[tokio::test]
async fn switching_os_needs_an_uninstall() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let same = env.install(on_os("linux")).await.unwrap();
    let other = env.install(on_os("windows")).await.unwrap_err();

    assert!(same.up_to_date);
    assert!(
        matches!(&other, Error::OsChange { installed, .. } if installed == "linux"),
        "{other:?}"
    );
}

fn in_place_of_the_other(os: &str) -> Options {
    Options {
        replace: true,
        ..on_os(os)
    }
}

#[tokio::test]
async fn a_replacement_that_does_not_fit_leaves_the_installed_version() {
    let env = env().await;
    env.install(on_os("windows")).await.unwrap();
    let chunks = env.cdn.chunk_requests();
    let before = snapshot(&env.game_dir());
    let acf = std::fs::read(env.library.app_manifest(GAME)).unwrap();

    let space = refused(
        env.install(Options {
            keep_free: u64::MAX,
            ..in_place_of_the_other("linux")
        })
        .await,
    );

    // Both have the DLC: what the installed version takes is free once it's gone.
    let (linux, windows) = (content::game_v1(), content::windows_files());
    assert_eq!(
        space.needed,
        env.blocks_of(&linux) - env.blocks_of(&windows)
    );
    assert_eq!(env.cdn.chunk_requests(), chunks, "nothing downloaded");
    assert_eq!(snapshot(&env.game_dir()), before);
    let now = std::fs::read(env.library.app_manifest(GAME)).unwrap();
    assert!(now == acf, "the record changed");
    assert!(env.install(Options::default()).await.unwrap().up_to_date);
}

#[tokio::test]
async fn a_replacement_takes_the_place_of_the_installed_version() {
    let env = env().await;
    env.install(Options {
        dlc: false,
        ..on_branch("staging")
    })
    .await
    .unwrap();
    std::fs::write(env.game_dir().join("mod.txt"), b"added by hand").unwrap();

    // It's smaller, so there is room whatever has to stay free.
    let out = env
        .install(Options {
            keep_free: u64::MAX,
            ..in_place_of_the_other("windows")
        })
        .await
        .unwrap();

    assert_eq!((out.os.as_str(), out.build_id), ("windows", 4));
    env.assert_files(&content::windows_files());
    let files: Vec<PathBuf> = snapshot(&env.game_dir()).into_iter().map(|f| f.0).collect();
    assert_eq!(files.len(), 1, "only the new version's: {files:?}");
    let state = env.library.app_state(GAME).unwrap().unwrap();
    assert!(state.complete);
    assert_eq!(
        (state.os.as_str(), state.branch.as_str()),
        ("windows", "staging")
    );
    assert_eq!(state.disabled_dlc, vec![600], "still left out");
    let depots: Vec<u32> = state.depots.iter().map(|d| d.depot).collect();
    assert_eq!(depots, vec![502]);
    assert!(env.library.cached_manifest(501, 5011).is_none());
    // The same again replaces nothing.
    let again = env.install(in_place_of_the_other("windows")).await.unwrap();
    assert!(again.up_to_date);
}

#[tokio::test]
async fn nothing_goes_for_a_version_that_can_not_be_installed() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    let before = snapshot(&env.game_dir());
    let stopped = Arc::new(depot::Progress::default());
    stopped.stop.store(true, Ordering::Relaxed);

    // Without the DLC there is nothing for macOS.
    let none = env
        .install(Options {
            dlc: false,
            ..in_place_of_the_other("macos")
        })
        .await;
    let stop = env
        .install_with(in_place_of_the_other("windows"), stopped)
        .await;

    assert!(matches!(none, Err(Error::NoContent { .. })), "{none:?}");
    assert!(matches!(stop, Err(Error::Stopped)), "{stop:?}");
    assert_eq!(snapshot(&env.game_dir()), before);
    let state = env.library.app_state(GAME).unwrap().unwrap();
    assert!(state.complete && state.os == "linux");
}

#[tokio::test]
async fn a_stopped_replacement_resumes_as_the_new_version() {
    let env = env().await;
    env.install(on_os("windows")).await.unwrap();
    let chunks = env.cdn.chunk_requests();
    env.cdn.stall_after(chunks + 4);
    let progress = Arc::new(depot::Progress::default());
    progress.concurrency.store(1, Ordering::Relaxed);
    let first = env.install_with(in_place_of_the_other("linux"), progress.clone());
    let stop = async {
        for _ in 0..100 {
            if env.cdn.chunk_requests() > chunks + 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        progress.stop.store(true, Ordering::Relaxed);
        env.cdn.release();
    };
    let (result, ()) = tokio::join!(first, stop);
    assert!(matches!(result, Err(Error::Stopped)), "{result:?}");
    assert!(!env.game_dir().join("game.exe").exists());
    let listed = env.library.app_state(GAME).unwrap().unwrap();
    assert!(!listed.complete && listed.os == "linux");

    // `--replace` again, as a frontend that always passes it, keeps what was downloaded.
    let out = env.install(in_place_of_the_other("linux")).await.unwrap();

    assert!(out.unchanged_files > 0, "{out:?}");
    env.assert_files(&content::game_v1());
    env.assert_files(&content::dlc_files());
}

#[tokio::test]
async fn an_unfinished_record_is_completed_and_checked() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    // As left by a verify that was stopped half-way.
    std::fs::write(env.game_dir().join("data/a.pak"), b"half").unwrap();
    let state = env.library.app_state(GAME).unwrap().unwrap();
    let path = env.library.app_manifest(GAME);
    let unfinished = AppState {
        complete: false,
        ..state
    };
    install::acf::write(&path, &unfinished, STEAM_ID).unwrap();

    let out = env.install(Options::default()).await.unwrap();

    assert!(!out.up_to_date);
    env.assert_files(&content::game_v1());
    assert!(env.library.app_state(GAME).unwrap().unwrap().complete);
}

#[tokio::test]
async fn a_damaged_record_is_an_error() {
    let env = env().await;
    std::fs::create_dir_all(env.library.steamapps()).unwrap();
    std::fs::write(env.library.app_manifest(GAME), "junk").unwrap();

    let err = env.install(Options::default()).await.unwrap_err();

    assert!(matches!(err, Error::Io { .. }), "{err:?}");
    let kept = std::fs::read_to_string(env.library.app_manifest(GAME)).unwrap();
    assert_eq!(kept, "junk", "not replaced");
}

#[test]
fn uninstall_removes_a_link_but_not_its_target() {
    let dir = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    std::fs::write(elsewhere.path().join("game"), b"x").unwrap();
    let library = Library::new(dir.path());
    std::fs::create_dir_all(library.common()).unwrap();
    std::os::unix::fs::symlink(elsewhere.path(), library.common().join("Linked")).unwrap();
    let state = AppState {
        app_id: 7,
        name: "Linked".into(),
        install_dir: "Linked".into(),
        build_id: 1,
        size_on_disk: 1,
        last_updated: 0,
        depots: vec![],
        branch: "public".into(),
        language: "english".into(),
        os: "linux".into(),
        complete: true,
        disabled_dlc: vec![],
        shared_depots: vec![],
        install_scripts: Vec::new(),
    };
    install::acf::write(&library.app_manifest(7), &state, STEAM_ID).unwrap();

    install::uninstall(&library, 7).unwrap();

    assert!(!library.common().join("Linked").exists());
    assert!(elsewhere.path().join("game").exists(), "target kept");
    assert!(library.app_state(7).unwrap().is_none());
}

impl Env {
    async fn check(&self) -> Result<install::UpdateCheck, Error> {
        install::check_update(&self.session, &self.library, GAME, &self.owned).await
    }

    /// Rewrite the install record, as if installed at another version.
    fn edit_record(&self, edit: impl FnOnce(&mut AppState)) {
        let mut state = self.library.app_state(GAME).unwrap().unwrap();
        edit(&mut state);
        install::acf::write(&self.library.app_manifest(GAME), &state, STEAM_ID).unwrap();
    }
}

/// Every file and folder under `dir`: path, contents, modification time.
fn snapshot(dir: &std::path::Path) -> Vec<(PathBuf, Vec<u8>, std::time::SystemTime)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let meta = entry.metadata().unwrap();
        let path = entry.path();
        if meta.is_dir() {
            out.push((path.clone(), Vec::new(), meta.modified().unwrap()));
            out.extend(snapshot(&path));
        } else {
            let data = std::fs::read(&path).unwrap();
            out.push((path, data, meta.modified().unwrap()));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

#[tokio::test]
async fn check_finds_an_up_to_date_game() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();

    let check = env.check().await.unwrap();

    // 504 is offered but not licensed: the update skips it, so no update.
    assert_eq!(
        check,
        install::UpdateCheck {
            app_id: GAME,
            name: "Tiny Game".into(),
            update: false,
            branch: "public".into(),
            build_id: 1,
            latest_build_id: 1,
            download_bytes: Some(0),
        }
    );
}

#[tokio::test]
async fn check_finds_a_new_manifest_on_the_installed_branch() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    env.edit_record(|s| {
        s.build_id = 0;
        s.depots[0].manifest = 5010;
    });

    let check = env.check().await.unwrap();

    assert!(check.update);
    assert_eq!((check.build_id, check.latest_build_id), (0, 1));
    assert_eq!(
        check.download_bytes, None,
        "app info gives no size for 5011"
    );
    // And the update agrees.
    assert!(!env.install(Options::default()).await.unwrap().up_to_date);
}

#[tokio::test]
async fn check_uses_the_installed_beta_branch() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    assert!(!env.check().await.unwrap().update, "public is current");
    // Installed on beta when beta still had public's files.
    env.edit_record(|s| s.branch = "beta".into());

    let check = env.check().await.unwrap();

    assert!(check.update, "beta has 5012");
    assert_eq!(check.branch, "beta");
    assert_eq!((check.build_id, check.latest_build_id), (1, 2));
    assert_eq!(check.download_bytes, Some(777));
}

#[tokio::test]
async fn check_downloads_and_writes_nothing() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    env.edit_record(|s| s.depots[0].manifest = 5010);
    // An install of the game is running: the check doesn't wait for it.
    let _lock = env.library.lock(GAME).unwrap();
    let requests = env.cdn.requests();
    let before = snapshot(env.library.root());

    assert!(env.check().await.unwrap().update);

    assert_eq!(env.cdn.requests(), requests, "no CDN request");
    assert_eq!(snapshot(env.library.root()), before, "no file changed");
}

#[tokio::test]
async fn check_reports_each_game_on_its_own() {
    let env = env().await;
    env.install(Options::default()).await.unwrap();
    // Installed, but Steam doesn't know it any more.
    let gone = AppState {
        app_id: 999,
        name: "Gone".into(),
        install_dir: "Gone".into(),
        ..env.library.app_state(GAME).unwrap().unwrap()
    };
    install::acf::write(&env.library.app_manifest(999), &gone, STEAM_ID).unwrap();

    let results =
        install::check_updates(&env.session, &env.library, &[999, GAME, 7], &env.owned).await;

    let ids: Vec<u32> = results.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, vec![999, GAME, 7]);
    assert!(
        matches!(results[0].1, Err(Error::UnknownApp(999))),
        "{:?}",
        results[0].1
    );
    assert!(!results[1].1.as_ref().unwrap().update);
    assert!(
        matches!(results[2].1, Err(Error::NotInstalled(7))),
        "{:?}",
        results[2].1
    );
}

const UBI: u32 = 520;
const REDIST: u32 = 700;

impl Env {
    async fn install_app(&self, app_id: u32) -> Result<Outcome, Error> {
        self.install_app_with(app_id, Arc::default()).await
    }

    async fn install_app_with(
        &self,
        app_id: u32,
        progress: Arc<depot::Progress>,
    ) -> Result<Outcome, Error> {
        install::install(
            &self.session,
            &self.library,
            app_id,
            &self.owned,
            &Options::default(),
            progress,
        )
        .await
    }

    fn redist_dir(&self) -> PathBuf {
        self.library.common().join("Shared Stuff")
    }

    /// (depot, app id) of every manifest request code asked for.
    fn code_requests(&self) -> Vec<(u32, u32)> {
        self._cm
            .received()
            .iter()
            .filter(|p| {
                p.header.target_job_name() == "ContentServerDirectory.GetManifestRequestCode#1"
            })
            .map(|p| {
                let r: proto::CContentServerDirectoryGetManifestRequestCodeRequest =
                    p.body().unwrap();
                (r.depot_id(), r.app_id())
            })
            .collect()
    }
}

/// Assassin's Creed Mirage's layout: its own depot, Ubisoft Connect (another app's depot whose
/// manifest the game lists) in the game's folder, and a Steamworks redistributable (a shared
/// install) in the redistributables' own folder and record.
#[tokio::test]
async fn other_apps_depots_go_where_steam_puts_them() {
    let env = env().await;

    let progress = Arc::new(depot::Progress::default());
    let out = env.install_app_with(UBI, progress.clone()).await.unwrap();

    assert!(!out.up_to_date);
    // One progress for the shared depot and the game's: done once the game's are in.
    assert_eq!(progress.phase(), depot::Phase::Done);
    let game = env.library.common().join("Ubi Game");
    for (name, data) in content::ubi_files()
        .iter()
        .chain(&content::launcher_files())
    {
        assert_eq!(&std::fs::read(game.join(name)).unwrap(), data, "{name}");
    }
    for (name, data) in content::redist_files() {
        assert_eq!(
            std::fs::read(env.redist_dir().join(name)).unwrap(),
            data,
            "{name}"
        );
        assert!(!game.join(name).exists(), "not in the game's folder");
    }
    let state = env.library.app_state(UBI).unwrap().unwrap();
    let depots: Vec<(u32, u64)> = state.depots.iter().map(|d| (d.depot, d.manifest)).collect();
    assert_eq!(depots, vec![(521, 5211), (522, 5221)]);
    assert_eq!(state.shared_depots, vec![(523, REDIST)]);
    // The redistributables' own record, as Steam keeps it: only what games use (not 524, 525).
    let redist = env.library.app_state(REDIST).unwrap().unwrap();
    assert_eq!(
        (
            redist.name.as_str(),
            redist.install_dir.as_str(),
            redist.build_id
        ),
        ("Shared Redist", "Shared Stuff", 7)
    );
    let depots: Vec<(u32, u64)> = redist
        .depots
        .iter()
        .map(|d| (d.depot, d.manifest))
        .collect();
    assert_eq!(depots, vec![(523, 5231)]);
    assert!(redist.complete);
    // Its install script, which a launch without Steam's client runs as Steam's does.
    assert_eq!(
        redist.install_scripts,
        vec![(
            523,
            r"_CommonRedist\vcredist\2022\installscript.vdf".to_string()
        )]
    );
    assert!(
        state.install_scripts.is_empty(),
        "the game has none of its own"
    );
    assert!(env.library.cached_manifest(523, 5231).is_some());
    // Request codes: a borrowed depot's with the app it comes from.
    let mut codes = env.code_requests();
    codes.sort_unstable();
    assert_eq!(codes, vec![(521, UBI), (522, 710), (523, REDIST)]);

    // Nothing to do the second time, for the game or its shared depot.
    let chunks = env.cdn.chunk_requests();
    let progress = Arc::new(depot::Progress::default());
    let again = env.install_app_with(UBI, progress.clone()).await.unwrap();
    assert!(again.up_to_date);
    assert_eq!(
        progress.phase(),
        depot::Phase::Done,
        "done with nothing to download too"
    );
    assert_eq!(env.cdn.chunk_requests(), chunks);
    // An update of the redistributables keeps to what is installed.
    assert!(env.install_app(REDIST).await.unwrap().up_to_date);
    assert_eq!(env.cdn.chunk_requests(), chunks);
}

#[tokio::test]
async fn shared_depots_are_refused_with_the_game() {
    let env = env().await;

    let space = refused(
        install::install(
            &env.session,
            &env.library,
            UBI,
            &env.owned,
            &no_room(),
            Arc::default(),
        )
        .await,
    );

    let whole = env.blocks_of(&content::ubi_files())
        + env.blocks_of(&content::launcher_files())
        + env.blocks_of(&content::redist_files());
    assert_eq!(space.needed, whole);
    assert_eq!(env.cdn.chunk_requests(), 0);
    assert!(env.library.installed().unwrap().is_empty());
    env.install_app(UBI).await.unwrap();
}

#[tokio::test]
async fn a_replacement_keeps_the_shared_depots_it_uses_too() {
    let env = env().await;
    env.install_app(UBI).await.unwrap();
    let replace = async |os, keep_free| {
        let opts = Options {
            keep_free,
            ..in_place_of_the_other(os)
        };
        let (session, library) = (&env.session, &env.library);
        install::install(session, library, UBI, &env.owned, &opts, Arc::default()).await
    };
    let shared = || env.library.app_state(UBI).unwrap().unwrap().shared_depots;
    let mac_file = env.redist_dir().join(content::mac_redist_files()[0].0);

    // Its own files are as large as the ones they replace; the shared depot comes on top.
    let space = refused(replace("macos", u64::MAX).await);
    assert_eq!(space.needed, env.blocks_of(&content::mac_redist_files()));
    assert_eq!(shared(), vec![(523, REDIST)]);

    replace("macos", 0).await.unwrap();
    assert_eq!(shared(), vec![(523, REDIST), (524, REDIST)]);
    assert!(mac_file.exists());

    let codes = env.code_requests().len();
    replace("linux", 0).await.unwrap();
    assert_eq!(shared(), vec![(523, REDIST)]);
    assert!(!mac_file.exists(), "only the macOS version used it");
    for (name, data) in content::redist_files() {
        assert!(std::fs::read(env.redist_dir().join(name)).unwrap() == data);
    }
    let asked = env.code_requests().split_off(codes);
    assert!(asked.iter().all(|(depot, _)| *depot != 523), "{asked:?}");
}

#[tokio::test]
async fn a_shared_app_alone_has_nothing_to_install() {
    let env = env().await;

    let result = env.install_app(REDIST).await;

    assert!(matches!(result, Err(Error::NoContent { .. })), "{result:?}");
    assert!(env.library.app_state(REDIST).unwrap().is_none());
}

#[tokio::test]
async fn a_shared_depot_missing_from_an_install_comes_with_the_next_update() {
    let env = env().await;
    env.install_app(UBI).await.unwrap();
    // As installed before steamcli knew shared depots: none, and not named by the game.
    install::uninstall(&env.library, UBI).unwrap();
    assert!(!env.redist_dir().exists());
    env.install_app(UBI).await.unwrap();
    let mut state = env.library.app_state(UBI).unwrap().unwrap();
    state.shared_depots.clear();
    install::acf::write(&env.library.app_manifest(UBI), &state, STEAM_ID).unwrap();
    std::fs::remove_file(env.library.app_manifest(REDIST)).unwrap();
    std::fs::remove_dir_all(env.redist_dir()).unwrap();
    let check = install::check_update(&env.session, &env.library, UBI, &env.owned)
        .await
        .unwrap();
    assert!(check.update, "the shared depot is missing");

    let out = env.install_app(UBI).await.unwrap();

    assert!(!out.up_to_date);
    assert!(env.redist_dir().join("_CommonRedist").exists());
    let state = env.library.app_state(UBI).unwrap().unwrap();
    assert_eq!(state.shared_depots, vec![(523, REDIST)]);
}

#[tokio::test]
async fn a_shared_depot_stays_while_another_game_uses_it() {
    let env = env().await;
    env.install_app(UBI).await.unwrap();
    // Another installed game naming the same shared depot.
    let other = AppState {
        app_id: 530,
        name: "Other Game".into(),
        install_dir: "Other Game".into(),
        ..env.library.app_state(UBI).unwrap().unwrap()
    };
    install::acf::write(&env.library.app_manifest(530), &other, STEAM_ID).unwrap();
    let redist_file = env
        .redist_dir()
        .join("_CommonRedist/vcredist/2022/VC_redist.x64.exe");
    // The redistributables themselves can't go while games use them.
    assert!(matches!(
        install::uninstall(&env.library, REDIST),
        Err(Error::Config(_))
    ));

    install::uninstall(&env.library, UBI).unwrap();

    assert!(redist_file.exists(), "Other Game still uses it");
    assert!(env.library.app_state(REDIST).unwrap().is_some());

    install::uninstall(&env.library, 530).unwrap();

    assert!(!redist_file.exists());
    assert!(!env.redist_dir().exists(), "its emptied folders go too");
    assert!(
        env.library.app_state(REDIST).unwrap().is_none(),
        "last depot gone"
    );
    assert!(env.library.cached_manifest(523, 5231).is_none());
}
