//! `library`: licenses → owned apps, and one app's details, against the
//! fake CM's library (see `common/library.rs`).

mod common;

use common::library::{ART, PACKAGE_TOKEN, script_library, script_store};
use common::{STEAM_ID, script_logon};
use fakecm::{FakeCm, Reply};
use net::emsg;
use proto::*;
use steamcli_core::library::{self, License, ListFilter};
use steamcli_core::session::{self, Endpoint, Session};
use steamcli_core::{Credentials, Error};

async fn logged_on() -> (FakeCm, Session) {
    let cm = FakeCm::start().await;
    script_logon(&cm, 1);
    script_library(&cm).await;
    let (conn, events) = session::connect(&Endpoint::Url(cm.url())).await.unwrap();
    let session = Session::logon(conn, events, &creds()).await.unwrap();
    (cm, session)
}

fn creds() -> Credentials {
    Credentials {
        account_name: "alice".into(),
        steam_id: STEAM_ID,
        refresh_token: "refresh-jwt".into(),
        guard_data: None,
    }
}

fn names(apps: &[library::AppInfo]) -> Vec<&str> {
    apps.iter().map(|a| a.name.as_str()).collect()
}

/// The store's art over app info's: Half-Life's portrait is the store's `portrait.png`, TF2 keeps
/// app info's hashed portrait and logo under the store's header; the store is asked in the
/// logon's country.
#[tokio::test]
async fn lists_each_games_art_from_the_store_and_app_info() {
    let (cm, mut session) = logged_on().await;
    let countries = script_store(&cm);
    let licenses = library::licenses(&mut session).await.unwrap();

    let apps = library::owned_apps(&session, &licenses, ListFilter::default())
        .await
        .unwrap();

    let (half_life, tf2, tiny) = (&apps[0].art, &apps[1].art, &apps[2].art);
    assert_eq!(half_life.portrait, format!("{ART}70/portrait.png?t=9"));
    assert_eq!(half_life.header, format!("{ART}70/store_header.jpg?t=9"));
    assert_eq!(tf2.portrait, format!("{ART}440/abc123/library_600x900.jpg"));
    assert_eq!(tf2.header, format!("{ART}440/store_header.jpg?t=9"));
    assert_eq!(tf2.logo, format!("{ART}440/def456/logo.png"));
    assert_eq!(*tiny, Default::default());
    assert_eq!(*countries.lock().unwrap(), vec!["BE"]);
    assert_eq!(session.country, "BE");
}

/// A store that does not answer costs the art it would have given, not the listing.
#[tokio::test]
async fn lists_app_infos_art_when_the_store_fails() {
    let (cm, mut session) = logged_on().await;
    let licenses = library::licenses(&mut session).await.unwrap();

    let apps = library::owned_apps(&session, &licenses, ListFilter::default())
        .await
        .unwrap();

    assert_eq!(
        names(&apps),
        vec!["Half-Life", "Team Fortress 2", "Tiny Game"]
    );
    assert_eq!(apps[0].art, Default::default());
    assert_eq!(apps[1].art.header, format!("{ART}440/header.jpg"));
    assert_eq!(cm.calls("StoreBrowse.GetItems#1"), 1);
}

/// One app's details carry its art too.
#[tokio::test]
async fn app_info_has_the_stores_art() {
    let (cm, session) = logged_on().await;
    script_store(&cm);

    let app = library::app_info(&session, 70).await.unwrap().unwrap();

    assert_eq!(app.art.portrait, format!("{ART}70/portrait.png?t=9"));
}

/// Expired licenses (package 300) are left out.
#[tokio::test]
async fn reads_licenses_sent_after_logon() {
    let (_cm, mut session) = logged_on().await;

    let licenses = library::licenses(&mut session).await.unwrap();

    assert_eq!(
        licenses,
        vec![
            License {
                package_id: 100,
                access_token: PACKAGE_TOKEN
            },
            License {
                package_id: 200,
                access_token: 0
            },
        ]
    );
}

