//! End to end: the real `steamcli` binary installs Tiny Game (see
//! `common/content.rs`) from the fake CM and CDN into a temporary library.

#[path = "../../../crates/steamcli-core/tests/common/mod.rs"]
mod common;
mod support;

use common::content::{self, FRESH_CHUNKS};
use common::{STEAM_ID, script_logon};
use fakecdn::FakeCdn;
use fakecm::FakeCm;
use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use support::{last, of_type, result, text};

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
        .run(&["install", "500", "--branch", "beta", "--json"])
        .await;
    assert_eq!(last(&beta.stdout, "result")["command"], "install");
    let beta = result(&beta.stdout);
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
    let pid = child.id();
    for _ in 0..100 {
        if env.cdn.chunk_requests() > 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let interrupt = || interrupt(pid);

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

/// Send SIGINT, as a frontend would to stop a download.
fn interrupt(pid: u32) {
    let status = Command::new("sh")
        .args(["-c", &format!("kill -INT {pid}")])
        .status()
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn json_install_streams_progress_then_result() {
    let env = env().await;
    env.cdn.stall_after(4);
    let mut child = env.command(&["install", "500", "--json"]).spawn().unwrap();
    let stdout = child.stdout.take().unwrap();
    let (tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });

    // Progress arrives while the download is held up, then the result.
    let progress = tokio::task::spawn_blocking(move || {
        let first_progress = loop {
            let line = lines.recv_timeout(Duration::from_secs(20)).unwrap();
            if line.contains(r#""type":"progress""#) {
                break line;
            }
        };
        (first_progress, lines)
    })
    .await
    .unwrap();
    env.cdn.release();
    let (first, lines) = progress;
    let out = tokio::task::spawn_blocking(move || {
        let status = child.wait().unwrap();
        (status, lines.iter().collect::<Vec<String>>().join("\n"))
    })
    .await
    .unwrap();

    let first: serde_json::Value = serde_json::from_str(&first).unwrap();
    assert_eq!(
        (first["type"].as_str(), first["app_id"].as_u64()),
        (Some("progress"), Some(500))
    );
    assert!(out.0.success());
    let rest = out.1.into_bytes();
    assert!(
        of_type(&rest, "progress")
            .iter()
            .all(|p| p["app_id"] == 500)
    );
    assert_eq!(result(&rest)["build_id"], 1);
    let refused = env.run(&["uninstall", "500", "--json"]).await;
    assert_eq!(
        last(&refused.stdout, "error")["code"],
        "confirmation_required"
    );
}

#[tokio::test]
async fn json_says_how_much_space_is_missing() {
    let env = env().await;
    let keep = (u64::MAX / 2).to_string();

    let out = env
        .run(&["install", "500", "--json", "--keep-free", &keep])
        .await;

    assert_eq!(out.status.code(), Some(1));
    let error = last(&out.stdout, "error");
    assert_eq!(error["code"], "no_space");
    let message = error["message"].as_str().unwrap();
    assert!(
        message.starts_with("not enough disk space: 36.0 KiB needed"),
        "{message}"
    );
    let space = &error["space"];
    assert_eq!(space["needed"], 36 << 10);
    assert_eq!(space["keep_free"], u64::MAX / 2);
    assert_eq!(space["others"], 0);
    assert!(space["free"].as_u64().unwrap() > 0);
    assert_eq!(env.cdn.chunk_requests(), 0);

    // An update, which takes what to keep free from the environment here.
    env.ok(&["install", "500"]).await;
    let acf = env.library.path().join("steamapps/appmanifest_500.acf");
    let text = std::fs::read_to_string(&acf).unwrap();
    std::fs::write(&acf, text.replace("5011", "5010")).unwrap();
    std::fs::remove_file(env.game_dir().join("data/a.pak")).unwrap();
    let mut update = env.command(&["update", "--all", "--json"]);
    update.env("STEAMCLI_KEEP_FREE", &keep);
    let out = tokio::task::spawn_blocking(move || update.output().unwrap())
        .await
        .unwrap();
    assert_eq!(last(&out.stdout, "error")["code"], "update_failed");
    let updated = &of_type(&out.stdout, "result")[0]["data"];
    assert_eq!(updated[0]["app_id"], 500);
    assert_eq!(updated[0]["space"]["needed"], 12 << 10);
    assert!(
        updated[0]["error"]
            .as_str()
            .unwrap()
            .contains("not enough disk space")
    );
}

#[tokio::test]
async fn another_os_takes_replace() {
    let env = env().await;
    env.ok(&["install", "500", "--os", "windows"]).await;
    let keep = (u64::MAX / 2).to_string();

    let plain = env
        .run(&["install", "500", "--os", "linux", "--json"])
        .await;
    let linux = ["install", "500", "--os", "linux", "--replace", "--json"];
    let full = env
        .run(&[&linux[..], &["--keep-free", &keep]].concat())
        .await;
    assert!(env.game_dir().join("game.exe").exists());
    let done = env.run(&linux).await;
    let alone = env.run(&["install", "500", "--replace"]).await;

    assert_eq!(last(&plain.stdout, "error")["code"], "os_change");
    assert_eq!(last(&full.stdout, "error")["code"], "no_space");
    assert_eq!(result(&done.stdout)["os"], "linux");
    assert!(!env.game_dir().join("game.exe").exists());
    env.assert_files(&content::game_v1());
    assert_eq!(alone.status.code(), Some(2), "--replace needs --os");
}

#[tokio::test]
async fn json_ctrl_c_events() {
    let env = env().await;
    env.cdn.stall_after(4);
    let child = env.command(&["install", "500", "--json"]).spawn().unwrap();
    for _ in 0..100 {
        if env.cdn.chunk_requests() > 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    interrupt(child.id());
    tokio::time::sleep(Duration::from_millis(500)).await;
    interrupt(child.id());
    let out = tokio::task::spawn_blocking(move || child.wait_with_output().unwrap())
        .await
        .unwrap();
    env.cdn.release();

    assert_eq!(out.status.code(), Some(130));
    assert_eq!(of_type(&out.stdout, "stopping").len(), 1);
    let error = last(&out.stdout, "error");
    assert_eq!(
        (error["code"].as_str(), error["exit"].as_i64()),
        (Some("cancelled"), Some(130))
    );
}
