//! A scripted Steam for the login and session tests, on top of `fakecm`.
#![allow(dead_code)] // each test binary uses a different part

use base64::Engine;
use fakecm::{FakeCm, Reply};
use net::emsg;
use proto::*;
use rsa::traits::PublicKeyParts;
use rsa::{Pkcs1v15Encrypt, RsaPrivateKey};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

pub mod content;
pub mod library;

pub const STEAM_ID: u64 = 76561197960287930;
pub const PASSWORD: &str = "hunter2";
pub const CODE: &str = "ABCDE";
const QR_CLIENT: u64 = 100;
const PW_CLIENT: u64 = 900;

/// What the fake Steam does; tests flip these while a login runs.
pub struct Plan {
    pub qr_approved: AtomicBool,
    pub password_approved: AtomicBool,
    /// The next QR poll fails (as when the challenge expires).
    pub qr_poll_fails: AtomicBool,
    pub qr_begins: AtomicUsize,
    pub guards: Mutex<Vec<EAuthSessionGuardType>>,
}

impl Default for Plan {
    fn default() -> Self {
        Self {
            qr_approved: AtomicBool::new(false),
            password_approved: AtomicBool::new(false),
            qr_poll_fails: AtomicBool::new(false),
            qr_begins: AtomicUsize::new(0),
            guards: Mutex::new(vec![
                EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceCode,
            ]),
        }
    }
}

/// One RSA key for the whole test binary (key generation is slow).
fn key() -> &'static RsaPrivateKey {
    static KEY: OnceLock<RsaPrivateKey> = OnceLock::new();
    KEY.get_or_init(|| RsaPrivateKey::new(&mut rand::rngs::OsRng, 1024).unwrap())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02X}")).collect()
}

/// A refresh token whose `sub` claim is `steam_id`, like Steam's JWTs.
pub fn jwt(steam_id: u64) -> String {
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(format!(r#"{{"sub":"{steam_id}"}}"#));
    format!("header.{payload}.sig")
}

fn tokens(account: &str) -> CAuthenticationPollAuthSessionStatusResponse {
    CAuthenticationPollAuthSessionStatusResponse {
        refresh_token: Some(jwt(STEAM_ID)),
        access_token: Some("access".into()),
        account_name: Some(account.into()),
        new_guard_data: Some("guard-data".into()),
        ..Default::default()
    }
}

/// Answer the `Authentication` service according to `plan`.
pub fn script_auth(cm: &FakeCm, plan: Arc<Plan>) {
    let p = plan.clone();
    cm.on_method(
        "Authentication.BeginAuthSessionViaQR#1",
        move |_: CAuthenticationBeginAuthSessionViaQrRequest| {
            let n = p.qr_begins.fetch_add(1, Ordering::SeqCst) as u64 + 1;
            Ok(CAuthenticationBeginAuthSessionViaQrResponse {
                client_id: Some(QR_CLIENT + n),
                challenge_url: Some(format!("https://s.team/q/1/{n}")),
                request_id: Some(vec![1]),
                interval: Some(5.0),
                ..Default::default()
            })
        },
    );
    cm.on_method(
        "Authentication.GetPasswordRSAPublicKey#1",
        |_: CAuthenticationGetPasswordRsaPublicKeyRequest| {
            Ok(CAuthenticationGetPasswordRsaPublicKeyResponse {
                publickey_mod: Some(hex(&key().n().to_bytes_be())),
                publickey_exp: Some(hex(&key().e().to_bytes_be())),
                timestamp: Some(1),
            })
        },
    );
    let p = plan.clone();
    cm.on_method(
        "Authentication.BeginAuthSessionViaCredentials#1",
        move |req: CAuthenticationBeginAuthSessionViaCredentialsRequest| {
            let cipher = base64::engine::general_purpose::STANDARD
                .decode(req.encrypted_password())
                .map_err(|_| 2)?;
            let password = key().decrypt(Pkcs1v15Encrypt, &cipher).map_err(|_| 2)?;
            if password != PASSWORD.as_bytes() {
                return Err(net::eresult::INVALID_PASSWORD);
            }
            let guards = p.guards.lock().unwrap().clone();
            Ok(CAuthenticationBeginAuthSessionViaCredentialsResponse {
                client_id: Some(PW_CLIENT),
                request_id: Some(vec![2]),
                steamid: Some(STEAM_ID),
                interval: Some(5.0),
                allowed_confirmations: guards
                    .into_iter()
                    .map(|g| CAuthenticationAllowedConfirmation {
                        confirmation_type: Some(g as i32),
                        associated_message: Some("example.com".into()),
                    })
                    .collect(),
                ..Default::default()
            })
        },
    );
    let p = plan.clone();
    cm.on_method(
        "Authentication.UpdateAuthSessionWithSteamGuardCode#1",
        move |req: CAuthenticationUpdateAuthSessionWithSteamGuardCodeRequest| {
            if req.code() != CODE {
                return Err(net::eresult::TWO_FACTOR_MISMATCH);
            }
            p.password_approved.store(true, Ordering::SeqCst);
            Ok(CAuthenticationUpdateAuthSessionWithSteamGuardCodeResponse::default())
        },
    );
    cm.on_method(
        "Authentication.PollAuthSessionStatus#1",
        move |req: CAuthenticationPollAuthSessionStatusRequest| {
            let empty = CAuthenticationPollAuthSessionStatusResponse::default();
            if req.client_id() == PW_CLIENT {
                return Ok(if plan.password_approved.load(Ordering::SeqCst) {
                    tokens("alice")
                } else {
                    empty
                });
            }
            if plan.qr_poll_fails.swap(false, Ordering::SeqCst) {
                return Err(net::eresult::EXPIRED);
            }
            Ok(if plan.qr_approved.load(Ordering::SeqCst) {
                tokens("qruser")
            } else {
                empty
            })
        },
    );
}

/// Answer `ClientLogon` with `eresult` (and a session on success).
pub fn script_logon(cm: &FakeCm, eresult: i32) {
    cm.on_emsg(emsg::CLIENT_LOGON, move |_| {
        let header = CMsgProtoBufHeader {
            steamid: (eresult == 1).then_some(STEAM_ID),
            client_sessionid: (eresult == 1).then_some(4242),
            ..Default::default()
        };
        let mut replies = vec![
            // Unrelated traffic first: the session must skip it.
            Reply::new(
                emsg::CLIENT_ACCOUNT_INFO,
                CMsgProtoBufHeader::default(),
                &CMsgClientAccountInfo::default(),
            ),
            Reply::new(
                emsg::CLIENT_LOGON_RESPONSE,
                header,
                &CMsgClientLogonResponse {
                    eresult: Some(eresult),
                    heartbeat_seconds: Some(9),
                    cell_id: Some(66),
                    user_country: Some("BE".into()),
                    ..Default::default()
                },
            ),
        ];
        // Like Steam: the licenses follow a successful logon unasked.
        if eresult == 1 {
            replies.push(Reply::new(
                emsg::CLIENT_LICENSE_LIST,
                CMsgProtoBufHeader::default(),
                &library::license_list(),
            ));
        }
        replies
    });
}
