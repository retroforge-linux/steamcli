//! The `Authentication` service flow against the in-process fake CM.

use auth::{Device, Guard};
use base64::Engine;
use fakecm::FakeCm;
use net::Connection;
use proto::*;
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use std::sync::{Arc, Mutex};

const STEAM_ID: u64 = 76561197960287930;

fn device() -> Device {
    Device {
        name: "test-box".into(),
    }
}

async fn connect(cm: &FakeCm) -> Connection {
    Connection::connect_url(&cm.url()).await.unwrap().0
}

fn confirmation(kind: EAuthSessionGuardType, msg: &str) -> CAuthenticationAllowedConfirmation {
    CAuthenticationAllowedConfirmation {
        confirmation_type: Some(kind as i32),
        associated_message: Some(msg.into()),
    }
}

/// A key pair: Steam's side keeps the private half to check the password.
fn serve_rsa_key(cm: &FakeCm) -> RsaPrivateKey {
    let key = RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).unwrap();
    let (n, e) = (key.n().to_bytes_be(), key.e().to_bytes_be());
    let to_hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
    let (n, e) = (to_hex(&n), to_hex(&e));
    cm.on_method(
        "Authentication.GetPasswordRSAPublicKey#1",
        move |_: CAuthenticationGetPasswordRsaPublicKeyRequest| {
            Ok(CAuthenticationGetPasswordRsaPublicKeyResponse {
                publickey_mod: Some(n.clone()),
                publickey_exp: Some(e.clone()),
                timestamp: Some(777),
            })
        },
    );
    key
}

#[tokio::test]
async fn password_login_encrypts_and_reports_guard_options() {
    let cm = FakeCm::start().await;
    let key = serve_rsa_key(&cm);
    let seen = Arc::new(Mutex::new(None));
    let seen2 = seen.clone();
    cm.on_method(
        "Authentication.BeginAuthSessionViaCredentials#1",
        move |req: CAuthenticationBeginAuthSessionViaCredentialsRequest| {
            *seen2.lock().unwrap() = Some(req);
            Ok(CAuthenticationBeginAuthSessionViaCredentialsResponse {
                client_id: Some(11),
                request_id: Some(vec![1, 2, 3]),
                steamid: Some(STEAM_ID),
                interval: Some(0.2),
                allowed_confirmations: vec![
                    confirmation(
                        EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode,
                        "example.com",
                    ),
                    confirmation(
                        EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceConfirmation,
                        "",
                    ),
                    confirmation(EAuthSessionGuardType::KEAuthSessionGuardTypeUnknown, ""),
                ],
                ..Default::default()
            })
        },
    );
    let conn = connect(&cm).await;

    let pending = auth::begin(&conn, "alice", "hunter2", Some("guard".into()), &device())
        .await
        .unwrap();

    assert_eq!(pending.steam_id, STEAM_ID);
    assert_eq!(
        pending.interval.as_secs_f32(),
        1.0,
        "interval is clamped to >= 1 s"
    );
    assert_eq!(
        pending.guards,
        vec![
            Guard::EmailCode {
                hint: "example.com".into()
            },
            Guard::DeviceConfirmation
        ]
    );
    assert!(pending.preferred().needs_code());
    assert!(pending.code_guard().is_some());

    let req = seen.lock().unwrap().take().unwrap();
    assert_eq!(req.account_name(), "alice");
    assert_eq!(req.encryption_timestamp, Some(777));
    assert_eq!(req.guard_data(), "guard");
    assert_eq!(req.device_friendly_name(), "test-box");
    let cipher = base64::engine::general_purpose::STANDARD
        .decode(req.encrypted_password())
        .unwrap();
    assert_eq!(key.decrypt(Pkcs1v15Encrypt, &cipher).unwrap(), b"hunter2");
}

#[tokio::test]
async fn rejects_malformed_public_key() {
    let cm = FakeCm::start().await;
    cm.on_method(
        "Authentication.GetPasswordRSAPublicKey#1",
        |_: CAuthenticationGetPasswordRsaPublicKeyRequest| {
            Ok(CAuthenticationGetPasswordRsaPublicKeyResponse {
                publickey_mod: Some("not hex".into()),
                publickey_exp: Some("010001".into()),
                timestamp: Some(1),
            })
        },
    );
    let conn = connect(&cm).await;

    let err = auth::begin(&conn, "alice", "pw", None, &device())
        .await
        .unwrap_err();

    assert!(matches!(err, auth::Error::BadKey), "{err:?}");
}

