//! End to end: the real `steamcli` binary against the fake CM, with the
//! token kept in a file under a temporary config folder.

#[path = "../../../crates/steamcli-core/tests/common/mod.rs"]
mod common;
mod support;

use common::{CODE, PASSWORD, Plan, STEAM_ID, script_auth, script_logon};
use fakecm::FakeCm;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, mpsc};
use std::time::Duration;
use support::{last, of_type, result, text};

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
    common::library::script_library(&cm).await;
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
    let json = result(&out.stdout);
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
    assert_eq!(result(&second.stdout)["removed"], false);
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

    // Like a frontend: each answer once Steam's state asks for it. A wrong
    // password first: the prompt asks again.
    let out = tokio::task::spawn_blocking(move || {
        let mut child = cmd.spawn().unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let answering = std::thread::spawn(move || answer_login(stdout, stdin));
        let mut out = wait_with_timeout(child, LOGIN_TIMEOUT);
        out.stdout = answering.join().unwrap();
        out
    })
    .await
    .unwrap();

    assert!(out.status.success(), "stderr: {}", text(&out.stderr));
    let json = result(&out.stdout);
    assert_eq!(json["account_name"], "alice");
    assert_eq!(json["steam_id"], STEAM_ID);
    // What Steam waits for comes as `login` events, not messages.
    let states: Vec<serde_json::Value> = of_type(&out.stdout, "login")
        .into_iter()
        .map(|e| e["status"].clone())
        .collect();
    assert!(
        states.iter().any(|s| s["state"] == "need_code"),
        "{states:?}"
    );
    assert!(states.iter().any(|s| {
        s["state"] == "waiting"
            && s["error"]
                .as_str()
                .is_some_and(|e| e.contains("Incorrect account name or password"))
    }));
    assert!(
        !text(&out.stderr).contains("Steam Guard"),
        "no messages with --json"
    );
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

/// Reads the login events, writes the answers they ask for; returns what
/// was read. Stdin stays open (closing it would cancel the prompts) until
/// stdout ends.
fn answer_login(stdout: std::process::ChildStdout, mut stdin: std::process::ChildStdin) -> Vec<u8> {
    use std::io::{BufRead, Write};
    let mut seen = Vec::new();
    for line in std::io::BufReader::new(stdout).lines() {
        let line = line.unwrap();
        seen.extend_from_slice(line.as_bytes());
        seen.push(b'\n');
        let event: serde_json::Value = serde_json::from_str(&line).unwrap_or_default();
        let status = &event["status"];
        let answer = match (status["state"].as_str(), status["error"].is_string()) {
            (Some("waiting"), false) => "alice\nwrong\n".to_string(),
            (Some("waiting"), true) => format!("alice\n{PASSWORD}\n"),
            (Some("need_code"), false) => format!("{CODE}\n"),
            _ => continue,
        };
        stdin.write_all(answer.as_bytes()).unwrap();
    }
    seen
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

#[tokio::test]
async fn apps_list_shows_owned_games() {
    let env = env().await;
    env.save_credentials();

    let out = env.run(&["apps", "list"]).await;

    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 5, "{stdout}");
    assert!(lines[0].contains("APPID") && lines[0].contains("PLATFORMS"));
    assert!(lines[1].contains("70") && lines[1].contains("Half-Life"));
    assert!(lines[2].contains("440") && lines[2].contains("windows, linux"));
    assert!(lines[3].contains("500") && lines[3].contains("Tiny Game"));
    assert_eq!(lines[4], "3 apps");
}

#[tokio::test]
async fn apps_list_all_as_json() {
    let env = env().await;
    env.save_credentials();

    let out = env.run(&["apps", "list", "--all", "--json"]).await;

    assert!(out.status.success(), "{}", text(&out.stderr));
    let apps = result(&out.stdout);
    let ids: Vec<u64> = apps
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["app_id"].as_u64().unwrap())
        .collect();
    assert_eq!(ids, vec![70, 440, 441, 600, 500]);
    assert_eq!(apps[2]["kind"], "dlc");
    assert_eq!(apps[2]["parent"], 440);
    assert!(apps[0].get("parent").is_none());
    // Every entry has its art, empty where nothing names one (the fake store is not scripted here).
    let tf2 = &apps[1]["art"];
    assert!(
        tf2["portrait"]
            .as_str()
            .unwrap()
            .ends_with("/440/abc123/library_600x900.jpg")
    );
    assert_eq!(apps[0]["art"]["portrait"], "");
}

