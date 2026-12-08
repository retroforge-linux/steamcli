//! The login orchestrator (`login::run`) against a scripted fake Steam.

mod common;

use common::{CODE, PASSWORD, Plan, STEAM_ID, script_auth};
use fakecm::FakeCm;
use proto::EAuthSessionGuardType;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use steamcli_core::Error;
use steamcli_core::login::{self, Input, Options, Status};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

struct Harness {
    _cm: FakeCm,
    plan: Arc<Plan>,
    inputs: mpsc::Sender<Input>,
    status: watch::Receiver<Status>,
    task: JoinHandle<steamcli_core::Result<auth::Tokens>>,
}

async fn start(qr: bool, guards: Vec<EAuthSessionGuardType>) -> Harness {
    let cm = FakeCm::start().await;
    let plan = Arc::new(Plan::default());
    *plan.guards.lock().unwrap() = guards;
    script_auth(&cm, plan.clone());
    let (conn, _events) = net::Connection::connect_url(&cm.url()).await.unwrap();
    let (in_tx, in_rx) = mpsc::channel(4);
    let (st_tx, st_rx) = watch::channel(Status::Working);
    let opts = Options {
        device: auth::Device {
            name: "test".into(),
        },
        qr,
        guard_data: None,
        poll: Duration::from_millis(20),
    };
    let task = tokio::spawn(async move { login::run(&conn, opts, in_rx, st_tx).await });
    Harness {
        _cm: cm,
        plan,
        inputs: in_tx,
        status: st_rx,
        task,
    }
}

impl Harness {
    async fn until(&mut self, what: &str, pred: impl FnMut(&Status) -> bool) -> Status {
        let got =
            match tokio::time::timeout(Duration::from_secs(5), self.status.wait_for(pred)).await {
                Ok(Ok(s)) => Some(s.clone()),
                _ => None,
            };
        got.unwrap_or_else(|| panic!("no {what} status; last: {:?}", *self.status.borrow()))
    }

    async fn send(&self, input: Input) {
        self.inputs.send(input).await.unwrap();
    }

    async fn password(&self, password: &str) {
        self.send(Input::Password {
            account: "alice".into(),
            password: password.into(),
        })
        .await;
    }

    async fn finish(self) -> steamcli_core::Result<auth::Tokens> {
        tokio::time::timeout(Duration::from_secs(5), self.task)
            .await
            .expect("login finishes")
            .unwrap()
    }
}

fn is_waiting(s: &Status) -> bool {
    matches!(s, Status::Waiting { .. })
}

#[tokio::test]
async fn scanning_the_qr_code_logs_in() {
    let mut h = start(true, vec![]).await;

    let waiting = h.until("waiting", is_waiting).await;
    h.plan.qr_approved.store(true, Ordering::SeqCst);
    let done = h.until("done", |s| matches!(s, Status::Done { .. })).await;
    let tokens = h.finish().await.unwrap();

    assert_eq!(
        waiting,
        Status::Waiting {
            qr_url: Some("https://s.team/q/1/1".into()),
            error: None
        }
    );
    assert_eq!(
        done,
        Status::Done {
            account_name: "qruser".into()
        }
    );
    assert_eq!(tokens.steam_id, STEAM_ID);
    assert_eq!(tokens.guard_data.as_deref(), Some("guard-data"));
}

#[tokio::test]
async fn password_and_mobile_code_log_in() {
    let mut h = start(
        true,
        vec![
            EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceCode,
            EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceConfirmation,
        ],
    )
    .await;
    h.until("waiting", is_waiting).await;

    h.password(PASSWORD).await;
    let need = h
        .until("need code", |s| matches!(s, Status::NeedCode { .. }))
        .await;
    h.send(Input::Code("wrong".into())).await;
    let retry = h
        .until("code error", |s| {
            matches!(s, Status::NeedCode { error: Some(_), .. })
        })
        .await;
    h.send(Input::Code(CODE.into())).await;
    let tokens = h.finish().await.unwrap();

    assert_eq!(
        need,
        Status::NeedCode {
            email: false,
            hint: None,
            can_approve: true,
            error: None
        }
    );
    let Status::NeedCode { error: Some(e), .. } = retry else {
        unreachable!()
    };
    assert!(e.contains("Incorrect Steam Guard mobile code"), "{e}");
    assert_eq!(tokens.account_name, "alice");
}