#[tokio::test]
async fn wrong_password_is_a_steam_error() {
    let cm = FakeCm::start().await;
    serve_rsa_key(&cm);
    cm.on_method(
        "Authentication.BeginAuthSessionViaCredentials#1",
        |_: CAuthenticationBeginAuthSessionViaCredentialsRequest| {
            Err::<CAuthenticationBeginAuthSessionViaCredentialsResponse, _>(5)
        },
    );
    let conn = connect(&cm).await;

    let err = auth::begin(&conn, "alice", "bad", None, &device())
        .await
        .unwrap_err();

    assert!(
        err.to_string()
            .contains("Incorrect account name or password"),
        "{err}"
    );
}

#[tokio::test]
async fn code_is_submitted_then_poll_yields_tokens() {
    let cm = FakeCm::start().await;
    serve_rsa_key(&cm);
    cm.on_method(
        "Authentication.BeginAuthSessionViaCredentials#1",
        |_: CAuthenticationBeginAuthSessionViaCredentialsRequest| {
            Ok(CAuthenticationBeginAuthSessionViaCredentialsResponse {
                client_id: Some(11),
                request_id: Some(vec![7]),
                steamid: Some(STEAM_ID),
                interval: Some(5.0),
                allowed_confirmations: vec![confirmation(
                    EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceCode,
                    "",
                )],
                ..Default::default()
            })
        },
    );
    let codes = Arc::new(Mutex::new(Vec::new()));
    let codes2 = codes.clone();
    cm.on_method(
        "Authentication.UpdateAuthSessionWithSteamGuardCode#1",
        move |req: CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest| {
            codes2.lock().unwrap().push(req);
            Ok(CAuthenticationUpdateAuthSessionWithSteamGuardCodeResponse::default())
        },
    );
    let mut polls = 0;
    cm.on_method(
        "Authentication.PollAuthSessionStatus#1",
        move |req: CAuthenticationPollAuthSessionStatusRequest| {
            polls += 1;
            assert_eq!(req.request_id(), [7]);
            Ok(if polls == 1 {
                CAuthenticationPollAuthSessionStatusResponse {
                    new_client_id: Some(12),
                    ..Default::default()
                }
            } else {
                assert_eq!(req.client_id(), 12, "uses the client id Steam handed over");
                CAuthenticationPollAuthSessionStatusResponse {
                    refresh_token: Some("refresh".into()),
                    access_token: Some("access".into()),
                    account_name: Some("alice".into()),
                    new_guard_data: Some(String::new()),
                    ..Default::default()
                }
            })
        },
    );
    let conn = connect(&cm).await;
    let mut pending = auth::begin(&conn, "alice", "pw", None, &device())
        .await
        .unwrap();

    pending.submit_code(&conn, " ab12c \n").await.unwrap();
    let first = pending.poll(&conn).await.unwrap();
    let tokens = pending.poll(&conn).await.unwrap().unwrap();

    let sent = codes.lock().unwrap().pop().unwrap();
    assert_eq!(sent.code(), "AB12C");
    assert_eq!(
        sent.code_type(),
        EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceCode
    );
    assert_eq!(sent.steamid(), STEAM_ID);
    assert!(first.is_none());
    assert_eq!(tokens.account_name, "alice");
    assert_eq!(tokens.steam_id, STEAM_ID);
    assert_eq!(tokens.refresh_token, "refresh");
    assert_eq!(tokens.guard_data, None, "empty guard data is dropped");
}

