//! `session::connect` and `Session::logon` against the fake CM.

mod common;

use common::{STEAM_ID, script_logon};
use fakecm::{FakeCm, Reply};
use net::emsg;
use proto::*;
use steamcli_core::session::{self, Endpoint, Session};
use steamcli_core::{Credentials, Error};

fn creds() -> Credentials {
    Credentials {
        account_name: "alice".into(),
        steam_id: STEAM_ID,
        refresh_token: "refresh-jwt".into(),
        guard_data: None,
    }
}

async fn logon(cm: &FakeCm) -> Result<Session, Error> {
    let (conn, events) = session::connect(&Endpoint::Url(cm.url())).await?;
    Session::logon(conn, events, &creds()).await
}

#[tokio::test]
async fn logs_on_with_refresh_token() {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);

    let session = logon(&cm).await.unwrap();

    assert_eq!(session.steam_id, STEAM_ID);
    assert_eq!(session.account_name, "alice");
    assert_eq!(session.cell_id, 66);
    assert!(session.connection().is_logged_on());
    let hello: CMsgClientHello = cm.wait_for(emsg::CLIENT_HELLO).await.body().unwrap();
    assert_eq!(hello.protocol_version, Some(session::PROTOCOL_VERSION));
    let sent: CMsgClientLogon = cm.wait_for(emsg::CLIENT_LOGON).await.body().unwrap();
    assert_eq!(sent.account_name(), "alice");
    assert_eq!(sent.access_token(), "refresh-jwt");
    assert!(
        sent.obfuscated_private_ip.is_some(),
        "own logon id, so Steam keeps other sessions"
    );
}

#[tokio::test]
async fn rejected_token_asks_for_a_new_login() {
    for code in [
        net::eresult::ACCESS_DENIED,
        net::eresult::EXPIRED,
        net::eresult::INVALID_PASSWORD,
    ] {
        let cm = FakeCm::start().await;
        script_logon(&cm, code);

        let err = logon(&cm).await.err().unwrap();

        assert!(matches!(err, Error::LoginRejected(_)), "{code}: {err:?}");
        assert!(err.to_string().contains("steamcli login"), "{err}");
    }
}

#[tokio::test]
async fn other_logon_failures_are_steam_errors() {
    let cm = FakeCm::start().await;
    script_logon(&cm, net::eresult::SERVICE_UNAVAILABLE);

    let err = logon(&cm).await.err().unwrap();

    assert!(
        matches!(err, Error::Net(net::Error::EResult(20, _))),
        "{err:?}"
    );
}

#[tokio::test]
async fn logged_off_while_waiting_is_an_error() {
    let cm = FakeCm::start().await;
    cm.on_emsg(emsg::CLIENT_LOGON, |_| {
        vec![Reply::new(
            emsg::CLIENT_LOGGED_OFF,
            CMsgProtoBufHeader::default(),
            &CMsgClientLoggedOff { eresult: Some(6) },
        )]
    });

    let err = logon(&cm).await.err().unwrap();

    assert!(err.to_string().contains("another location"), "{err}");
}

#[tokio::test]
async fn disconnect_while_waiting_is_an_error() {
    let cm = FakeCm::start().await;
    let (conn, events) = session::connect(&Endpoint::Url(cm.url())).await.unwrap();
    cm.wait_for(emsg::CLIENT_HELLO).await;
    cm.disconnect_all();

    let err = Session::logon(conn, events, &creds()).await.err().unwrap();

    assert!(
        matches!(err, Error::Net(net::Error::Disconnected)),
        "{err:?}"
    );
}

#[tokio::test]
async fn waits_for_messages_and_logs_off() {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);
    let mut session = logon(&cm).await.unwrap();

    cm.push(Reply::new(
        emsg::CLIENT_LICENSE_LIST,
        CMsgProtoBufHeader::default(),
        &CMsgClientLicenseList::default(),
    ));
    let licenses = session.wait_for(emsg::CLIENT_LICENSE_LIST).await.unwrap();
    session.log_off().await;

    assert_eq!(licenses.emsg, emsg::CLIENT_LICENSE_LIST);
    let off = cm.wait_for(emsg::CLIENT_LOG_OFF).await;
    assert_eq!(off.header.client_sessionid, Some(4242));
}
