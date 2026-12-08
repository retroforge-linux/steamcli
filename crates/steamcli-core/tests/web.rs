//! The local login page (`login::web`) over real HTTP.

use reqwest::StatusCode;
use reqwest::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, HOST, REFERRER_POLICY,
};
use std::time::Duration;
use steamcli_core::login::web::WebLogin;
use steamcli_core::login::{Input, Status};
use tokio::sync::{mpsc, watch};

struct Page {
    web: WebLogin,
    status: watch::Sender<Status>,
    inputs: mpsc::Receiver<Input>,
    http: reqwest::Client,
}

async fn start() -> Page {
    #[expect(deprecated, reason = "the same ring provider the app installs")]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (status, status_rx) = watch::channel(Status::Waiting {
        qr_url: Some("https://s.team/q/1/abc".into()),
        error: None,
    });
    let (in_tx, inputs) = mpsc::channel(4);
    let web = WebLogin::start(status_rx, in_tx).await.unwrap();
    Page {
        web,
        status,
        inputs,
        http: reqwest::Client::new(),
    }
}

impl Page {
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.web.url())
    }

    async fn get(&self, path: &str) -> reqwest::Response {
        self.http.get(self.url(path)).send().await.unwrap()
    }

    async fn post(&self, path: &str, body: serde_json::Value) -> reqwest::Response {
        self.http
            .post(self.url(path))
            .json(&body)
            .send()
            .await
            .unwrap()
    }

    async fn next_input(&mut self) -> Input {
        tokio::time::timeout(Duration::from_secs(5), self.inputs.recv())
            .await
            .unwrap()
            .unwrap()
    }
}

#[tokio::test]
async fn serves_the_page_on_localhost_with_a_secret_path() {
    let page = start().await;

    let resp = page.get("").await;

    assert!(page.web.url().starts_with("http://127.0.0.1:"));
    let token = page
        .web
        .url()
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap();
    assert_eq!(token.len(), 32, "128-bit random path");
    assert_eq!(resp.status(), StatusCode::OK);
    let h = resp.headers();
    assert!(h[CONTENT_TYPE].to_str().unwrap().starts_with("text/html"));
    assert!(
        h[CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    assert_eq!(h[REFERRER_POLICY], "no-referrer");
    assert_eq!(h[CACHE_CONTROL], "no-store");
    assert!(resp.text().await.unwrap().contains("password-form"));
    for (asset, kind) in [("app.js", "text/javascript"), ("app.css", "text/css")] {
        let r = page.get(asset).await;
        assert_eq!(r.status(), StatusCode::OK, "{asset}");
        assert!(
            r.headers()[CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with(kind)
        );
    }
}

#[tokio::test]
async fn other_paths_and_hosts_are_refused() {
    let page = start().await;
    let root = page
        .web
        .url()
        .split('/')
        .take(3)
        .collect::<Vec<_>>()
        .join("/");

    let no_token = page.http.get(format!("{root}/")).send().await.unwrap();
    let guessed = page
        .http
        .get(format!("{root}/0000/status"))
        .send()
        .await
        .unwrap();
    let rebinding = page
        .http
        .get(page.url("status"))
        .header(HOST, "evil.example:80")
        .send()
        .await
        .unwrap();

    assert_eq!(no_token.status(), StatusCode::NOT_FOUND);
    assert_eq!(guessed.status(), StatusCode::NOT_FOUND);
    assert_eq!(rebinding.status(), StatusCode::MISDIRECTED_REQUEST);
}

#[tokio::test]
async fn status_and_qr_follow_the_login() {
    let page = start().await;

    let waiting: serde_json::Value = page.get("status").await.json().await.unwrap();
    let qr = page.get("qr.svg").await;
    assert_eq!(waiting["state"], "waiting");
    assert_eq!(waiting["qr_url"], "https://s.team/q/1/abc");
    assert_eq!(qr.status(), StatusCode::OK);
    assert_eq!(qr.headers()[CONTENT_TYPE], "image/svg+xml");

    page.status.send_replace(Status::NeedCode {
        email: true,
        hint: Some("example.com".into()),
        can_approve: false,
        error: None,
    });
    let need: serde_json::Value = page.get("status").await.json().await.unwrap();
    assert_eq!(need["state"], "need_code");
    assert_eq!(need["hint"], "example.com");
    assert_eq!(page.get("qr.svg").await.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn forwards_valid_password_and_code() {
    let mut page = start().await;

    let pw = page
        .post(
            "password",
            serde_json::json!({"account": " alice ", "password": "pw"}),
        )
        .await;
    let first = page.next_input().await;
    let code = page
        .post("code", serde_json::json!({"code": " ab12c "}))
        .await;
    let second = page.next_input().await;

    assert_eq!(pw.status(), StatusCode::ACCEPTED);
    assert_eq!(
        first,
        Input::Password {
            account: "alice".into(),
            password: "pw".into()
        }
    );
    assert_eq!(code.status(), StatusCode::ACCEPTED);
    assert_eq!(second, Input::Code("ab12c".into()));
}

#[tokio::test]
async fn rejects_bad_input() {
    let page = start().await;
    let long = "x".repeat(300);

    let cases = [
        (
            "password",
            serde_json::json!({"account": "", "password": "pw"}),
        ),
        (
            "password",
            serde_json::json!({"account": "a\u{7}b", "password": "pw"}),
        ),
        (
            "password",
            serde_json::json!({"account": "alice", "password": long}),
        ),
        ("code", serde_json::json!({"code": "12-34"})),
        ("code", serde_json::json!({"code": ""})),
    ];
    for (path, body) in cases {
        let resp = page.post(path, body.clone()).await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "{path} {body}");
    }
    let form = page
        .http
        .post(page.url("password"))
        .form(&[("account", "alice"), ("password", "pw")])
        .send()
        .await
        .unwrap();
    assert_eq!(
        form.status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "no cross-site form posts"
    );
    let huge = page
        .post("code", serde_json::json!({"code": "x".repeat(10_000)}))
        .await;
    assert_eq!(huge.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn ended_login_and_stopped_server() {
    let page = start().await;
    let Page {
        web,
        inputs,
        http,
        status: _status,
        ..
    } = page;
    drop(inputs);
    let url = web.url().to_string();

    let gone = http
        .post(format!("{url}code"))
        .json(&serde_json::json!({"code": "ABCDE"}))
        .send()
        .await
        .unwrap();
    web.stop().await;
    let after = http.get(format!("{url}status")).send().await;

    assert_eq!(gone.status(), StatusCode::GONE);
    assert!(after.is_err(), "server is down after stop");
}
