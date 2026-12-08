//! End to end: the real `steamcli` binary against the fake CM, with the
//! token kept in a file under a temporary config folder.

#[path = "../../../crates/steamcli-core/tests/common/mod.rs"]
mod common;

use common::{CODE, PASSWORD, Plan, STEAM_ID, script_auth, script_logon};
use fakecm::FakeCm;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;

const BIN: &str = env!("CARGO_BIN_EXE_steamcli");
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);

struct Env {
    cm: FakeCm,
    plan: Arc<Plan>,
    config: tempfile::TempDir,
}

async fn env() -> Env {
    let cm = FakeCm::start().await;
    let plan = Arc::new(Plan::default());
    script_auth(&cm, plan.clone());
    script_logon(&cm, 1);
    Env {
        cm,
        plan,
        config: tempfile::tempdir().unwrap(),
    }
}

impl Env {
    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BIN);
        cmd.args(args)
            .env("STEAMCLI_CM_URL", self.cm.url())
            .env("STEAMCLI_TOKEN_STORE", "file")
            .env("STEAMCLI_CONFIG_DIR", self.config.path())
            .env_remove("RUST_LOG")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    /// Run to completion off the async runtime (the fake CM lives on it).
    async fn run(&self, args: &[&str]) -> Output {
        let mut cmd = self.command(args);
        tokio::task::spawn_blocking(move || cmd.output().unwrap())
            .await
            .unwrap()
    }

    fn credentials_file(&self) -> std::path::PathBuf {
        self.config.path().join("credentials.json")
    }

    fn save_credentials(&self) {
        let json = format!(
            r#"{{"account_name":"alice","steam_id":{STEAM_ID},"refresh_token":"saved-token"}}"#
        );
        std::fs::write(self.credentials_file(), json).unwrap();
    }
}

/// Kills the child if a test fails half-way.
struct Running(Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[tokio::test]
async fn whoami_without_login_fails() {
    let env = env().await;

    let out = env.run(&["whoami"]).await;

    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("not logged in"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test]
async fn whoami_logs_on_with_the_saved_token() {
    let env = env().await;
    env.save_credentials();

    let out = env.run(&["whoami", "--json"]).await;

    assert!(out.status.success(), "{}", text(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["account_name"], "alice");
    assert_eq!(json["steam_id"], STEAM_ID);
    let logon: proto::CMsgClientLogon = env
        .cm
        .wait_for(net::emsg::CLIENT_LOGON)
        .await
        .body()
        .unwrap();
    assert_eq!(logon.access_token(), "saved-token");
}

#[tokio::test]
async fn whoami_reports_a_revoked_token() {
    let env = env().await;
    script_logon(&env.cm, net::eresult::ACCESS_DENIED);
    env.save_credentials();

    let out = env.run(&["whoami"]).await;

    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("steamcli login"),
        "{}",
        text(&out.stderr)
    );
}

#[tokio::test]
async fn logout_removes_the_saved_login() {
    let env = env().await;
    env.save_credentials();

    let first = env.run(&["logout"]).await;
    let second = env.run(&["logout", "--json"]).await;

    assert!(first.status.success());
    assert!(text(&first.stdout).contains("Logged out"));
    assert!(!env.credentials_file().exists());
    let json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(json["removed"], false);
}

#[tokio::test]
async fn terminal_login_without_input_is_cancelled() {
    let env = env().await;

    let out = env.run(&["login", "--terminal"]).await;

    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("cancelled"));
    assert!(!env.credentials_file().exists());
}

#[tokio::test]
async fn terminal_login_with_password_and_code() {
    let env = env().await;
    let mut cmd = env.command(&["login", "--terminal", "--json"]);
    cmd.stdin(Stdio::piped());
    // A wrong password first: the prompt asks again.
    let input = format!("alice\nwrong\nalice\n{PASSWORD}\n{CODE}\n");

    let out = tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut child = cmd.spawn().unwrap();
        // Keep stdin open (not EOF) until the login is done: closing it
        // would cancel the prompts.
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(input.as_bytes()).unwrap();
        let out = wait_with_timeout(child, LOGIN_TIMEOUT);
        drop(stdin);
        out
    })
    .await
    .unwrap();

    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(json["account_name"], "alice");
    assert_eq!(json["steam_id"], STEAM_ID);
    assert!(
        text(&out.stderr).contains("Steam Guard"),
        "{}",
        text(&out.stderr)
    );
    assert!(text(&out.stderr).contains("Incorrect account name or password"));
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(env.credentials_file()).unwrap()).unwrap();
    assert_eq!(
        saved["guard_data"], "guard-data",
        "kept to skip email codes next time"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(env.credentials_file())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

#[tokio::test]
async fn web_login_by_qr_scan() {
    let env = env().await;
    let mut child = Running(env.command(&["login"]).spawn().unwrap());
    let stderr = child.0.stderr.take().unwrap();
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });

    let lines_seen = tokio::task::spawn_blocking(move || {
        let mut seen = Vec::new();
        while let Ok(line) = lines.recv_timeout(LOGIN_TIMEOUT) {
            let qr_drawn = line.contains('▀') || line.contains('▄') || line.contains('█');
            seen.push(line);
            if qr_drawn {
                break;
            }
        }
        seen
    })
    .await
    .unwrap();
    let url = lines_seen
        .iter()
        .find_map(|l| l.strip_prefix("To sign in, open "))
        .expect("URL printed")
        .to_string();
    #[expect(deprecated, reason = "the same ring provider the app installs")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let page = reqwest::get(&url).await.unwrap();
    env.plan
        .qr_approved
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let out = tokio::task::spawn_blocking(move || {
        let Running(child) = &mut child;
        let status = child.wait().unwrap();
        let mut stdout = String::new();
        std::io::Read::read_to_string(child.stdout.as_mut().unwrap(), &mut stdout).unwrap();
        (status, stdout)
    })
    .await
    .unwrap();

    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert!(page.status().is_success());
    assert!(out.0.success());
    assert!(out.1.contains("Logged in as qruser"), "{}", out.1);
    assert!(env.credentials_file().exists());
}

fn wait_with_timeout(mut child: Child, timeout: Duration) -> Output {
    let deadline = std::time::Instant::now() + timeout;
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    child.wait_with_output().unwrap()
}
