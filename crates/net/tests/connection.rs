//! `Connection` against the in-process fake CM.

use fakecm::{FakeCm, Reply};
use net::{Connection, Error, emsg};
use proto::*;

async fn connect(cm: &FakeCm) -> (Connection, net::connection::Events) {
    Connection::connect_url(&cm.url())
        .await
        .expect("connect to fake CM")
}

fn rsa_key_method(cm: &FakeCm) {
    cm.on_method(
        "Authentication.GetPasswordRSAPublicKey#1",
        |req: CAuthenticationGetPasswordRsaPublicKeyRequest| {
            Ok(CAuthenticationGetPasswordRsaPublicKeyResponse {
                publickey_mod: Some(format!("mod-for-{}", req.account_name())),
                ..Default::default()
            })
        },
    );
}

#[tokio::test]
async fn service_call_round_trips_before_logon() {
    let cm = FakeCm::start().await;
    rsa_key_method(&cm);
    let (conn, _events) = connect(&cm).await;

    let resp: CAuthenticationGetPasswordRsaPublicKeyResponse = conn
        .call(
            "Authentication.GetPasswordRSAPublicKey#1",
            &CAuthenticationGetPasswordRsaPublicKeyRequest {
                account_name: Some("alice".into()),
            },
        )
        .await
        .unwrap();

    assert_eq!(resp.publickey_mod(), "mod-for-alice");
    let sent = cm.received();
    assert_eq!(
        sent[0].emsg,
        emsg::SERVICE_METHOD_CALL_FROM_CLIENT_NON_AUTHED
    );
    assert!(sent[0].header.jobid_source.is_some());
}

#[tokio::test]
async fn service_call_reports_eresult() {
    let cm = FakeCm::start().await;
    cm.on_method(
        "Authentication.GetPasswordRSAPublicKey#1",
        |_: CAuthenticationGetPasswordRsaPublicKeyRequest| {
            Err::<CAuthenticationGetPasswordRsaPublicKeyResponse, _>(84)
        },
    );
    let (conn, _events) = connect(&cm).await;

    let err = conn
        .call::<_, CAuthenticationGetPasswordRsaPublicKeyResponse>(
            "Authentication.GetPasswordRSAPublicKey#1",
            &CAuthenticationGetPasswordRsaPublicKeyRequest::default(),
        )
        .await
        .unwrap_err();

    assert!(matches!(err, Error::EResult(84, _)), "{err:?}");
    assert!(err.to_string().contains("Too many attempts"), "{err}");
}

#[tokio::test]
async fn logged_on_session_is_stamped_on_messages() {
    let cm = FakeCm::start().await;
    rsa_key_method(&cm);
    let (conn, _events) = connect(&cm).await;

    conn.set_session(76561197960287930, 1234);
    assert!(conn.is_logged_on());
    assert_eq!(conn.steam_id(), 76561197960287930);
    let packet = conn
        .call_packet(
            "Authentication.GetPasswordRSAPublicKey#1",
            &CAuthenticationGetPasswordRsaPublicKeyRequest::default(),
        )
        .await
        .unwrap();
    conn.send(emsg::CLIENT_HEARTBEAT, &CMsgClientHeartBeat::default())
        .unwrap();

    assert_eq!(packet.eresult(), 1);
    let call = cm.wait_for(emsg::SERVICE_METHOD_CALL_FROM_CLIENT).await;
    assert_eq!(call.header.steamid, Some(76561197960287930));
    assert_eq!(call.header.client_sessionid, Some(1234));
    let hb = cm.wait_for(emsg::CLIENT_HEARTBEAT).await;
    assert_eq!(hb.header.client_sessionid, Some(1234));
}

#[tokio::test]
async fn unsolicited_messages_arrive_as_events() {
    let cm = FakeCm::start().await;
    let (conn, mut events) = connect(&cm).await;
    // Make sure the server has registered this client before pushing.
    conn.send(emsg::CLIENT_HELLO, &CMsgClientHello::default())
        .unwrap();
    cm.wait_for(emsg::CLIENT_HELLO).await;

    cm.push(Reply::new(
        emsg::CLIENT_LOGGED_OFF,
        CMsgProtoBufHeader::default(),
        &CMsgClientLoggedOff { eresult: Some(34) },
    ));

    let p = events.recv().await.unwrap();
    assert_eq!(p.emsg, emsg::CLIENT_LOGGED_OFF);
    assert_eq!(p.body::<CMsgClientLoggedOff>().unwrap().eresult(), 34);
}

#[tokio::test]
async fn multi_messages_are_unpacked_to_jobs_and_events() {
    for gzip in [false, true] {
        let cm = FakeCm::start().await;
        cm.on_emsg(emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST, move |req| {
            let reply = |last: bool| {
                Reply::to_job(
                    emsg::CLIENT_PICS_PRODUCT_INFO_RESPONSE,
                    req,
                    &CMsgClientPicsProductInfoResponse {
                        response_pending: Some(!last),
                        ..Default::default()
                    },
                )
            };
            let event = Reply::new(
                emsg::CLIENT_LICENSE_LIST,
                CMsgProtoBufHeader::default(),
                &CMsgClientLicenseList::default(),
            );
            vec![Reply::multi(&[reply(false), event, reply(true)], gzip)]
        });
        let (conn, mut events) = connect(&cm).await;

        let parts = conn
            .request_many(
                emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST,
                &CMsgClientPicsProductInfoRequest::default(),
                |p| {
                    !p.body::<CMsgClientPicsProductInfoResponse>()
                        .unwrap()
                        .response_pending()
                },
            )
            .await
            .unwrap();

        assert_eq!(parts.len(), 2, "gzip={gzip}");
        assert_eq!(events.recv().await.unwrap().emsg, emsg::CLIENT_LICENSE_LIST);
    }
}

