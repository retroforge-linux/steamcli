//! The socket games with our steamclient.so talk to (see `crates/steamclient`).
//!
//! [`Server`] listens on a socket file in a fresh 0700 folder. Every request
//! carries the token the launch was given; known tokens become a [`Call`] for
//! the host loop (`host.rs`), which answers from its own state and the CM
//! connection. From SteamInRust's `client/src/ipc.rs` (Linux only: no
//! Windows pipe, no Wine port, no overlay).

use crate::AppId;
use crate::protocol::{self, GameEvent, Reply, Request};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// A game's request, for the online loop to answer through `reply`.
pub struct Call {
    pub app_id: AppId,
    pub token: String,
    pub pid: u32,
    pub req: Request,
    pub reply: oneshot::Sender<Reply>,
}

pub struct Server {
    name: String,
    tokens: Tokens,
    task: tokio::task::AbortHandle,
}

/// One running launch: its game and the events waiting for its next Poll.
struct Slot {
    app_id: AppId,
    events: std::collections::VecDeque<GameEvent>,
    notify: Arc<tokio::sync::Notify>,
}

type Tokens = Arc<Mutex<HashMap<String, Slot>>>;

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
        remove_socket(&self.name);
    }
}

/// 128-bit cryptographically random hex token from the OS CSPRNG.
fn random_hex() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 16];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// A socket path in a new 0700 folder under `parent` (kept short: sun_path holds 107 bytes).
fn create_private_socket_path(parent: &std::path::Path) -> std::io::Result<String> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::create_dir_all(parent)?;
    let mut last = None;
    for _ in 0..8 {
        let dir = parent.join(format!("ipc-{}", &random_hex()[..12]));
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir.join("s.sock").to_string_lossy().into_owned()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("no socket folder")))
}

/// The socket file and its private folder.
fn remove_socket(name: &str) {
    let p = std::path::Path::new(name);
    let _ = std::fs::remove_file(p);
    if let Some(dir) = p.parent().filter(|d| {
        d.file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("ipc-"))
    }) {
        let _ = std::fs::remove_dir(dir);
    }
}

impl Server {
    /// Start listening on a socket under `parent`. Must run inside the tokio runtime.
    pub fn start(
        parent: &std::path::Path,
    ) -> std::io::Result<(Server, mpsc::UnboundedReceiver<Call>)> {
        use std::os::unix::fs::PermissionsExt;
        let name = create_private_socket_path(parent)?;
        let listener = tokio::net::UnixListener::bind(&name)?;
        std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o600))?;
        let tokens: Tokens = Arc::default();
        let (tx, rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(accept(listener, tokens.clone(), tx)).abort_handle();
        Ok((Server { name, tokens, task }, rx))
    }

    /// A new token for a game about to start.
    pub fn register(&self, app_id: AppId) -> String {
        let token = random_hex();
        self.tokens.lock().unwrap().insert(
            token.clone(),
            Slot {
                app_id,
                events: Default::default(),
                notify: Arc::default(),
            },
        );
        token
    }

    /// Queue an event for every running copy of `app_id`.
    pub fn push(&self, app_id: AppId, event: GameEvent) {
        for slot in self
            .tokens
            .lock()
            .unwrap()
            .values_mut()
            .filter(|s| s.app_id == app_id)
        {
            if slot.events.len() < 4096 {
                slot.events.push_back(event.clone());
            }
            slot.notify.notify_one();
        }
    }

    /// Queue an event for one launch only.
    pub fn push_to(&self, token: &str, event: GameEvent) {
        if let Some(slot) = self.tokens.lock().unwrap().get_mut(token) {
            if slot.events.len() < 4096 {
                slot.events.push_back(event);
            }
            slot.notify.notify_one();
        }
    }

    /// Something that can queue events for one launch from another task.
    pub fn pusher(&self, token: &str) -> Pusher {
        Pusher {
            tokens: self.tokens.clone(),
            token: token.to_string(),
        }
    }

    /// Games running right now (for routing Steam's pushes).
    pub fn running_apps(&self) -> Vec<AppId> {
        let mut apps: Vec<AppId> = self
            .tokens
            .lock()
            .unwrap()
            .values()
            .map(|s| s.app_id)
            .collect();
        apps.sort_unstable();
        apps.dedup();
        apps
    }

    pub fn forget(&self, token: &str) {
        self.tokens.lock().unwrap().remove(token);
    }

    /// Value for the game's `STEAMINRUST_IPC` variable.
    pub fn env_value(&self, token: &str) -> String {
        format!("{}|{}", self.name, token)
    }
}

/// Queues events for one launch (see [`Server::pusher`]).
#[derive(Clone)]
pub struct Pusher {
    tokens: Tokens,
    token: String,
}

impl Pusher {
    pub fn push(&self, event: GameEvent) {
        if let Some(slot) = self.tokens.lock().unwrap().get_mut(&self.token) {
            if slot.events.len() < 4096 {
                slot.events.push_back(event);
            }
            slot.notify.notify_one();
        }
    }
}

