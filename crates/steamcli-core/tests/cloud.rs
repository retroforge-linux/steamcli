//! Steam Cloud sync of Tiny Game (see `common/content.rs` for its Cloud
//! config) with the fake Cloud, into a temporary library and home.

mod common;

use common::content;
use common::library::script_library;
use common::{STEAM_ID, script_logon};
use fakecdn::FakeCdn;
use fakecloud::FakeCloud;
use fakecm::FakeCm;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use steamcli_core::cloud::{self, Action, HomeDirs, Options, Prefer, Report, Selection};
use steamcli_core::install::{self, Library};
use steamcli_core::session::{self, Endpoint, Session};
use steamcli_core::{Credentials, Error, library};

const GAME: u32 = 500;
const ACCOUNT: u64 = STEAM_ID & 0xffff_ffff;
const SLOT1: &str = "%WinMyDocuments%Tiny Game/slot1";
const SLOT2: &str = "%WinMyDocuments%Tiny Game/slot2";
const T1: u64 = 1_700_000_000;
const T2: u64 = 1_700_000_100;

struct Env {
    _cm: FakeCm,
    _cdn: FakeCdn,
    cloud: FakeCloud,
    dir: tempfile::TempDir,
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
    let cloud = FakeCloud::start(&cm).await;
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
    let library = Library::new(dir.path().join("library"));
    Env {
        _cm: cm,
        _cdn: cdn,
        cloud,
        dir,
        library,
        session,
        owned,
    }
}

impl Env {
    fn opts(&self) -> Options {
        let home = self.dir.path().join("home");
        Options {
            home: Some(HomeDirs {
                data: home.join(".local/share"),
                config: home.join(".config"),
                home,
            }),
            ..Options::default()
        }
    }

    fn prefer(&self, side: Prefer) -> Options {
        Options {
            prefer: Some(side),
            ..self.opts()
        }
    }

    async fn sync(&self, opts: &Options) -> Result<Report, Error> {
        cloud::sync(&self.session, &self.library, GAME, opts).await
    }

    async fn delete(&self, which: Selection, yes: bool) -> Result<Option<Report>, Error> {
        cloud::delete(
            &self.session,
            &self.library,
            GAME,
            &which,
            &self.opts(),
            |_| yes,
        )
        .await
    }

    /// Where the game's API files are kept.
    fn api(&self, name: &str) -> PathBuf {
        self.library
            .root()
            .join(format!("userdata/{ACCOUNT}/{GAME}/remote"))
            .join(name)
    }

    /// `WinMyDocuments/Tiny Game/`, for the Linux version.
    fn docs(&self, name: &str) -> PathBuf {
        self.dir
            .path()
            .join("home/.local/share/TinyGame/Tiny Game")
            .join(name)
    }

