//! A game whose program starts the game proper and exits (Braid's launcher): the host keeps
//! answering until the game's last process ends, as Steam's reaper waits for it.
//! Its own test binary: becoming a child subreaper changes the whole process.

use gamehost::host::{Game, Host, adopt_orphans};
use std::time::{Duration, Instant};
// The library's copy of the protocol: what crosses the socket is JSON.
use steamclient::protocol::{ENV_IPC, Reply, Request};

#[tokio::test(flavor = "multi_thread")]
async fn host_waits_for_the_last_process() {
    let dir = tempfile::tempdir().unwrap();
    let game = Game {
        app_id: 480,
        install_dir: dir.path().into(),
        steam_root: dir.path().into(),
    };
    let (host, calls) =
        Host::new(game, 76561197960287932, "player", dir.path(), dir.path()).unwrap();
    // SAFETY: the only test in this binary; set before any thread reads it.
    unsafe { std::env::set_var(ENV_IPC, host.env_value()) };
    assert!(adopt_orphans());

    let started = Instant::now();
    // The program leaves the game running and exits at once.
    let child = tokio::process::Command::new("sh")
        .args(["-c", "sleep 2 & exit 3"])
        .spawn()
        .unwrap();
    let run = tokio::spawn(host.run(calls, child, || async { None }));

    // After the program has gone, the game is still answered.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let hello = tokio::task::spawn_blocking(|| steamclient::ipc::request(Request::Hello))
        .await
        .unwrap();
    assert!(matches!(hello, Some(Reply::Hello(_))), "{hello:?}");

    let status = run.await.unwrap().unwrap();
    // The program's exit code, once the last process is done.
    assert_eq!(status.code(), Some(3));
    assert!(
        started.elapsed() >= Duration::from_millis(1900),
        "{:?}",
        started.elapsed()
    );
}
