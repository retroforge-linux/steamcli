//! An in-process fake of Steam's CM WebSocket server, for tests.
//!
//! It speaks the same framing as the real thing over plain `ws://` on
//! 127.0.0.1. Tests script it with handlers:
//!
//! - [`FakeCm::on_method`] answers a unified service method
//!   (`Authentication.BeginAuthSessionViaQR#1`, …) with a typed reply or an
//!   EResult. Unscripted methods get `FAIL` (2) so a test fails fast instead
//!   of waiting out the client's 30 s timeout.
//! - [`FakeCm::on_emsg`] answers any other message with raw [`Reply`]s.
//!
//! Every message a client sends is recorded ([`FakeCm::received`],
//! [`FakeCm::wait_for`]), and [`FakeCm::push`] sends unsolicited messages.

use futures_util::{SinkExt, StreamExt};
use net::{Packet, emsg};
use prost::Message;
use proto::CMsgProtoBufHeader;
use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message as WsMessage;

/// EResult codes the fake uses itself.
const OK: i32 = 1;
const FAIL: i32 = 2;
const PROTO_MASK: u32 = 0x8000_0000;
const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

type Handler = Box<dyn FnMut(&Packet) -> Vec<Reply> + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    Emsg(u32),
    Method(String),
}

enum Outgoing {
    Frame(Vec<u8>),
    Close,
}

#[derive(Default)]
struct Shared {
    handlers: Mutex<Vec<(Route, Handler)>>,
    received: Mutex<Vec<Packet>>,
    clients: Mutex<Vec<mpsc::UnboundedSender<Outgoing>>>,
    notify: Notify,
}

/// One encoded server-to-client frame.
#[derive(Debug, Clone)]
pub struct Reply(Vec<u8>);

impl Reply {
    /// A protobuf message with a custom header.
    pub fn new(emsg: u32, header: CMsgProtoBufHeader, body: &impl Message) -> Self {
        Self(Packet::encode(emsg, &header, body))
    }

    /// An `OK` reply routed to the job that sent `req`.
    pub fn to_job(emsg: u32, req: &Packet, body: &impl Message) -> Self {
        Self::new(emsg, job_header(req, OK), body)
    }

    /// An error reply (empty body) routed to the job that sent `req`.
    pub fn error_to_job(emsg: u32, req: &Packet, eresult: i32) -> Self {
        Self::new(emsg, job_header(req, eresult), &())
    }

    /// A reply in Steam's older, non-protobuf format, routed to the job that sent `req`.
    pub fn plain_to_job(emsg: u32, req: &Packet, body: &[u8]) -> Self {
        let source = req.header.jobid_source.unwrap_or(proto::NO_JOB);
        Self(Packet::encode_plain_jobs(
            emsg,
            (source, proto::NO_JOB),
            req.header.steamid(),
            req.header.client_sessionid(),
            body,
        ))
    }