/// Games connect to the socket file (0600, in a 0700 folder).
async fn accept(
    listener: tokio::net::UnixListener,
    tokens: Tokens,
    tx: mpsc::UnboundedSender<Call>,
) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(serve_one(stream, tokens.clone(), tx.clone()));
            }
            Err(_) => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
}

async fn serve_one<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static>(
    pipe: S,
    tokens: Tokens,
    tx: mpsc::UnboundedSender<Call>,
) {
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    let (r, mut w) = tokio::io::split(pipe);
    let mut line = String::new();
    let mut reader = BufReader::new(r).take(1 << 20);
    let read = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await;
    let reply = match (
        read,
        serde_json::from_str::<protocol::Envelope>(line.trim()),
    ) {
        (Ok(Ok(_)), Ok(env)) => {
            let app_id = tokens.lock().unwrap().get(&env.token).map(|s| s.app_id);
            match app_id {
                None => Reply::Err {
                    message: "unknown launch".into(),
                },
                Some(_) if matches!(env.req, Request::Poll) => Reply::Events {
                    events: poll(&tokens, &env.token).await,
                },
                Some(app_id) => {
                    let (rtx, rrx) = oneshot::channel();
                    // Workshop downloads can take long (big levels); the rest answer quickly.
                    let wait = if matches!(env.req, Request::UgcDownload { .. }) {
                        Duration::from_secs(3600)
                    } else {
                        Duration::from_secs(40)
                    };
                    let _ = tx.send(Call {
                        app_id,
                        token: env.token,
                        pid: env.pid,
                        req: env.req,
                        reply: rtx,
                    });
                    match tokio::time::timeout(wait, rrx).await {
                        Ok(Ok(r)) => r,
                        _ => Reply::Err {
                            message: "steamcli didn't answer".into(),
                        },
                    }
                }
            }
        }
        _ => Reply::Err {
            message: "bad request".into(),
        },
    };
    if let Ok(mut out) = serde_json::to_string(&reply) {
        out.push('\n');
        let _ = w.write_all(out.as_bytes()).await;
        let _ = w.flush().await;
    }
}

/// Hand over queued events, waiting up to 20 s for the first one.
async fn poll(tokens: &Tokens, token: &str) -> Vec<GameEvent> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let notify = {
            let mut t = tokens.lock().unwrap();
            let Some(slot) = t.get_mut(token) else {
                return Vec::new();
            };
            if !slot.events.is_empty() {
                return slot.events.drain(..).collect();
            }
            slot.notify.clone()
        };
        if tokio::time::timeout_at(deadline, notify.notified())
            .await
            .is_err()
        {
            return Vec::new();
        }
    }
}

// ---------------------------------------------------------- user stats

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn ask(path: &str, token: &str) -> Reply {
        let mut s = tokio::net::UnixStream::connect(path).await.unwrap();
        let env = protocol::Envelope {
            token: token.into(),
            pid: 1,
            req: Request::Hello,
        };
        s.write_all(format!("{}\n", serde_json::to_string(&env).unwrap()).as_bytes())
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(s).read_line(&mut line).await.unwrap();
        serde_json::from_str::<Reply>(line.trim()).unwrap()
    }

    #[tokio::test]
    async fn socket_checks_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let (server, mut rx) = Server::start(dir.path()).unwrap();
        let token = server.register(7);
        let value = server.env_value(&token);
        let (path, given) = value.split_once('|').unwrap();
        assert_eq!(given, token);
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(std::path::Path::new(path)), 0o600);
        assert_eq!(mode(std::path::Path::new(path).parent().unwrap()), 0o700);
        // A wrong token never reaches the host.
        assert!(matches!(ask(path, "bad").await, Reply::Err { .. }));
        assert!(rx.try_recv().is_err());
        // The right one does.
        let p = path.to_string();
        let answer = tokio::spawn(async move { ask(&p, &token).await });
        let call = rx.recv().await.unwrap();
        assert_eq!(call.app_id, 7);
        let _ = call.reply.send(Reply::Err {
            message: "ok".into(),
        });
        assert!(matches!(answer.await.unwrap(), Reply::Err { message } if message == "ok"));
        // The socket and its folder go with the server.
        let folder = std::path::Path::new(path).parent().unwrap().to_path_buf();
        drop(server);
        assert!(!folder.exists());
    }

    #[tokio::test]
    async fn push_to_caps_queue_at_4096() {
        let dir = tempfile::tempdir().unwrap();
        let (server, _rx) = Server::start(dir.path()).unwrap();
        let token = server.register(480);
        assert_eq!(token.len(), 32);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        for _ in 0..5000 {
            server.push_to(
                &token,
                GameEvent::Signal {
                    from: 1,
                    data: Vec::new(),
                },
            );
        }
        let queued = server
            .tokens
            .lock()
            .unwrap()
            .get(&token)
            .unwrap()
            .events
            .len();
        assert_eq!(queued, 4096, "push_to must cap queued events at 4096");
    }
}
