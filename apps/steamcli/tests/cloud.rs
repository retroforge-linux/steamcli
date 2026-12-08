//! End to end: the real `steamcli` binary syncs Tiny Game's Cloud saves
//! (see `common/content.rs`) with the fake Cloud, in a temporary library
//! and home.

#[path = "../../../crates/steamcli-core/tests/common/mod.rs"]
mod common;
mod support;

use common::content;
use common::{STEAM_ID, script_logon};
use fakecdn::FakeCdn;
use fakecloud::FakeCloud;
use fakecm::FakeCm;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use support::{last, result, text};

const BIN: &str = env!("CARGO_BIN_EXE_steamcli");
const SLOT1: &str = "%WinMyDocuments%Tiny Game/slot1";
const SLOT2: &str = "%WinMyDocuments%Tiny Game/slot2";

struct Env {
    cm: FakeCm,
    _cdn: FakeCdn,
    cloud: FakeCloud,
    config: tempfile::TempDir,
    library: tempfile::TempDir,
    home: tempfile::TempDir,
}

async fn env() -> Env {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);
    common::library::script_library(&cm).await;
    let cdn = FakeCdn::start().await;
    content::publish(&cdn);
    content::script_content(&cm, cdn.host());
    let cloud = FakeCloud::start(&cm).await;
    let config = tempfile::tempdir().unwrap();
    let json = format!(
        r#"{{"account_name":"alice","steam_id":{STEAM_ID},"refresh_token":"saved-token"}}"#
    );
    std::fs::write(config.path().join("credentials.json"), json).unwrap();
    Env {
        cm,
        _cdn: cdn,
        cloud,
        config,
        library: tempfile::tempdir().unwrap(),
        home: tempfile::tempdir().unwrap(),
    }
}

impl Env {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("STEAMCLI_CM_URL", self.cm.url())
            .env("STEAMCLI_TOKEN_STORE", "file")
            .env("STEAMCLI_CONFIG_DIR", self.config.path())
            .env("STEAMCLI_LIBRARY", self.library.path())
            .env("HOME", self.home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    async fn run(&self, args: &[&str]) -> Output {
        let mut cmd = self.command(args);
        tokio::task::spawn_blocking(move || cmd.output().unwrap())
            .await
            .unwrap()
    }

    async fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args).await;
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stdout)
    }

    /// `WinMyDocuments/Tiny Game/` of the Linux version.
    fn docs(&self, name: &str) -> PathBuf {
        self.home
            .path()
            .join(".local/share/TinyGame/Tiny Game")
            .join(name)
    }
}

fn write(path: &Path, data: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, data).unwrap();
}

#[tokio::test]
async fn sync_then_list() {
    let env = env().await;
    env.cloud.put(SLOT1, b"slot one", 1_700_000_000);
    write(&env.docs("slot2"), b"slot two");

    let synced = env.ok(&["cloud", "sync", "500"]).await;
    let listed = env.ok(&["cloud", "list", "500"]).await;
    let json = env.run(&["cloud", "sync", "500", "--json"]).await;

    assert_eq!(synced.trim(), "Tiny Game: 1 downloaded, 1 uploaded.");
    assert_eq!(std::fs::read(env.docs("slot1")).unwrap(), b"slot one");
    assert_eq!(env.cloud.get(SLOT2).unwrap(), b"slot two");
    assert!(
        listed.contains("linux version's save locations"),
        "{listed}"
    );
    assert!(listed.contains("2 files"), "{listed}");
    assert_eq!(listed.matches("in sync").count(), 2, "{listed}");
    assert_eq!(last(&json.stdout, "result")["command"], "cloud sync");
    let files = result(&json.stdout)["files"].clone();
    assert_eq!(files[0]["name"], SLOT1);
    assert_eq!(files[0]["action"], "in_sync");
    assert!(
        files[0]["path"]
            .as_str()
            .unwrap()
            .ends_with("Tiny Game/slot1")
    );
}

#[tokio::test]
async fn conflicts_and_apps_without_cloud() {
    let env = env().await;
    env.cloud.put(SLOT1, b"slot one", 1_700_000_000);
    env.ok(&["cloud", "sync", "500"]).await;
    write(&env.docs("slot1"), b"mine");
    env.cloud.put(SLOT1, b"theirs", 1_700_000_100);

    let refused = env.run(&["cloud", "sync", "500", "--json"]).await;
    let dry = env
        .run(&["cloud", "sync", "500", "--dry-run", "--json"])
        .await;
    let kept = env
        .ok(&["cloud", "sync", "500", "--prefer", "remote"])
        .await;
    let none = env.run(&["cloud", "list", "70", "--json"]).await;

    assert_eq!(refused.status.code(), Some(1));
    let error = last(&refused.stdout, "error");
    assert_eq!(error["code"], "cloud_conflict");
    assert!(error["message"].as_str().unwrap().contains("--prefer"));
    let planned = result(&dry.stdout);
    assert_eq!(planned["dry_run"], true);
    assert_eq!(planned["files"][0]["action"], "conflict");
    assert_eq!(kept.trim(), "Tiny Game: 1 downloaded.");
    assert_eq!(std::fs::read(env.docs("slot1")).unwrap(), b"theirs");
    assert_eq!(last(&none.stdout, "error")["code"], "no_cloud");
}

#[tokio::test]
async fn delete_asks_or_needs_yes() {
    let env = env().await;
    env.cloud.put(SLOT1, b"slot one", 1_700_000_000);
    env.cloud.put(SLOT2, b"slot two", 1_700_000_000);
    env.ok(&["cloud", "sync", "500"]).await;

    let unasked = env.run(&["cloud", "delete", "500", SLOT1, "--json"]).await;
    let deleted = env.ok(&["cloud", "delete", "500", SLOT1, "--yes"]).await;
    let all = env
        .run(&["cloud", "delete", "500", "--all", "--yes", "--json"])
        .await;
    let usage = env.run(&["cloud", "delete", "500"]).await;

    assert_eq!(
        last(&unasked.stdout, "error")["code"],
        "confirmation_required"
    );
    assert_eq!(
        deleted.trim(),
        "Tiny Game: 1 file deleted from Steam Cloud and here."
    );
    assert_eq!(last(&all.stdout, "result")["command"], "cloud delete");
    assert_eq!(result(&all.stdout)["files"][0]["name"], SLOT2);
    assert_eq!(result(&all.stdout)["files"][0]["action"], "delete");
    assert!(env.cloud.get(SLOT1).is_none() && env.cloud.get(SLOT2).is_none());
    assert!(!env.docs("slot1").exists() && !env.docs("slot2").exists());
    assert_eq!(usage.status.code(), Some(2));
}