    /// Bytes sent as-is (for malformed-frame tests).
    pub fn raw(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Several replies bundled in one `CMsgMulti`, optionally gzipped.
    pub fn multi(parts: &[Reply], gzip: bool) -> Self {
        let mut body = Vec::new();
        for Reply(frame) in parts {
            body.extend_from_slice(&(frame.len() as u32).to_le_bytes());
            body.extend_from_slice(frame);
        }
        let size_unzipped = gzip.then_some(body.len() as u32);
        if gzip {
            let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            enc.write_all(&body).expect("in-memory gzip");
            body = enc.finish().expect("in-memory gzip");
        }
        let multi = proto::CMsgMulti {
            size_unzipped,
            message_body: Some(body),
        };
        Self::new(emsg::MULTI, CMsgProtoBufHeader::default(), &multi)
    }
}

fn job_header(req: &Packet, eresult: i32) -> CMsgProtoBufHeader {
    CMsgProtoBufHeader {
        jobid_target: req.header.jobid_source,
        eresult: Some(eresult),
        ..Default::default()
    }
}

/// A running fake CM. Stops accepting when dropped.
pub struct FakeCm {
    addr: std::net::SocketAddr,
    shared: Arc<Shared>,
    accept: JoinHandle<()>,
}

impl FakeCm {
    pub async fn start() -> FakeCm {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fake CM");
        let addr = listener.local_addr().expect("local addr");
        let shared = Arc::new(Shared::default());
        let accept_shared = shared.clone();
        let accept = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                tokio::spawn(serve(tcp, accept_shared.clone()));
            }
        });
        FakeCm {
            addr,
            shared,
            accept,
        }
    }

    /// `ws://127.0.0.1:PORT/cmsocket/`, for `Connection::connect_url`.
    pub fn url(&self) -> String {
        format!("ws://{}/cmsocket/", self.addr)
    }

    /// Answer messages of type `emsg`. Later handlers win over earlier ones.
    pub fn on_emsg(&self, emsg: u32, f: impl FnMut(&Packet) -> Vec<Reply> + Send + 'static) {
        self.add(Route::Emsg(emsg), Box::new(f));
    }

    /// Answer a unified service method: `Ok(resp)` replies `OK` with `resp`,
    /// `Err(eresult)` replies with that code and an empty body.
    pub fn on_method<Req, Resp>(
        &self,
        method: &str,
        mut f: impl FnMut(Req) -> Result<Resp, i32> + Send + 'static,
    ) where
        Req: Message + Default,
        Resp: Message,
    {
        self.add(
            Route::Method(method.to_string()),
            Box::new(move |p: &Packet| {
                let reply = match p.body::<Req>() {
                    Ok(req) => f(req),
                    Err(_) => Err(FAIL),
                };
                vec![match reply {
                    Ok(resp) => Reply::to_job(emsg::SERVICE_METHOD_RESPONSE, p, &resp),
                    Err(code) => Reply::error_to_job(emsg::SERVICE_METHOD_RESPONSE, p, code),
                }]
            }),
        );
    }

    fn add(&self, route: Route, handler: Handler) {
        self.shared.handlers.lock().unwrap().push((route, handler));
    }

    /// Send `reply` to every connected client.
    pub fn push(&self, reply: Reply) {
        for c in self.shared.clients.lock().unwrap().iter() {
            let _ = c.send(Outgoing::Frame(reply.0.clone()));
        }
    }

    /// Close every client socket (simulates Steam dropping the connection).
    pub fn disconnect_all(&self) {
        for c in self.shared.clients.lock().unwrap().drain(..) {
            let _ = c.send(Outgoing::Close);
        }
    }

    /// Every message received so far, in order.
    pub fn received(&self) -> Vec<Packet> {
        self.shared.received.lock().unwrap().clone()
    }

    /// How many calls of a service method were received.
    pub fn calls(&self, method: &str) -> usize {
        self.received()
            .iter()
            .filter(|p| p.header.target_job_name() == method)
            .count()
    }

    /// The first received message of type `emsg`, waiting up to 5 s for it.
    pub async fn wait_for(&self, emsg: u32) -> Packet {
        let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
        loop {
            // Created before checking, so a message arriving in between still wakes us.
            let notified = self.shared.notify.notified();
            if let Some(p) = self.received().into_iter().find(|p| p.emsg == emsg) {
                return p;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                panic!(
                    "fake CM: no {} received within {WAIT_TIMEOUT:?}",
                    emsg::name(emsg)
                );
            }
        }
    }
}

impl Drop for FakeCm {
    fn drop(&mut self) {
        self.accept.abort();
        self.disconnect_all();
    }
}

async fn serve(tcp: tokio::net::TcpStream, shared: Arc<Shared>) {
    let Ok(ws) = tokio_tungstenite::accept_async(tcp).await else {
        return;
    };
    let (mut sink, mut stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel();
    shared.clients.lock().unwrap().push(tx.clone());

    tokio::spawn(async move {
        while let Some(out) = rx.recv().await {
            let sent = match out {
                Outgoing::Frame(f) => sink.send(WsMessage::Binary(f.into())).await,
                Outgoing::Close => {
                    let _ = sink.close().await;
                    break;
                }
            };
            if sent.is_err() {
                break;
            }
        }
    });

    while let Some(Ok(msg)) = stream.next().await {
        let WsMessage::Binary(data) = msg else {
            continue;
        };
        let Some(packet) = decode(&data) else {
            continue;
        };
        for Reply(frame) in dispatch(&shared, &packet) {
            let _ = tx.send(Outgoing::Frame(frame));
        }
        shared.received.lock().unwrap().push(packet);
        shared.notify.notify_waiters();
    }
}

/// Protobuf messages, and the client's few legacy ones with their job ids and
/// body (anything else legacy-looking is recorded with what follows 36 bytes).
fn decode(data: &[u8]) -> Option<Packet> {
    match Packet::decode(data) {
        Ok(Some(p)) => Some(p),
        Ok(None) => Packet::decode_plain(data).or_else(|| {
            let raw = u32::from_le_bytes(data.get(0..4)?.try_into().ok()?);
            Some(Packet {
                emsg: raw & !PROTO_MASK,
                header: CMsgProtoBufHeader::default(),
                body: data.get(36..)?.to_vec(),
                plain: true,
            })
        }),
        Err(_) => None,
    }
}

fn dispatch(shared: &Shared, p: &Packet) -> Vec<Reply> {
    let method = p.header.target_job_name.clone();
    let mut handlers = shared.handlers.lock().unwrap();
    let found = handlers.iter_mut().rev().find(|(route, _)| match route {
        Route::Emsg(e) => *e == p.emsg,
        Route::Method(m) => method.as_deref() == Some(m),
    });
    match found {
        Some((_, h)) => h(p),
        None if method.is_some() => {
            vec![Reply::error_to_job(emsg::SERVICE_METHOD_RESPONSE, p, FAIL)]
        }
        None => Vec::new(),
    }
}
