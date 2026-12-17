//! A live CM connection. Cheap to clone; all clones share one socket.

use crate::{Error, Packet, Result, emsg};
use futures_util::{SinkExt, StreamExt};
use prost::Message;
use proto::{CMsgProtoBufHeader, NO_JOB};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message as WsMessage;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: String,
    out: mpsc::UnboundedSender<Outgoing>,
    jobs: Mutex<HashMap<u64, mpsc::UnboundedSender<Packet>>>,
    next_job: AtomicU64,
    steam_id: AtomicU64,
    session_id: AtomicI32,
    /// Set once the socket is gone; later sends fail at once.
    closed: AtomicBool,
}

/// What the writer task sends: a frame, or a marker answered once all
/// earlier frames are written.
enum Outgoing {
    Frame(Vec<u8>),
    Flush(tokio::sync::oneshot::Sender<()>),
}

/// Incoming messages that are not replies to a request (friend updates, etc).
pub type Events = mpsc::UnboundedReceiver<Packet>;

impl Connection {
    /// Open a WebSocket to one CM endpoint (`host:port`).
    pub async fn connect(endpoint: &str) -> Result<(Connection, Events)> {
        crate::directory::ensure_crypto_provider();
        let url = format!("wss://{endpoint}/cmsocket/");
        tracing::info!("connecting to {url}");
        let (ws, _) = match proxy() {
            // Through an HTTP proxy (STEAMCLI_PROXY).
            Some(proxy) => {
                let tcp = tunnel(&proxy, endpoint).await?;
                tokio_tungstenite::client_async_tls(url.as_str(), tcp).await?
            }
            None => tokio_tungstenite::connect_async(url.as_str()).await?,
        };
        Ok(Self::start(ws, endpoint))
    }

    /// Open a WebSocket to a full URL (`wss://…` or `ws://…`), ignoring
    /// `STEAMCLI_PROXY`. For tests and custom CM endpoints.
    pub async fn connect_url(url: &str) -> Result<(Connection, Events)> {
        crate::directory::ensure_crypto_provider();
        tracing::info!("connecting to {url}");
        let (ws, _) = tokio_tungstenite::connect_async(url).await?;
        Ok(Self::start(ws, url))
    }