#[tokio::test]
async fn email_code_is_sent_as_email_type() {
    let cm = FakeCm::start().await;
    serve_rsa_key(&cm);
    cm.on_method(
        "Authentication.BeginAuthSessionViaCredentials#1",
        |_: CAuthenticationBeginAuthSessionViaCredentialsRequest| {
            Ok(CAuthenticationBeginAuthSessionViaCredentialsResponse {
                allowed_confirmations: vec![confirmation(
                    EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode,
                    "example.com",
                )],
                ..Default::default()
            })
        },
    );
    let kind = Arc::new(Mutex::new(None));
    let kind2 = kind.clone();
    cm.on_method(
        "Authentication.UpdateAuthSessionWithSteamGuardCode#1",
        move |req: CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest| {
            *kind2.lock().unwrap() = Some(req.code_type());
            Err::<CAuthenticationUpdateAuthSessionWithSteamGuardCodeResponse, _>(65)
        },
    );
    let conn = connect(&cm).await;
    let pending = auth::begin(&conn, "alice", "pw", None, &device())
        .await
        .unwrap();

    let err = pending.submit_code(&conn, "xxxxx").await.unwrap_err();

    assert!(
        err.to_string().contains("Incorrect Steam Guard email code"),
        "{err}"
    );
    assert_eq!(
        *kind.lock().unwrap(),
        Some(EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode)
    );
}

#[tokio::test]
async fn qr_login_follows_new_challenge_and_reads_steam_id_from_token() {
    let cm = FakeCm::start().await;
    cm.on_method(
        "Authentication.BeginAuthSessionViaQR#1",
        |req: CAuthenticationBeginAuthSessionViaQrRequest| {
            assert_eq!(req.device_friendly_name(), "test-box");
            Ok(CAuthenticationBeginAuthSessionViaQrResponse {
                client_id: Some(5),
                challenge_url: Some("https://s.team/q/1/first".into()),
                request_id: Some(vec![9]),
                interval: Some(60.0),
                ..Default::default()
            })
        },
    );
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!(r#"{{"sub":"{STEAM_ID}"}}"#));
    let jwt = format!("h.{payload}.s");
    let mut polls = 0;
    cm.on_method(
        "Authentication.PollAuthSessionStatus#1",
        move |_: CAuthenticationPollAuthSessionStatusRequest| {
            polls += 1;
            Ok(if polls == 1 {
                CAuthenticationPollAuthSessionStatusResponse {
                    new_challenge_url: Some("https://s.team/q/1/second".into()),
                    ..Default::default()
                }
            } else {
                CAuthenticationPollAuthSessionStatusResponse {
                    refresh_token: Some(jwt.clone()),
                    account_name: Some("bob".into()),
                    new_guard_data: Some("gd".into()),
                    ..Default::default()
                }
            })
        },
    );
    let conn = connect(&cm).await;

    let mut pending = auth::begin_qr(&conn, &device()).await.unwrap();
    assert_eq!(
        pending.challenge_url.as_deref(),
        Some("https://s.team/q/1/first")
    );
    assert_eq!(
        pending.interval.as_secs(),
        10,
        "interval is clamped to <= 10 s"
    );
    assert_eq!(pending.preferred(), Guard::None);

    assert!(pending.poll(&conn).await.unwrap().is_none());
    assert_eq!(
        pending.challenge_url.as_deref(),
        Some("https://s.team/q/1/second")
    );
    let tokens = pending.poll(&conn).await.unwrap().unwrap();

    assert_eq!(tokens.steam_id, STEAM_ID);
    assert_eq!(tokens.account_name, "bob");
    assert_eq!(tokens.guard_data.as_deref(), Some("gd"));
}

#[tokio::test]
async fn qr_token_without_steam_id_is_rejected() {
    let cm = FakeCm::start().await;
    cm.on_method(
        "Authentication.BeginAuthSessionViaQR#1",
        |_: CAuthenticationBeginAuthSessionViaQrRequest| {
            Ok(CAuthenticationBeginAuthSessionViaQrResponse::default())
        },
    );
    cm.on_method(
        "Authentication.PollAuthSessionStatus#1",
        |_: CAuthenticationPollAuthSessionStatusRequest| {
            Ok(CAuthenticationPollAuthSessionStatusResponse {
                refresh_token: Some("not-a-jwt".into()),
                ..Default::default()
            })
        },
    );
    let conn = connect(&cm).await;
    let mut pending = auth::begin_qr(&conn, &device()).await.unwrap();

    let err = pending.poll(&conn).await.unwrap_err();

    assert!(matches!(err, auth::Error::BadToken), "{err:?}");
}
