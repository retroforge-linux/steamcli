//! The keyboard a game asks Steam for, shown by whoever started the game: a frontend listens
//! on a Unix socket and gives its path as `--text-input` (`STEAMCLI_TEXT_INPUT`).
//!
//! Each request is one connection. steamcli writes a JSON line ([`Asked`]); the frontend
//! answers `{"shown":true}` once its keyboard is up, then `{"text":"…"}` when the player is
//! done (`{}` for a floating keyboard, whose keys went to the game). Closing the connection
//! without it is "cancelled"; without the first line, "no keyboard here". steamcli closes the
//! connection when the game takes its request back or ends.

use crate::protocol::{GameEvent, Reply, TextInput};
use crate::server::Pusher;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::oneshot;

/// The game waits for this: how long the frontend has to say it shows a keyboard.
const SHOWN_WITHIN: Duration = Duration::from_secs(3);
/// The longest answer read.
const MAX_ANSWER: u64 = 1 << 20;

/// What the frontend is asked.
#[derive(Debug, Serialize)]
struct Asked<'a> {
    app_id: u32,
    pid: u32,
    #[serde(flatten)]
    input: &'a TextInput,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Answer {
    shown: bool,
    text: Option<String>,
}

/// The one keyboard open now, and how to close it.
struct Open {
    floating: bool,
    /// Gone once the game took its request back.
    close: Option<oneshot::Sender<()>>,
}

#[derive(Default)]
pub struct Keyboard {
    socket: Option<PathBuf>,
    open: Arc<Mutex<Option<Open>>>,
}

impl Keyboard {
    pub fn new(socket: PathBuf) -> Self {
        Self {
            socket: Some(socket),
            ..Default::default()
        }
    }

    /// Ask the frontend for a keyboard. `reply` says whether it's shown; what comes of it goes
    /// to the game through `game`.
    pub fn show(
        &self,
        app_id: u32,
        pid: u32,
        input: TextInput,
        game: Pusher,
        reply: oneshot::Sender<Reply>,
    ) {
        let no = |reply: oneshot::Sender<Reply>, message: &str| {
            let _ = reply.send(Reply::Err {
                message: message.into(),
            });
        };
        let Some(socket) = self.socket.clone() else {
            return no(reply, "no keyboard here (--text-input)");
        };
        let (close, mut closed) = oneshot::channel();
        {
            let mut open = self.open.lock().unwrap();
            if open.is_some() {
                return no(reply, "a keyboard is already open");
            }
            *open = Some(Open {
                floating: input.floating,
                close: Some(close),
            });
        }
        let open = self.open.clone();
        tokio::spawn(async move {
            let talk = tokio::time::timeout(SHOWN_WITHIN, start(&socket, app_id, pid, &input));
            let mut lines = match talk.await {
                Ok(Ok(lines)) => lines,
                failed => {
                    open.lock().unwrap().take();
                    let why = match failed {
                        Ok(Err(e)) => e.to_string(),
                        _ => "no answer".into(),
                    };
                    tracing::warn!("app {app_id} asked for a keyboard, none shown: {why}");
                    return no(reply, "no keyboard shown");
                }
            };
            let _ = reply.send(Reply::Ok);
            let answer = tokio::select! {
                a = next(&mut lines) => a.ok(),
                // Taken back: the connection closes with `lines`.
                _ = &mut closed => None,
            };
            drop(lines);
            open.lock().unwrap().take();
            let text = answer.and_then(|a| a.text).map(|t| match input.max_chars {
                0 => t,
                n => t.chars().take(n as usize).collect(),
            });
            game.push(GameEvent::TextInput {
                floating: input.floating,
                text,
            });
        });
    }

    /// Close the keyboard the game asked for; false when it isn't open.
    pub fn close(&self, floating: bool) -> bool {
        // Dropping its sender ends the wait in `show`, which then frees the slot.
        match self.open.lock().unwrap().as_mut() {
            Some(o) if o.floating == floating => o.close.take().is_some(),
            _ => false,
        }
    }
}

type Lines = tokio::io::Take<BufReader<UnixStream>>;

async fn start(
    socket: &std::path::Path,
    app_id: u32,
    pid: u32,
    input: &TextInput,
) -> std::io::Result<Lines> {
    let mut stream = UnixStream::connect(socket).await?;
    let mut line = serde_json::to_string(&Asked { app_id, pid, input })?;
    line.push('\n');
    stream.write_all(line.as_bytes()).await?;
    let mut lines = BufReader::new(stream).take(MAX_ANSWER);
    match next(&mut lines).await?.shown {
        true => Ok(lines),
        false => Err(std::io::Error::other("refused")),
    }
}

async fn next(lines: &mut Lines) -> std::io::Result<Answer> {
    let mut line = String::new();
    if lines.read_line(&mut line).await? == 0 {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(serde_json::from_str(&line)?)
}