    /// Spawn the reader and writer tasks for an open socket.
    fn start<S>(ws: tokio_tungstenite::WebSocketStream<S>, endpoint: &str) -> (Connection, Events)
    where
        S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sink, mut stream) = ws.split();

        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Outgoing>();
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        let inner = Arc::new(Inner {
            endpoint: endpoint.to_string(),
            out: out_tx,
            jobs: Mutex::new(HashMap::new()),
            next_job: AtomicU64::new(1),
            steam_id: AtomicU64::new(0),
            session_id: AtomicI32::new(0),
            closed: AtomicBool::new(false),
        });

        // Writer: forward queued frames to the socket.
        tokio::spawn(async move {
            while let Some(out) = out_rx.recv().await {
                let frame = match out {
                    Outgoing::Frame(frame) => frame,
                    // Everything queued before this has been written.
                    Outgoing::Flush(done) => {
                        let _ = done.send(());
                        continue;
                    }
                };
                if let Err(e) = sink.send(WsMessage::Binary(frame.into())).await {
                    tracing::warn!("send failed: {e}");
                    break;
                }
            }
            let _ = sink.close().await;
        });

        // Reader: decode frames, route job replies, forward everything else.
        let reader = Arc::downgrade(&inner);
        tokio::spawn(async move {
            while let Some(msg) = stream.next().await {
                let data = match msg {
                    Ok(WsMessage::Binary(b)) => b,
                    Ok(WsMessage::Close(frame)) => {
                        tracing::info!("server closed connection: {frame:?}");
                        break;
                    }
                    Ok(_) => continue,
                    Err(e) => {
                        tracing::warn!("socket error: {e}");
                        break;
                    }
                };
                let Some(inner) = reader.upgrade() else { break };
                match decode_ws_frame(&data) {
                    Ok(packets) => {
                        for p in packets {
                            inner.route(p, &event_tx);
                        }
                    }
                    Err(e) => tracing::warn!("bad frame: {e}"),
                }
            }
            // Dropping senders wakes every pending request with Disconnected.
            // Mark closed before clearing, so a request that registers its
            // job after the clear still fails at its send.
            if let Some(inner) = reader.upgrade() {
                inner.closed.store(true, Ordering::SeqCst);
                inner.jobs.lock().unwrap().clear();
            }
        });

        (Connection { inner }, event_rx)
    }

    /// A connection that is already gone: every send fails at once with
    /// [`Error::Disconnected`]. Stands in for the real one while offline.
    pub fn closed() -> Connection {
        let (out, _) = mpsc::unbounded_channel();
        Connection {
            inner: Arc::new(Inner {
                endpoint: String::new(),
                out,
                jobs: Mutex::new(HashMap::new()),
                next_job: AtomicU64::new(1),
                steam_id: AtomicU64::new(0),
                session_id: AtomicI32::new(0),
                closed: AtomicBool::new(true),
            }),
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.inner.endpoint
    }

    pub fn steam_id(&self) -> u64 {
        self.inner.steam_id.load(Ordering::Relaxed)
    }

    pub fn is_logged_on(&self) -> bool {
        self.inner.session_id.load(Ordering::Relaxed) != 0
    }

    /// Remember who we are after `ClientLogon` succeeds; stamped on every
    /// following message header.
    pub fn set_session(&self, steam_id: u64, session_id: i32) {
        self.inner.steam_id.store(steam_id, Ordering::Relaxed);
        self.inner.session_id.store(session_id, Ordering::Relaxed);
    }

    fn header(&self) -> CMsgProtoBufHeader {
        let sid = self.inner.session_id.load(Ordering::Relaxed);
        CMsgProtoBufHeader {
            steamid: Some(self.steam_id()),
            client_sessionid: (sid != 0).then_some(sid),
            ..Default::default()
        }
    }

    /// Send a message without waiting for a reply.
    pub fn send(&self, emsg: u32, body: &impl Message) -> Result<()> {
        self.send_with(emsg, self.header(), body)
    }

    /// Send a message in Steam's older, non-protobuf format.
    pub fn send_plain(&self, emsg: u32, body: &[u8]) -> Result<()> {
        self.send_plain_from(emsg, NO_JOB, body)
    }

    fn send_plain_from(&self, emsg: u32, source_job: u64, body: &[u8]) -> Result<()> {
        self.check_open()?;
        tracing::debug!("-> {}", emsg::name(emsg));
        let session = self.inner.session_id.load(Ordering::Relaxed);
        self.inner
            .out
            .send(Outgoing::Frame(Packet::encode_plain_jobs(
                emsg,
                (NO_JOB, source_job),
                self.steam_id(),
                session,
                body,
            )))
            .map_err(|_| Error::Disconnected)
    }

    /// Send a message in Steam's older format and wait for the reply to its job, which
    /// comes in that format too (a [`Packet`] with `plain` set).
    pub async fn request_plain(&self, emsg: u32, body: &[u8]) -> Result<Packet> {
        let (id, mut rx, _guard) = self.start_job();
        self.send_plain_from(emsg, id, body)?;
        match tokio::time::timeout(DEFAULT_TIMEOUT, rx.recv()).await {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err(Error::Disconnected),
            Err(_) => Err(Error::Timeout),
        }
    }

    /// Send with a custom header (fields left at defaults are filled in).
    pub fn send_with(
        &self,
        emsg: u32,
        mut header: CMsgProtoBufHeader,
        body: &impl Message,
    ) -> Result<()> {
        let base = self.header();
        header.steamid = header.steamid.or(base.steamid);
        header.client_sessionid = header.client_sessionid.or(base.client_sessionid);
        self.check_open()?;
        tracing::debug!("-> {}", emsg::name(emsg));
        self.inner
            .out
            .send(Outgoing::Frame(Packet::encode(emsg, &header, body)))
            .map_err(|_| Error::Disconnected)
    }

    /// Wait until every message sent so far has been written to the socket
    /// (before exiting right after a send, e.g. `ClientLogOff`).
    pub async fn flush(&self) -> Result<()> {
        self.check_open()?;
        let (done, written) = tokio::sync::oneshot::channel();
        self.inner
            .out
            .send(Outgoing::Flush(done))
            .map_err(|_| Error::Disconnected)?;
        written.await.map_err(|_| Error::Disconnected)
    }

    fn check_open(&self) -> Result<()> {
        if self.inner.closed.load(Ordering::SeqCst) {
            Err(Error::Disconnected)
        } else {
            Ok(())
        }
    }

    fn start_job(&self) -> (u64, mpsc::UnboundedReceiver<Packet>, JobGuard) {
        let id = self.inner.next_job.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        self.inner.jobs.lock().unwrap().insert(id, tx);
        (
            id,
            rx,
            JobGuard {
                inner: self.inner.clone(),
                id,
            },
        )
    }

    /// Send a message and wait for the reply that targets its job id.
    pub async fn request(&self, emsg: u32, body: &impl Message) -> Result<Packet> {
        self.request_with(emsg, CMsgProtoBufHeader::default(), body)
            .await
    }

    pub async fn request_with(
        &self,
        emsg: u32,
        mut header: CMsgProtoBufHeader,
        body: &impl Message,
    ) -> Result<Packet> {
        let (id, mut rx, _guard) = self.start_job();
        header.jobid_source = Some(id);
        self.send_with(emsg, header, body)?;
        match tokio::time::timeout(DEFAULT_TIMEOUT, rx.recv()).await {
            Ok(Some(p)) => Ok(p),
            Ok(None) => Err(Error::Disconnected),
            Err(_) => Err(Error::Timeout),
        }
    }

    /// Like [`request`](Self::request), but collects replies until `done` says
    /// the last one arrived (PICS sends large answers in several parts).
    pub async fn request_many(
        &self,
        emsg: u32,
        body: &impl Message,
        done: impl Fn(&Packet) -> bool,
    ) -> Result<Vec<Packet>> {
        let (id, mut rx, _guard) = self.start_job();
        let header = CMsgProtoBufHeader {
            jobid_source: Some(id),
            ..Default::default()
        };
        self.send_with(emsg, header, body)?;
        let mut out = Vec::new();
        loop {
            match tokio::time::timeout(DEFAULT_TIMEOUT, rx.recv()).await {
                Ok(Some(p)) => {
                    let finished = done(&p);
                    out.push(p);
                    if finished {
                        return Ok(out);
                    }
                }
                Ok(None) => return Err(Error::Disconnected),
                Err(_) => return Err(Error::Timeout),
            }
        }
    }

    /// Call a service method that has no reply (Steam's "notification"
    /// methods, e.g. `SteamNotification.MarkNotificationsRead#1`).
    pub fn notify_service<Req: Message>(&self, method: &str, req: &Req) -> Result<()> {
        let header = CMsgProtoBufHeader {
            target_job_name: Some(method.to_string()),
            ..Default::default()
        };
        self.send_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, req)
    }

    /// Like [`call`](Self::call) but returns the raw reply, for methods that
    /// report errors in the body as well as the header.
    pub async fn call_packet<Req: Message>(&self, method: &str, req: &Req) -> Result<Packet> {
        let emsg = if self.is_logged_on() {
            emsg::SERVICE_METHOD_CALL_FROM_CLIENT
        } else {
            emsg::SERVICE_METHOD_CALL_FROM_CLIENT_NON_AUTHED
        };
        let header = CMsgProtoBufHeader {
            target_job_name: Some(method.to_string()),
            ..Default::default()
        };
        self.request_with(emsg, header, req).await
    }

    /// Call a "unified" service method, e.g. `Authentication.BeginAuthSessionViaCredentials#1`.
    pub async fn call<Req: Message, Resp: Message + Default>(
        &self,
        method: &str,
        req: &Req,
    ) -> Result<Resp> {
        let emsg = if self.is_logged_on() {
            emsg::SERVICE_METHOD_CALL_FROM_CLIENT
        } else {
            emsg::SERVICE_METHOD_CALL_FROM_CLIENT_NON_AUTHED
        };
        let header = CMsgProtoBufHeader {
            target_job_name: Some(method.to_string()),
            ..Default::default()
        };
        let reply = self.request_with(emsg, header, req).await?;
        reply.check()?.body()
    }
}