#[tokio::test]
async fn garbage_frames_are_skipped() {
    let cm = FakeCm::start().await;
    cm.on_emsg(emsg::CLIENT_HELLO, |_| {
        vec![
            Reply::raw(vec![1, 2, 3]),
            Reply::new(
                emsg::CLIENT_LICENSE_LIST,
                CMsgProtoBufHeader::default(),
                &CMsgClientLicenseList::default(),
            ),
        ]
    });
    let (conn, mut events) = connect(&cm).await;

    conn.send(emsg::CLIENT_HELLO, &CMsgClientHello::default())
        .unwrap();

    assert_eq!(events.recv().await.unwrap().emsg, emsg::CLIENT_LICENSE_LIST);
}

#[tokio::test]
async fn pending_request_fails_when_server_disconnects() {
    let cm = FakeCm::start().await;
    // Swallow the request so it stays pending.
    cm.on_emsg(emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY, |_| Vec::new());
    let (conn, mut events) = connect(&cm).await;

    let pending = tokio::spawn({
        let conn = conn.clone();
        async move {
            conn.request(
                emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY,
                &CMsgClientGetDepotDecryptionKey::default(),
            )
            .await
        }
    });
    cm.wait_for(emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY).await;
    cm.disconnect_all();

    assert!(matches!(pending.await.unwrap(), Err(Error::Disconnected)));
    assert!(
        events.recv().await.is_none(),
        "event stream ends on disconnect"
    );
    let later = conn
        .request(
            emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY,
            &CMsgClientGetDepotDecryptionKey::default(),
        )
        .await;
    assert!(
        matches!(later, Err(Error::Disconnected)),
        "fails at once, no 30 s timeout"
    );
}

#[tokio::test]
async fn notifications_and_plain_messages_are_sent() {
    let cm = FakeCm::start().await;
    let (conn, _events) = connect(&cm).await;

    conn.notify_service(
        "SteamNotification.MarkNotificationsRead#1",
        &CMsgClientHello::default(),
    )
    .unwrap();
    conn.send_plain(emsg::CLIENT_ACKNOWLEDGE_CLAN_INVITE, &[9, 9])
        .unwrap();

    conn.flush().await.unwrap();
    assert!(matches!(
        Connection::closed().flush().await,
        Err(Error::Disconnected)
    ));
    let notif = cm.wait_for(emsg::SERVICE_METHOD_CALL_FROM_CLIENT).await;
    assert_eq!(
        notif.header.target_job_name(),
        "SteamNotification.MarkNotificationsRead#1"
    );
    let plain = cm.wait_for(emsg::CLIENT_ACKNOWLEDGE_CLAN_INVITE).await;
    assert_eq!(plain.body, vec![9, 9]);
    assert!(conn.endpoint().starts_with("ws://127.0.0.1:"));
}

#[tokio::test]
async fn plain_request_gets_its_plain_reply() {
    let cm = FakeCm::start().await;
    cm.on_emsg(emsg::CLIENT_GET_LEGACY_GAME_KEY, |req| {
        // Unsolicited first: an older-format message no job waits for is dropped.
        let stray = Reply::raw(net::Packet::encode_plain(
            emsg::CLIENT_GET_LEGACY_GAME_KEY_RESPONSE,
            0,
            0,
            &[0],
        ));
        let mut body = req.body.clone();
        body.extend_from_slice(&[1, 0, 0, 0]);
        vec![
            stray,
            Reply::plain_to_job(emsg::CLIENT_GET_LEGACY_GAME_KEY_RESPONSE, req, &body),
        ]
    });
    let (conn, mut events) = connect(&cm).await;
    conn.set_session(76561197960287930, 1234);

    let reply = conn
        .request_plain(emsg::CLIENT_GET_LEGACY_GAME_KEY, &480u32.to_le_bytes())
        .await
        .unwrap();
    assert!(reply.plain);
    assert_eq!(reply.emsg, emsg::CLIENT_GET_LEGACY_GAME_KEY_RESPONSE);
    assert_eq!(reply.body, [224, 1, 0, 0, 1, 0, 0, 0]);
    // The request carried a job and the session, in the older header.
    let sent = cm.wait_for(emsg::CLIENT_GET_LEGACY_GAME_KEY).await;
    assert!(sent.plain);
    assert_eq!(sent.body, 480u32.to_le_bytes());
    assert_ne!(sent.header.jobid_source(), NO_JOB);
    assert_eq!(sent.header.steamid(), 76561197960287930);
    assert_eq!(sent.header.client_sessionid(), 1234);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), events.recv())
            .await
            .is_err(),
        "older-format messages never reach the event stream"
    );
}

#[tokio::test]
async fn plain_request_fails_when_disconnected() {
    assert!(matches!(
        Connection::closed()
            .request_plain(emsg::CLIENT_GET_LEGACY_GAME_KEY, &[0; 4])
            .await,
        Err(Error::Disconnected)
    ));
}
