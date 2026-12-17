//! A whole game run without Steam: the host answers the game's steamclient.so over the
//! socket, keeps what it stores, and records the time played once the game exits.

use gamehost::host::{Game, Host};
use gamehost::offline;
// The library's copy of the protocol: what crosses the socket is JSON.
use std::process::Stdio;
use steamclient::protocol::{ENV_IPC, Reply, Request};

/// One request through the library's own client (`steamclient::ipc`), as a game sends it.
async fn ask(req: Request) -> Reply {
    tokio::task::spawn_blocking(move || steamclient::ipc::request(req))
        .await
        .unwrap()
        .expect("the host answered")
}

#[tokio::test(flavor = "multi_thread")]
async fn offline_game_keeps_stats_and_play_time() {
    let dir = tempfile::tempdir().unwrap();
    let me = 76561197960287930;
    let game = Game {
        app_id: 480,
        install_dir: dir.path().join("steamapps/common/Spacewar"),
        steam_root: dir.path().into(),
    };
    let (host, calls) = Host::new(game, me, "player", dir.path(), dir.path()).unwrap();
    let ipc = host.env_value();
    // SAFETY: the only test in this binary; set before any thread reads it.
    unsafe { std::env::set_var(ENV_IPC, &ipc) };

    // The "game": runs until its stdin closes.
    let mut child = tokio::process::Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let stdin = child.stdin.take().unwrap();
    let run = tokio::spawn(host.run(calls, child, || async { None }));

    let Reply::Hello(session) = ask(Request::Hello).await else {
        panic!("no hello")
    };
    assert!(session.offline);
    assert_eq!(
        (session.app_id, session.steam_id, session.account.as_str()),
        (480, me, "player")
    );
    let stored = ask(Request::StoreStats {
        stats: vec![(21, 0b10)],
        crc: 7,
        reset: false,
    })
    .await;
    assert!(
        matches!(stored, Reply::Stored { eresult: 1, crc: 7 }),
        "{stored:?}"
    );
    // Legacy CD keys: the one Steam gave last time; none for another game.
    offline::remember_legacy_key(me, 480, "SPACEWAR-KEY");
    let Reply::LegacyKeys { keys } = ask(Request::LegacyKeys {
        apps: vec![480, 481, 570],
    })
    .await
    else {
        panic!("no keys")
    };
    let got: Vec<(u32, i32, &str)> = keys
        .iter()
        .map(|k| (k.app_id, k.eresult, k.key.0.as_str()))
        .collect();
    assert_eq!(
        got,
        [(480, 1, "SPACEWAR-KEY"), (481, 15, ""), (570, 15, "")]
    );
    // Needs Steam: fails, as in Steam's offline mode.
    assert!(matches!(
        ask(Request::LobbyList {
            filters: vec![],
            count: 10
        })
        .await,
        Reply::Err { .. }
    ));

    // Whole seconds are kept; a session of none isn't.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    drop(stdin);
    let status = run.await.unwrap().unwrap();
    assert!(status.success());

    assert_eq!(offline::stats_pending(me), vec![480]);
    let played = offline::play_sessions(me);
    assert_eq!(played.len(), 1);
    assert!(played[0].app_id == 480 && played[0].offline && !played[0].reported);
    // The socket and its folder are gone with the game.
    let socket = std::path::Path::new(ipc.split_once('|').unwrap().0);
    assert!(!socket.parent().unwrap().exists());
}