#[tokio::test]
async fn lists_owned_games_sorted_by_name() {
    let (cm, mut session) = logged_on().await;
    let licenses = library::licenses(&mut session).await.unwrap();

    let apps = library::owned_apps(&session, &licenses, ListFilter::default())
        .await
        .unwrap();

    // DLC hidden by default; Broken fails its checksum; 999 is unknown.
    assert_eq!(
        names(&apps),
        vec!["Half-Life", "Team Fortress 2", "Tiny Game"]
    );
    let tf2 = &apps[1];
    assert_eq!((tf2.app_id, tf2.kind.as_str()), (440, "game"));
    assert_eq!(tf2.os_list, vec!["windows", "linux"]);
    let sent: CMsgClientPicsProductInfoRequest = cm
        .wait_for(emsg::CLIENT_PICS_PRODUCT_INFO_REQUEST)
        .await
        .body()
        .unwrap();
    assert_eq!(sent.packages[0].access_token(), PACKAGE_TOKEN);
}

#[tokio::test]
async fn all_lists_every_type_once() {
    let (_cm, mut session) = logged_on().await;
    let licenses = library::licenses(&mut session).await.unwrap();

    let apps = library::owned_apps(&session, &licenses, ListFilter { all: true })
        .await
        .unwrap();

    assert_eq!(
        names(&apps),
        vec![
            "Half-Life",
            "Team Fortress 2",
            "TF2 Pack",
            "Tiny DLC",
            "Tiny Game"
        ]
    );
    assert_eq!(apps[2].parent, Some(440));
}

#[tokio::test]
async fn app_info_has_depots_branches_and_cloud() {
    let (_cm, session) = logged_on().await;

    let tf2 = library::app_info(&session, 440).await.unwrap().unwrap();

    assert_eq!(tf2.install_dir, "Team Fortress 2");
    assert_eq!(tf2.depots[0].manifests[0].size, 2048);
    assert_eq!(tf2.branches[0].build_id, 100);
    assert_eq!(tf2.cloud.as_ref().unwrap().quota, 1000);
}

#[tokio::test]
async fn app_info_works_for_unowned_and_unknown_apps() {
    let (_cm, session) = logged_on().await;

    let cs = library::app_info(&session, 10).await.unwrap().unwrap();
    let unknown = library::app_info(&session, 999).await.unwrap();

    assert_eq!(cs.name, "Counter-Strike");
    assert!(unknown.is_none());
}

#[tokio::test]
async fn app_info_fetched_over_http_uses_the_access_token() {
    let (_cm, session) = logged_on().await;

    let hl = library::app_info(&session, 70).await.unwrap().unwrap();
    let broken = library::app_info(&session, 50).await.unwrap_err();

    assert_eq!(hl.name, "Half-Life");
    assert!(
        matches!(broken, Error::AppInfoUnreadable(50)),
        "content not matching its hash: {broken:?}"
    );
}

#[tokio::test]
async fn keeps_a_license_list_sent_before_the_logon_response() {
    let cm = FakeCm::start().await;
    cm.on_emsg(emsg::CLIENT_LOGON, |_| {
        let header = CMsgProtoBufHeader {
            steamid: Some(STEAM_ID),
            client_sessionid: Some(1),
            ..Default::default()
        };
        vec![
            Reply::new(
                emsg::CLIENT_LICENSE_LIST,
                CMsgProtoBufHeader::default(),
                &common::library::license_list(),
            ),
            Reply::new(
                emsg::CLIENT_LOGON_RESPONSE,
                header,
                &CMsgClientLogonResponse {
                    eresult: Some(1),
                    ..Default::default()
                },
            ),
        ]
    });
    let (conn, events) = session::connect(&Endpoint::Url(cm.url())).await.unwrap();
    let mut session = Session::logon(conn, events, &creds()).await.unwrap();

    let licenses = library::licenses(&mut session).await.unwrap();

    assert_eq!(licenses.len(), 2);
}
