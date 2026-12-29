//! A game asks for Steam's keyboard, and the frontend that started it shows one.
//! Its own test binary: the game's side finds the host through the environment.

use gamehost::host::{Game, Host};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
// The library's copy of the protocol: what crosses the socket is JSON.
use steamclient::ipc::request;
use steamclient::protocol::{ENV_IPC, GameEvent, Reply, Request, TextInput};

/// The frontend's end of one request: what it was asked, and the connection to answer on.
fn asked(l: &UnixListener) -> (serde_json::Value, BufReader<UnixStream>) {
    let mut conn = BufReader::new(l.accept().unwrap().0);
    let mut line = String::new();
    conn.read_line(&mut line).unwrap();
    (serde_json::from_str(&line).unwrap(), conn)
}

/// The next thing the game is told of its keyboard.
fn told() -> (bool, Option<String>) {
    loop {
        if let Some(Reply::Events { events }) = request(Request::Poll) {
            for e in events {
                if let GameEvent::TextInput { floating, text } = e {
                    return (floating, text);
                }
            }
        }
    }
}

fn ask(input: &TextInput) -> bool {
    let input = input.clone();
    matches!(request(Request::TextInput { input }), Some(Reply::Ok))
}

#[tokio::test(flavor = "multi_thread")]
async fn the_frontend_answers_the_game() {
    let dir = tempfile::tempdir().unwrap();
    let game = Game {
        app_id: 480,
        install_dir: dir.path().into(),
        steam_root: dir.path().into(),
    };
    let (mut host, calls) =
        Host::new(game, 76561197960287936, "player", dir.path(), dir.path()).unwrap();
    let socket = dir.path().join("keyboard.sock");
    host.set_text_input(socket.clone());
    // SAFETY: the only test in this binary; set before any thread reads it.
    unsafe { std::env::set_var(ENV_IPC, host.env_value()) };
    let mut child = tokio::process::Command::new("sleep");
    let child = child.arg("60").kill_on_drop(true).spawn().unwrap();
    let run = tokio::spawn(host.run(calls, child, || async { None }));

    let game = tokio::task::spawn_blocking(move || {
        let name = TextInput {
            description: "Your name".into(),
            text: "Bob".into(),
            max_chars: 4,
            ..Default::default()
        };
        // The frontend isn't there: no keyboard.
        assert!(!ask(&name));

        let l = UnixListener::bind(&socket).unwrap();
        std::thread::scope(|s| {
            // A text comes back, no longer than the game takes. Only one keyboard at a time.
            let front = s.spawn(|| {
                let (q, mut conn) = asked(&l);
                assert_eq!((&q["app_id"], &q["max_chars"]), (&480.into(), &4.into()));
                assert_eq!(
                    (&q["description"], &q["text"]),
                    (&"Your name".into(), &"Bob".into())
                );
                assert_eq!(
                    (&q["floating"], &q["password"]),
                    (&false.into(), &false.into())
                );
                conn.get_mut().write_all(b"{\"shown\":true}\n").unwrap();
                conn
            });
            assert!(ask(&name));
            assert!(!ask(&name));
            let mut conn = front.join().unwrap();
            conn.get_mut()
                .write_all("{\"text\":\"Zoë B\"}\n".as_bytes())
                .unwrap();
            assert_eq!(told(), (false, Some("Zoë ".into())));

            // Cancelled: the frontend just closes.
            let front = s.spawn(|| {
                let (_, mut conn) = asked(&l);
                conn.get_mut().write_all(b"{\"shown\":true}\n").unwrap();
            });
            assert!(ask(&name));
            front.join().unwrap();
            assert_eq!(told(), (false, None));

            // One the frontend can't show: the game hears so at once.
            let front = s.spawn(|| drop(asked(&l)));
            assert!(!ask(&TextInput {
                floating: true,
                ..Default::default()
            }));
            front.join().unwrap();

            // Taken back by the game: the frontend sees the connection close.
            let front = s.spawn(|| {
                let (q, mut conn) = asked(&l);
                assert_eq!(q["field"], serde_json::json!([1, 2, 3, 4]));
                conn.get_mut().write_all(b"{\"shown\":true}\n").unwrap();
                assert_eq!(conn.read(&mut [0; 8]).unwrap(), 0);
            });
            assert!(ask(&TextInput {
                floating: true,
                field: [1, 2, 3, 4],
                ..Default::default()
            }));
            let close = |floating| {
                matches!(
                    request(Request::TextInputClose { floating }),
                    Some(Reply::Ok)
                )
            };
            assert!(!close(false));
            assert!(close(true));
            front.join().unwrap();
            assert_eq!(told(), (true, None));
            assert!(!close(true));
        });
    });
    game.await.unwrap();
    run.abort();
}