#[tokio::test]
async fn apps_info_shows_details() {
    let env = env().await;
    env.save_credentials();

    let out = env.run(&["apps", "info", "440"]).await;

    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.starts_with("Team Fortress 2 (440)"), "{stdout}");
    assert!(stdout.contains("Install dir:  Team Fortress 2"));
    assert!(stdout.contains("Steam Cloud:  1000 B quota, 10 files max"));
    assert!(stdout.contains("build 100") && stdout.contains("2023-11-14"));
    assert!(stdout.contains("441") && stdout.contains("2.0 KiB"));
}

#[tokio::test]
async fn apps_info_json_and_unknown_app() {
    let env = env().await;
    env.save_credentials();

    let json = env.run(&["apps", "info", "70", "--json"]).await;
    let unknown = env.run(&["apps", "info", "999"]).await;

    let app = result(&json.stdout);
    assert_eq!(app["name"], "Half-Life");
    assert_eq!(app["os_list"][0], "windows");
    assert_eq!(unknown.status.code(), Some(1));
    assert!(text(&unknown.stderr).contains("Steam has no app 999"));
    let broken = env.run(&["apps", "info", "50"]).await;
    assert_eq!(broken.status.code(), Some(1));
    assert!(text(&broken.stderr).contains("could not read Steam's info for app 50"));
}

#[tokio::test]
async fn apps_need_a_login() {
    let env = env().await;

    let out = env.run(&["apps", "list"]).await;

    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("not logged in"));
}

#[tokio::test]
async fn json_errors_are_the_last_event() {
    let env = env().await;

    let logged_out = env.run(&["whoami", "--json"]).await;
    let usage = env.run(&["apps", "info", "tf2", "--json"]).await;
    env.save_credentials();
    let unknown = env.run(&["apps", "info", "999", "--json"]).await;

    let error = last(&logged_out.stdout, "error");
    assert_eq!(
        (error["code"].as_str(), error["exit"].as_i64()),
        (Some("not_logged_in"), Some(1))
    );
    assert_eq!(logged_out.status.code(), Some(1));
    assert!(logged_out.stderr.is_empty(), "{}", text(&logged_out.stderr));
    assert_eq!(last(&usage.stdout, "error")["code"], "usage");
    assert_eq!(usage.status.code(), Some(2));
    assert_eq!(last(&unknown.stdout, "error")["code"], "unknown_app");
}

#[tokio::test]
async fn json_warnings_are_events() {
    let env = env().await;
    env.save_credentials();

    let out = env.run(&["apps", "list", "--json"]).await;

    assert!(out.status.success(), "{}", text(&out.stderr));
    let warnings = of_type(&out.stdout, "warning");
    let codes: Vec<&str> = warnings.iter().filter_map(|w| w["code"].as_str()).collect();
    assert!(codes.contains(&"app_info_unavailable"), "{warnings:?}");
    assert!(codes.contains(&"apps_unreadable"), "{warnings:?}");
    assert_eq!(result(&out.stdout).as_array().unwrap().len(), 3);
    assert!(out.stderr.is_empty(), "{}", text(&out.stderr));
}