    /// Cloud and computer with two files each, then synced.
    async fn synced(self) -> Env {
        self.cloud.zip_downloads(true);
        self.cloud.put("api.dat", b"from cloud", T1);
        self.cloud.put(SLOT1, b"slot one", T2);
        write(&self.docs("slot2"), b"slot two");
        write(&self.api("local.dat"), b"local api");
        self.sync(&self.opts()).await.unwrap();
        self
    }
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

fn read(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn mtime(path: &Path) -> u64 {
    let t = std::fs::metadata(path).unwrap().modified().unwrap();
    t.duration_since(UNIX_EPOCH).unwrap().as_secs()
}

fn action(report: &Report, name: &str) -> Action {
    report
        .files
        .iter()
        .find(|f| f.name == name)
        .unwrap_or_else(|| panic!("{name} not in {report:#?}"))
        .action
}

#[tokio::test]
async fn first_sync_brings_both_sides_level() {
    let env = env().await;
    env.cloud.zip_downloads(true);
    env.cloud.put("api.dat", b"from cloud", T1);
    env.cloud.put(SLOT1, b"slot one", T2);
    write(&env.docs("slot2"), b"slot two");
    write(&env.api("local.dat"), b"local api");

    let first = env.sync(&env.opts()).await.unwrap();
    let second = env.sync(&env.opts()).await.unwrap();

    assert_eq!(
        (first.count(Action::Download), first.count(Action::Upload)),
        (2, 2)
    );
    assert_eq!(first.os, "linux");
    assert_eq!(read(&env.api("api.dat")), b"from cloud");
    assert_eq!(read(&env.docs("slot1")), b"slot one");
    assert_eq!(mtime(&env.docs("slot1")), T2, "keeps the Cloud's time");
    assert_eq!(env.cloud.get(SLOT2).unwrap(), b"slot two");
    assert_eq!(env.cloud.get("local.dat").unwrap(), b"local api");
    assert_eq!(
        env.cloud.time("local.dat"),
        Some(mtime(&env.api("local.dat")))
    );
    let batches = env.cloud.batches();
    assert_eq!(batches.len(), 1, "nothing to send the second time");
    assert_eq!(batches[0].uploads, [SLOT2, "local.dat"]);
    assert_eq!(batches[0].result, Some(1));
    assert_eq!(second.count(Action::InSync), 4, "{second:#?}");
}

#[tokio::test]
async fn changes_and_deletions_flow_both_ways() {
    let env = env().await.synced().await;
    write(&env.docs("slot2"), b"slot two, later");
    env.cloud.put(SLOT1, b"slot one, elsewhere", T2 + 1);
    std::fs::remove_file(env.api("api.dat")).unwrap();
    env.cloud.delete("local.dat");

    let r = env.sync(&env.opts()).await.unwrap();

    assert_eq!(action(&r, SLOT2), Action::Upload);
    assert_eq!(action(&r, SLOT1), Action::Download);
    assert_eq!(action(&r, "api.dat"), Action::DeleteRemote);
    assert_eq!(action(&r, "local.dat"), Action::DeleteLocal);
    assert_eq!(env.cloud.get(SLOT2).unwrap(), b"slot two, later");
    assert_eq!(read(&env.docs("slot1")), b"slot one, elsewhere");
    assert_eq!(env.cloud.get("api.dat"), None);
    assert!(!env.api("local.dat").exists());
    assert_eq!(env.cloud.batches()[1].deletes, ["api.dat"]);
    let again = env.sync(&env.opts()).await.unwrap();
    assert_eq!(again.count(Action::InSync), 2, "{again:#?}");
    assert_eq!(again.count(Action::Forget), 0, "forgotten once");
}

#[tokio::test]
async fn conflicts_change_nothing_until_a_side_is_chosen() {
    let env = env().await.synced().await;
    write(&env.docs("slot1"), b"mine");
    env.cloud.put(SLOT1, b"theirs", T2 + 1);

    let refused = env.sync(&env.opts()).await;
    let dry = cloud::sync(
        &env.session,
        &env.library,
        GAME,
        &Options {
            dry_run: true,
            ..env.opts()
        },
    )
    .await
    .unwrap();
    let listed = cloud::list(&env.session, &env.library, GAME, &env.opts())
        .await
        .unwrap();

    assert!(
        matches!(refused, Err(Error::CloudConflict(1))),
        "{refused:?}"
    );
    assert_eq!(read(&env.docs("slot1")), b"mine");
    assert_eq!(env.cloud.get(SLOT1).unwrap(), b"theirs");
    assert_eq!(action(&dry, SLOT1), Action::Conflict);
    assert!(dry.dry_run);
    assert_eq!(action(&listed, SLOT1), Action::Conflict);
    assert_eq!(listed.quota.as_ref().map(|q| q.files), Some(4));
    env.sync(&env.prefer(Prefer::Remote)).await.unwrap();
    assert_eq!(read(&env.docs("slot1")), b"theirs");
    write(&env.docs("slot1"), b"mine again");
    env.cloud.put(SLOT1, b"theirs again", T2 + 2);
    env.sync(&env.prefer(Prefer::Local)).await.unwrap();
    assert_eq!(env.cloud.get(SLOT1).unwrap(), b"mine again");
}

#[tokio::test]
async fn game_folder_saves_need_the_game_installed() {
    let env = env().await;
    env.cloud.put("%GameInstall%saves/1.sav", b"save one", T1);

    let before = cloud::list(&env.session, &env.library, GAME, &env.opts())
        .await
        .unwrap();
    install::install(
        &env.session,
        &env.library,
        GAME,
        &env.owned,
        &install::Options::default(),
        Arc::default(),
    )
    .await
    .unwrap();
    let saves = env.library.common().join("Tiny Game/saves");
    write(&saves.join("2.sav"), b"save two");
    write(&saves.join("notes.txt"), b"not a save");
    let after = env.sync(&env.opts()).await.unwrap();

    let skipped = &before.files[0];
    assert_eq!(skipped.action, Action::Skip);
    assert!(
        skipped
            .reason
            .as_deref()
            .unwrap()
            .contains("isn't installed")
    );
    assert_eq!(read(&saves.join("1.sav")), b"save one");
    assert_eq!(
        env.cloud.get("%GameInstall%saves/2.sav").unwrap(),
        b"save two"
    );
    assert!(after.files.iter().all(|f| !f.name.contains("notes")));
}

#[tokio::test]
async fn a_moved_save_is_not_taken_for_deleted() {
    let env = env().await.synced().await;
    let prefix = env.dir.path().join("wine");
    let documents = prefix.join("drive_c/users/steamuser/Documents");
    std::fs::create_dir_all(&documents).unwrap();

    // The Windows version keeps the same saves in the prefix, still empty.
    let r = env
        .sync(&Options {
            os: Some("windows".into()),
            prefix: Some(prefix),
            ..env.opts()
        })
        .await
        .unwrap();

    assert_eq!(action(&r, SLOT1), Action::Download);
    assert_eq!(action(&r, SLOT2), Action::Download);
    assert_eq!(action(&r, "api.dat"), Action::InSync);
    assert_eq!(read(&documents.join("Tiny Game/slot1")), b"slot one");
    assert!(env.cloud.get(SLOT1).is_some() && env.cloud.get(SLOT2).is_some());
}

#[tokio::test]
async fn damaged_downloads_are_refused() {
    let env = env().await;
    env.cloud.put("api.dat", b"from cloud", T1);
    env.cloud.tamper(true);

    write(&env.api("local.dat"), b"local api");

    let r = env.sync(&env.opts()).await.unwrap();

    // Skipped with the reason; the rest of the sync goes on.
    let api = r.files.iter().find(|f| f.name == "api.dat").unwrap();
    assert_eq!(api.action, Action::Skip);
    assert!(
        api.reason.as_deref().unwrap().contains("damaged"),
        "{api:?}"
    );
    assert_eq!(action(&r, "local.dat"), Action::Upload);
    assert!(!env.api("api.dat").exists());
    assert!(!env.api("api.dat.steamcli-part").exists());
}

#[tokio::test]
async fn apps_without_cloud_and_busy_apps() {
    let env = env().await;

    let none = cloud::sync(&env.session, &env.library, 70, &env.opts()).await;
    let _lock = env.library.lock(GAME).unwrap();
    let busy = env.sync(&env.opts()).await;

    assert!(matches!(none, Err(Error::NoCloud(70))), "{none:?}");
    assert!(matches!(busy, Err(Error::Busy(GAME))), "{busy:?}");
}

#[tokio::test]
async fn a_lost_folder_is_restored_not_deleted() {
    let env = env().await.synced().await;
    // A reinstall, a fresh prefix: the whole save folder is gone.
    std::fs::remove_dir_all(env.dir.path().join("home/.local/share/TinyGame")).unwrap();

    let r = env.sync(&env.opts()).await.unwrap();

    assert_eq!(action(&r, SLOT1), Action::Download);
    assert_eq!(action(&r, SLOT2), Action::Download);
    assert_eq!(read(&env.docs("slot2")), b"slot two");
    assert!(env.cloud.get(SLOT1).is_some() && env.cloud.get(SLOT2).is_some());
}

#[tokio::test]
async fn losing_every_file_is_a_conflict_that_keeps_them() {
    let env = env().await.synced().await;
    for f in [
        env.docs("slot1"),
        env.docs("slot2"),
        env.api("api.dat"),
        env.api("local.dat"),
    ] {
        std::fs::remove_file(f).unwrap();
    }

    let refused = env.sync(&env.opts()).await;
    let restored = env.sync(&env.prefer(Prefer::Local)).await.unwrap();

    assert!(
        matches!(refused, Err(Error::CloudConflict(4))),
        "{refused:?}"
    );
    assert_eq!(restored.count(Action::Download), 4, "{restored:#?}");
    assert_eq!(read(&env.docs("slot1")), b"slot one");
    assert_eq!(env.cloud.get("local.dat").unwrap(), b"local api");
}

#[tokio::test]
async fn uploads_count_once_their_batch_is_complete() {
    let env = env().await.synced().await;
    write(&env.docs("slot2"), b"slot two, later");
    env.cloud.fail_batches(true);

    let failed = env.sync(&env.opts()).await;
    env.cloud.fail_batches(false);
    let again = env.sync(&env.opts()).await.unwrap();

    assert!(failed.is_err());
    // Steam dropped the batch: the newer save is sent again, not replaced.
    assert_eq!(action(&again, SLOT2), Action::Upload);
    assert_eq!(read(&env.docs("slot2")), b"slot two, later");
    assert_eq!(env.cloud.get(SLOT2).unwrap(), b"slot two, later");
}

#[tokio::test]
async fn symlinked_saves_are_left_alone() {
    let env = env().await.synced().await;
    let secret = env.dir.path().join("secret");
    std::fs::write(&secret, b"private key").unwrap();
    std::fs::remove_file(env.docs("slot1")).unwrap();
    std::os::unix::fs::symlink(&secret, env.docs("slot1")).unwrap();
    env.cloud.put(SLOT1, b"slot one, elsewhere", T2 + 1);

    let r = env.sync(&env.opts()).await.unwrap();

    let slot1 = r.files.iter().find(|f| f.name == SLOT1).unwrap();
    assert_eq!(slot1.action, Action::Skip);
    assert!(slot1.reason.as_deref().unwrap().contains("symbolic link"));
    assert_eq!(read(&secret), b"private key");
    assert_eq!(env.cloud.get(SLOT1).unwrap(), b"slot one, elsewhere");
}

#[tokio::test]
async fn a_games_only_save_is_not_deleted_from_the_cloud() {
    let env = env().await;
    env.cloud.put("api.dat", b"the only save", T1);
    env.sync(&env.opts()).await.unwrap();
    // Its folder is still there (the record too), the file is not.
    std::fs::remove_file(env.api("api.dat")).unwrap();

    let refused = env.sync(&env.opts()).await;
    let restored = env.sync(&env.prefer(Prefer::Local)).await.unwrap();

    assert!(
        matches!(refused, Err(Error::CloudConflict(1))),
        "{refused:?}"
    );
    assert_eq!(action(&restored, "api.dat"), Action::Download);
    assert_eq!(read(&env.api("api.dat")), b"the only save");
    assert_eq!(env.cloud.get("api.dat").unwrap(), b"the only save");
}

#[tokio::test]
async fn deleting_takes_files_off_both_sides_for_good() {
    let env = env().await.synced().await;
    let names = |n: &[&str]| Selection::Names(n.iter().map(|s| s.to_string()).collect());

    let declined = env.delete(names(&[SLOT1]), false).await.unwrap();
    let unknown = env.delete(names(&[SLOT1, "nope"]), true).await;
    assert!(declined.is_none());
    assert!(matches!(unknown, Err(Error::Config(_))), "{unknown:?}");
    assert!(env.cloud.get(SLOT1).is_some() && env.docs("slot1").exists());

    let done = env.delete(names(&[SLOT1]), true).await.unwrap().unwrap();
    let after = env.sync(&env.opts()).await.unwrap();

    assert_eq!(action(&done, SLOT1), Action::Delete);
    assert!(env.cloud.get(SLOT1).is_none() && !env.docs("slot1").exists());
    // Forgotten by the record: not brought back by the next sync.
    assert!(
        after.files.iter().all(|f| f.action == Action::InSync),
        "{after:#?}"
    );
}

#[tokio::test]
async fn deleting_everything_is_only_done_here_once_the_cloud_has() {
    let env = env().await.synced().await;
    env.cloud.fail_batches(true);

    let failed = env.delete(Selection::All, true).await;
    env.cloud.fail_batches(false);
    let all = env.delete(Selection::All, true).await.unwrap().unwrap();
    let none = env.delete(Selection::All, true).await.unwrap().unwrap();

    assert!(failed.is_err());
    assert_eq!(all.count(Action::Delete), 4, "{all:#?}");
    for name in [SLOT1, SLOT2, "api.dat", "local.dat"] {
        assert!(env.cloud.get(name).is_none(), "{name}");
    }
    assert!(!env.docs("slot2").exists() && !env.api("local.dat").exists());
    assert!(none.files.is_empty());
}

#[tokio::test]
async fn a_half_done_delete_is_finished_by_another() {
    let env = env().await.synced().await;
    // As if Steam applied the delete, then failed the batch.
    env.cloud.delete(SLOT1);
    write(&env.docs("slot2"), b"slot two, not uploaded");
    let name = |n: &str| Selection::Names(vec![n.to_string()]);
    let mut shown = None;

    let done = env.delete(name(SLOT1), true).await.unwrap().unwrap();
    cloud::delete(
        &env.session,
        &env.library,
        GAME,
        &name(SLOT2),
        &env.opts(),
        |plan| {
            shown = Some(plan.clone());
            false
        },
    )
    .await
    .unwrap();

    assert_eq!(action(&done, SLOT1), Action::Delete);
    assert!(!env.docs("slot1").exists());
    let slot2 = &shown.unwrap().files[0];
    assert!(
        slot2.reason.as_deref().unwrap().contains("never uploaded"),
        "{slot2:?}"
    );
    assert!(env.docs("slot2").exists());
}
