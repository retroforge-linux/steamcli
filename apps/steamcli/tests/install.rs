//! End to end: the real `steamcli` binary installs Tiny Game (see
//! `common/content.rs`) from the fake CM and CDN into a temporary library.

#[path = "../../../crates/steamcli-core/tests/common/mod.rs"]
mod common;

use common::content::{self, FRESH_CHUNKS};
use common::{STEAM_ID, script_logon};
use fakecdn::FakeCdn;
use fakecm::FakeCm;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_steamcli");

struct Env {
    cm: FakeCm,
    cdn: FakeCdn,
    config: tempfile::TempDir,
    library: tempfile::TempDir,
}

async fn env() -> Env {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);
    common::library::script_library(&cm).await;
    let cdn = FakeCdn::start().await;
    content::publish(&cdn);
    content::script_content(&cm, cdn.host());
    let config = tempfile::tempdir().unwrap();
    let json = format!(
        r#"{{"account_name":"alice","steam_id":{STEAM_ID},"refresh_token":"saved-token"}}"#
    );
    std::fs::write(config.path().join("credentials.json"), json).unwrap();
    Env {
        cm,
        cdn,
        config,
        library: tempfile::tempdir().unwrap(),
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
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run to completion off the async runtime (the fakes live on it).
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

    fn game_dir(&self) -> PathBuf {
        self.library.path().join("steamapps/common/Tiny Game")
    }

    fn assert_files(&self, files: &[(&str, Vec<u8>)]) {
        for (name, data) in files {
            let got = std::fs::read(self.game_dir().join(name)).unwrap();
            assert!(got == *data, "{name} differs");
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn install_list_update_and_uninstall() {
    let env = env().await;

    let installed = env.ok(&["install", "500"]).await;
    assert!(
        installed.starts_with("Installed Tiny Game (build 1, linux)"),
        "{installed}"
    );
    assert!(installed.contains("Skipped depots your license doesn't include: 504."));
    env.assert_files(&content::game_v1());
    let acf = std::fs::read_to_string(env.library.path().join("steamapps/appmanifest_500.acf"));
    assert!(acf.unwrap().contains("Tiny Game"));

    let list = env.ok(&["installed"]).await;
    assert!(list.lines().nth(1).unwrap().contains("Tiny Game"), "{list}");
    let current = env.ok(&["update", "--all"]).await;
    assert!(
        current.starts_with("Tiny Game is up to date (build 1, linux)."),
        "{current}"
    );

    let switched = env.ok(&["install", "500", "--branch", "staging"]).await;
    assert!(
        switched.starts_with("Tiny Game is up to date (build 4"),
        "{switched}"
    );
    let back = env.ok(&["install", "500", "--branch", "public"]).await;
    assert!(
        back.starts_with("Tiny Game is up to date (build 1"),
        "{back}"
    );
    let beta = env
        .ok(&["install", "500", "--branch", "beta", "--json"])
        .await;
    let beta: serde_json::Value = serde_json::from_str(&beta).unwrap();
    assert_eq!(
        (beta["build_id"].as_u64(), beta["removed_files"].as_u64()),
        (Some(2), Some(1))
    );
    env.assert_files(&content::game_beta());
    let public = env.ok(&["install", "500", "--branch", "public"]).await;
    assert!(
        public.starts_with("Updated Tiny Game (build 1, linux)"),
        "{public}"
    );

    let refused = env.run(&["uninstall", "500"]).await;
    assert!(!refused.status.success());
    assert!(text(&refused.stderr).contains("--yes"));
    let removed = env.ok(&["uninstall", "500", "--yes"]).await;
    assert!(removed.starts_with("Removed Tiny Game"), "{removed}");
    assert!(!env.game_dir().exists());
    assert!(
        env.ok(&["installed"])
            .await
            .starts_with("Nothing installed")
    );
}

#[tokio::test]
async fn a_killed_download_resumes() {
    let env = env().await;
    env.cdn.stall_after(4);
    let mut child = env.command(&["install", "500"]).spawn().unwrap();
    let record = env.game_dir().join(depot::resume::FILE_NAME);
    let mut noted = false;
    for _ in 0..100 {
        let saved = std::fs::read_to_string(&record).unwrap_or_default();
        if env.cdn.chunk_requests() >= 4 && saved.lines().count() > 1 {
            noted = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    child.kill().unwrap();
    let _ = child.wait();
    env.cdn.release();
    assert!(noted, "the resume record never noted a chunk");

    let before = env.cdn.chunk_requests();
    env.ok(&["install", "500"]).await;

    env.assert_files(&content::game_v1());
    let resumed = env.cdn.chunk_requests() - before;
    assert!(resumed < FRESH_CHUNKS, "only the rest: {resumed}");
}

#[tokio::test]
async fn verify_repairs_a_damaged_file() {
    let env = env().await;
    env.ok(&["install", "500", "--no-dlc"]).await;
    std::fs::write(env.game_dir().join("bin/game"), b"broken").unwrap();

    let out = env.ok(&["verify", "500"]).await;

    assert!(
        out.starts_with("Verified Tiny Game: 3 files checked, 1 repaired."),
        "{out}"
    );
    env.assert_files(&content::game_v1());
}

#[tokio::test]
async fn commands_on_apps_not_installed_fail() {
    let env = env().await;

    for args in [
        &["verify", "500"][..],
        &["update", "500"],
        &["uninstall", "500", "--yes"],
    ] {
        let out = env.run(args).await;
        assert!(!out.status.success(), "{args:?}");
        let err = text(&out.stderr);
        assert!(err.contains("not installed"), "{args:?}: {err}");
    }
    let nothing = env.ok(&["update", "--all"]).await;
    assert_eq!(nothing.trim(), "Nothing installed.");
}

#[tokio::test]
async fn ctrl_c_stops_and_the_next_run_resumes() {
    let env = env().await;
    env.cdn.stall_after(4);
    let child = env.command(&["install", "500"]).spawn().unwrap();
    let pid = child.id().to_string();
    for _ in 0..100 {
        if env.cdn.chunk_requests() > 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let interrupt = || {
        let status = Command::new("sh")
            .args(["-c", &format!("kill -INT {pid}")])
            .status()
            .unwrap();
        assert!(status.success());
    };

    // The first waits for the stalled chunks; the second quits at once.
    interrupt();
    tokio::time::sleep(Duration::from_millis(500)).await;
    interrupt();
    let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();
    env.cdn.release();

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("Stopping"));
    let listed = env.ok(&["installed"]).await;
    assert!(listed.contains("unfinished"), "{listed}");
    env.ok(&["install", "500"]).await;
    env.assert_files(&content::game_v1());
    assert!(!env.ok(&["installed"]).await.contains("unfinished"));
}