#[tokio::test]
async fn web_login_as_json_events() {
    let env = env().await;
    let mut child = Running(env.command(&["login", "--json"]).spawn().unwrap());
    let stdout = child.0.stdout.take().unwrap();
    let (tx, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let first_qr = tokio::task::spawn_blocking(move || {
        let mut seen = Vec::new();
        while let Ok(line) = lines.recv_timeout(LOGIN_TIMEOUT) {
            let event: serde_json::Value = serde_json::from_str(&line).unwrap();
            let qr = event["status"]["qr_url"].is_string();
            seen.push(event);
            if qr {
                break;
            }
        }
        (seen, lines)
    })
    .await
    .unwrap();
    let (seen, lines) = first_qr;
    let waiting = seen.last().unwrap();
    let url = waiting["url"].as_str().unwrap().to_string();
    env.plan
        .qr_approved
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let rest = tokio::task::spawn_blocking(move || {
        let Running(child) = &mut child;
        let status = child.wait().unwrap();
        let rest: Vec<serde_json::Value> = lines
            .iter()
            .map(|l| serde_json::from_str(&l).unwrap())
            .collect();
        (status, rest)
    })
    .await
    .unwrap();

    // The fake CM's address override is announced first.
    assert_eq!(seen[0]["code"], "cm_url_override", "{seen:?}");
    assert!(seen[1..].iter().all(|e| e["type"] == "login"), "{seen:?}");
    assert!(url.starts_with("http://127.0.0.1:"), "{url}");
    assert_eq!(waiting["status"]["state"], "waiting");
    assert_eq!(waiting["qr_url"], waiting["status"]["qr_url"]);
    let png = {
        use base64::Engine;
        let b64 = waiting["qr_png"].as_str().expect("QR code PNG");
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap()
    };
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
    assert!(rest.0.success());
    let done = rest.1.last().unwrap();
    assert_eq!(done["type"], "result", "{:?}", rest.1);
    // The final status comes before the result.
    let before = &rest.1[..rest.1.len() - 1];
    assert!(
        before.iter().any(|e| e["status"]["state"] == "done"),
        "{:?}",
        rest.1
    );
    assert_eq!(done["command"], "login");
    assert_eq!(done["data"]["account_name"], "qruser");
}

#[tokio::test]
async fn terminal_json_login_cancelled_by_sigint() {
    let env = env().await;
    let mut cmd = env.command(&["login", "--terminal", "--json"]);
    cmd.stdin(Stdio::piped());
    let mut child = cmd.spawn().unwrap();
    // Waiting for the account name (stdin open, nothing written).
    let stdin = child.stdin.take().unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;

    let status = Command::new("sh")
        .args(["-c", &format!("kill -INT {}", child.id())])
        .status()
        .unwrap();
    let out = tokio::task::spawn_blocking(move || wait_with_timeout(child, LOGIN_TIMEOUT))
        .await
        .unwrap();
    drop(stdin);

    assert!(status.success());
    assert_eq!(out.status.code(), Some(130), "{}", text(&out.stderr));
    let error = last(&out.stdout, "error");
    assert_eq!(error["code"], "cancelled");
    assert!(
        !text(&out.stderr).contains("account name"),
        "no prompts with --json"
    );
}

/// `game run` with only `--install-dir` (as RetroForge starts games): the game's install
/// record is read from the library that folder sits in, not steamcli's own.
#[tokio::test]
async fn game_run_reads_the_install_record_beside_its_install_dir() {
    let env = env().await;
    env.save_credentials();
    let lib = tempfile::tempdir().unwrap();
    let data = tempfile::tempdir().unwrap();
    let dir = lib.path().join("steamapps/common/Tiny Game");
    std::fs::create_dir_all(&dir).unwrap();
    let record = lib.path().join("steamapps/appmanifest_500.acf");
    let run = |log: &std::path::Path| {
        let mut cmd = env.command(&[
            "game",
            "run",
            "500",
            "--offline",
            "--install-dir",
            dir.to_str().unwrap(),
            "--",
            "true",
        ]);
        cmd.env_remove("STEAMCLI_LIBRARY")
            .env("STEAMCLI_DATA_DIR", data.path())
            .env("STEAMINRUST_STEAMCLIENT_LOG", log);
        cmd
    };

    // No record yet: the run's log names the path it tried.
    let log = data.path().join("first.log");
    let mut cmd = run(&log);
    let out = tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(
        said.contains(&format!("no install record at {}", record.display())),
        "{said}"
    );

    std::fs::write(
        &record,
        "\"AppState\"\n{\n\t\"appid\"\t\t\"500\"\n\t\"name\"\t\t\"Tiny Game\"\n\
         \t\"StateFlags\"\t\t\"4\"\n\t\"installdir\"\t\t\"Tiny Game\"\n\
         \t\"InstalledDepots\"\n\t{\n\
         \t\t\"501\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"11\"\n\t\t\t\"size\"\t\t\"1\"\n\t\t}\n\
         \t\t\"502\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"12\"\n\t\t\t\"size\"\t\t\"1\"\n\t\t}\n\
         \t}\n}\n",
    )
    .unwrap();
    let log = data.path().join("second.log");
    let mut cmd = run(&log);
    let out = tokio::task::spawn_blocking(move || cmd.output().unwrap())
        .await
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = std::fs::read_to_string(&log).unwrap();
    assert!(
        said.contains(&format!(
            "install record {}: 2 depot(s) installed",
            record.display()
        )),
        "{said}"
    );
}