#[tokio::test]
async fn email_code_shows_the_domain_hint() {
    let mut h = start(
        false,
        vec![EAuthSessionGuardType::KEAuthSessionGuardTypeEmailCode],
    )
    .await;
    h.until("waiting", is_waiting).await;

    h.password(PASSWORD).await;
    let need = h
        .until("need code", |s| matches!(s, Status::NeedCode { .. }))
        .await;

    assert_eq!(
        need,
        Status::NeedCode {
            email: true,
            hint: Some("example.com".into()),
            can_approve: false,
            error: None
        }
    );
}

#[tokio::test]
async fn approval_only_accounts_wait_for_the_app() {
    for (guard, email) in [
        (
            EAuthSessionGuardType::KEAuthSessionGuardTypeDeviceConfirmation,
            false,
        ),
        (
            EAuthSessionGuardType::KEAuthSessionGuardTypeEmailConfirmation,
            true,
        ),
    ] {
        let mut h = start(false, vec![guard]).await;
        h.until("waiting", is_waiting).await;

        h.password(PASSWORD).await;
        let approve = h
            .until("approve", |s| matches!(s, Status::Approve { .. }))
            .await;
        h.plan.password_approved.store(true, Ordering::SeqCst);

        assert_eq!(approve, Status::Approve { email });
        assert_eq!(h.finish().await.unwrap().account_name, "alice");
    }
}

#[tokio::test]
async fn no_guard_logs_straight_in() {
    let mut h = start(false, vec![]).await;
    h.until("waiting", is_waiting).await;
    h.plan.password_approved.store(true, Ordering::SeqCst);

    h.password(PASSWORD).await;

    assert_eq!(h.finish().await.unwrap().account_name, "alice");
}

#[tokio::test]
async fn wrong_password_keeps_the_qr_code() {
    let mut h = start(true, vec![]).await;
    h.until("waiting", is_waiting).await;

    h.password("nope").await;
    let err = h
        .until("error", |s| {
            matches!(s, Status::Waiting { error: Some(_), .. })
        })
        .await;

    let Status::Waiting {
        qr_url,
        error: Some(e),
    } = err
    else {
        unreachable!()
    };
    assert!(e.contains("Incorrect account name or password"), "{e}");
    assert!(qr_url.is_some());
}

#[tokio::test]
async fn code_before_password_is_explained() {
    let mut h = start(false, vec![]).await;
    h.until("waiting", is_waiting).await;

    h.send(Input::Code(CODE.into())).await;
    let err = h
        .until("error", |s| {
            matches!(s, Status::Waiting { error: Some(_), .. })
        })
        .await;

    assert!(format!("{err:?}").contains("password first"), "{err:?}");
}

#[tokio::test]
async fn expired_qr_code_is_renewed() {
    let mut h = start(true, vec![]).await;
    h.until("waiting", is_waiting).await;

    h.plan.qr_poll_fails.store(true, Ordering::SeqCst);
    let renewed = h
        .until(
            "new QR",
            |s| matches!(s, Status::Waiting { qr_url: Some(u), .. } if u.ends_with("/2")),
        )
        .await;

    assert!(is_waiting(&renewed));
    assert_eq!(h.plan.qr_begins.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn closing_every_front_end_cancels() {
    let mut h = start(false, vec![]).await;
    h.until("waiting", is_waiting).await;
    let Harness {
        inputs,
        mut status,
        task,
        _cm,
        ..
    } = h;

    drop(inputs);
    let result = task.await.unwrap();

    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    assert!(matches!(*status.borrow_and_update(), Status::Failed { .. }));
}

#[tokio::test]
async fn lost_connection_ends_the_login() {
    let mut h = start(true, vec![]).await;
    h.until("waiting", is_waiting).await;

    h._cm.disconnect_all();
    let result = h.finish().await;

    let err = result.err().unwrap();
    assert!(
        matches!(err, Error::Net(net::Error::Disconnected)),
        "{err:?}"
    );
}

#[test]
fn input_debug_hides_secrets() {
    let pw = format!(
        "{:?}",
        Input::Password {
            account: "alice".into(),
            password: "hunter2".into()
        }
    );
    let code = format!("{:?}", Input::Code("ABCDE".into()));
    assert!(pw.contains("alice") && !pw.contains("hunter2"), "{pw}");
    assert!(!code.contains("ABCDE"), "{code}");
}