/// `host:port` of the HTTP proxy for the Steam connection, from
/// `STEAMCLI_PROXY` (`http://host:port`). Opt-in, so a system-wide
/// `HTTPS_PROXY` doesn't change how the app reaches Steam.
fn proxy() -> Option<String> {
    parse_proxy(&std::env::var("STEAMCLI_PROXY").ok()?)
}

/// `http://host:port[/…]` or `host:port` → `host:port`. SOCKS isn't supported.
fn parse_proxy(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let rest = raw.strip_prefix("http://").unwrap_or(raw);
    let host = rest.split('/').next().unwrap_or(rest);
    (!host.is_empty() && !rest.starts_with("socks")).then(|| host.to_string())
}

/// A TCP tunnel to `endpoint` through an HTTP proxy (`CONNECT`).
async fn tunnel(proxy: &str, endpoint: &str) -> Result<tokio::net::TcpStream> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut tcp = tokio::net::TcpStream::connect(proxy).await?;
    tcp.write_all(format!("CONNECT {endpoint} HTTP/1.1\r\nHost: {endpoint}\r\n\r\n").as_bytes())
        .await?;
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") {
        if tcp.read(&mut byte).await? == 0 || head.len() > 8192 {
            return Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionAborted,
                "proxy closed the connection",
            )));
        }
        head.push(byte[0]);
    }
    let status = String::from_utf8_lossy(&head);
    if !status
        .lines()
        .next()
        .is_some_and(|l| l.split_whitespace().nth(1) == Some("200"))
    {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionRefused,
            format!("proxy refused: {}", status.lines().next().unwrap_or("")),
        )));
    }
    Ok(tcp)
}

impl Inner {
    fn route(&self, p: Packet, events: &mpsc::UnboundedSender<Packet>) {
        tracing::debug!("<- {}", emsg::name(p.emsg));
        let target = p.header.jobid_target.unwrap_or(NO_JOB);
        if target != NO_JOB
            && let Some(tx) = self.jobs.lock().unwrap().get(&target)
        {
            let _ = tx.send(p);
            return;
        }
        // Older-format messages only matter as replies (`request_plain`).
        if p.plain {
            tracing::trace!("skipping non-protobuf message {}", emsg::name(p.emsg));
            return;
        }
        let _ = events.send(p);
    }
}

/// Removes a job from the routing table when the request finishes or is dropped.
struct JobGuard {
    inner: Arc<Inner>,
    id: u64,
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        self.inner.jobs.lock().unwrap().remove(&self.id);
    }
}

fn decode_ws_frame(data: &[u8]) -> Result<Vec<Packet>> {
    if data.len() > crate::packet::MAX_MULTI_UNZIPPED {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "websocket frame exceeds 64 MiB limit",
        )));
    }
    match Packet::decode(data)? {
        Some(p) if p.emsg == emsg::MULTI => p.unpack_multi(),
        Some(p) => Ok(vec![p]),
        None => Ok(Packet::decode_plain(data).into_iter().collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_setting() {
        assert_eq!(parse_proxy("http://proxy:3128"), Some("proxy:3128".into()));
        assert_eq!(parse_proxy(" proxy:3128/ "), Some("proxy:3128".into()));
        assert_eq!(parse_proxy("http://p:8080/path"), Some("p:8080".into()));
        assert_eq!(parse_proxy("socks5://p:1080"), None);
        assert_eq!(parse_proxy("   "), None);
    }

    /// A fake HTTP proxy that answers one CONNECT with `status_line`.
    async fn fake_proxy(status_line: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let task = tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 1024];
            let n = tcp.read(&mut buf).await.unwrap();
            tcp.write_all(status_line.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (addr, task)
    }

    #[tokio::test]
    async fn tunnel_sends_connect_and_accepts_200() {
        let (addr, task) = fake_proxy("HTTP/1.1 200 Connection established\r\n\r\n").await;
        assert!(tunnel(&addr, "cm.example:443").await.is_ok());
        let request = task.await.unwrap();
        assert!(
            request.starts_with("CONNECT cm.example:443 HTTP/1.1\r\n"),
            "{request}"
        );
    }

    #[tokio::test]
    async fn tunnel_rejects_refusal_and_early_close() {
        let (addr, _task) = fake_proxy("HTTP/1.1 403 Forbidden\r\n\r\n").await;
        let err = tunnel(&addr, "cm.example:443").await.unwrap_err();
        assert!(err.to_string().contains("403"), "{err}");

        let (addr, _task) = fake_proxy("HTTP/1.1 200").await;
        assert!(tunnel(&addr, "cm.example:443").await.is_err());
    }

    #[test]
    fn closed_connection_refuses_to_send() {
        let c = Connection::closed();
        assert!(!c.is_logged_on());
        assert!(matches!(
            c.send(
                emsg::CLIENT_HEARTBEAT,
                &proto::CMsgClientHeartBeat::default()
            ),
            Err(Error::Disconnected)
        ));
        assert!(matches!(c.send_plain(1, &[]), Err(Error::Disconnected)));
    }

    #[test]
    fn rejects_oversized_ws_frame_before_decode() {
        let huge = vec![0u8; crate::packet::MAX_MULTI_UNZIPPED + 1];
        assert!(decode_ws_frame(&huge).is_err());
    }
}
