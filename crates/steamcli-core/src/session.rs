//! Connecting to a CM server and logging on with a saved refresh token.
//! Ported from SteamInRust's `client/src/session.rs`.

use crate::credentials::Credentials;
use crate::{Error, Result};
use net::connection::Events;
use net::{Connection, Packet, emsg, eresult};
use proto::*;
use std::path::Path;
use std::time::Duration;
use tokio::task::JoinHandle;

/// CM protocol version the client speaks.
pub const PROTOCOL_VERSION: u32 = 65580;
/// `EOSType` sent at logon. Steam serves Linux depots regardless; Windows 11
/// is what the salvaged client used and is known to work.
const OS_TYPE_WIN11: i32 = 20;
/// Servers to try, and how long each gets to answer.
const MAX_SERVERS: usize = 4;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for a reply such as `ClientLogonResponse`.
const WAIT_TIMEOUT: Duration = Duration::from_secs(30);
const HEARTBEAT_MIN_SECS: i32 = 5;
const HEARTBEAT_MAX_SECS: i32 = 60;

/// Where to find a CM server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Endpoint {
    /// Ask Steam's public directory (normal use), for servers near the
    /// cell (Steam's region for this computer) when one is known.
    Directory { cell_id: Option<u32> },
    /// A fixed WebSocket URL, from `STEAMCLI_CM_URL` (tests, debugging).
    Url(String),
}

impl Endpoint {
    /// `STEAMCLI_CM_URL`, else the directory (near `cell_id`).
    pub fn from_env(cell_id: Option<u32>) -> Self {
        match std::env::var("STEAMCLI_CM_URL") {
            Ok(url) if !url.trim().is_empty() => Self::Url(url.trim().to_string()),
            _ => Self::Directory { cell_id },
        }
    }
}

/// Where the cell from the last logon is kept, in the config folder.
const CELL_FILE: &str = "cell";

/// The cell Steam gave at the last logon, if any.
pub fn saved_cell(config_dir: &Path) -> Option<u32> {
    std::fs::read_to_string(config_dir.join(CELL_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|&cell| cell != 0)
}

/// Keep the cell Steam gave at logon, for the next connection.
pub fn save_cell(config_dir: &Path, cell_id: u32) -> Result<()> {
    let path = config_dir.join(CELL_FILE);
    let tmp = config_dir.join(format!("{CELL_FILE}.tmp"));
    std::fs::create_dir_all(config_dir)
        .and_then(|()| std::fs::write(&tmp, cell_id.to_string()))
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| crate::install::layout::io_error(&path, e))
}

/// Open a connection and say hello. Not logged on yet: good for the
/// `Authentication` service, then [`Session::logon`].
pub async fn connect(endpoint: &Endpoint) -> Result<(Connection, Events)> {
    let (conn, events) = match endpoint {
        Endpoint::Directory { cell_id } => {
            connect_any(&net::directory::websocket_servers(*cell_id).await?).await?
        }
        Endpoint::Url(url) => {
            check_url(url)?;
            tracing::warn!(
                code = "cm_url_override",
                "using the CM server from STEAMCLI_CM_URL: {url}"
            );
            Connection::connect_url(url).await?
        }
    };
    conn.send(
        emsg::CLIENT_HELLO,
        &CMsgClientHello {
            protocol_version: Some(PROTOCOL_VERSION),
        },
    )?;
    Ok((conn, events))
}

/// The saved token is sent at logon: allow plain `ws://` only to this
/// machine (tests), never across the network.
fn check_url(url: &str) -> Result<()> {
    if url.starts_with("wss://") {
        return Ok(());
    }
    let host = url
        .strip_prefix("ws://")
        .and_then(|rest| rest.split(['/', '?']).next())
        .map(|authority| authority.rsplit_once(':').map_or(authority, |(h, _)| h));
    match host {
        Some("127.0.0.1" | "localhost" | "[::1]") => Ok(()),
        _ => Err(Error::Config(format!(
            "STEAMCLI_CM_URL must be wss://…, or ws:// to localhost (got {url})"
        ))),
    }
}

/// The first of `servers` (best first) that accepts a connection.
async fn connect_any(servers: &[String]) -> Result<(Connection, Events)> {
    let mut last = net::Error::NoServers;
    for server in servers.iter().take(MAX_SERVERS) {
        match tokio::time::timeout(CONNECT_TIMEOUT, Connection::connect(server)).await {
            Ok(Ok(c)) => return Ok(c),
            Ok(Err(e)) => {
                tracing::warn!("{server}: {e}");
                last = e;
            }
            Err(_) => {
                tracing::warn!("{server}: no answer");
                last = net::Error::Timeout;
            }
        }
    }
    Err(last.into())
}

/// A logged-on session. Sends heartbeats until dropped or logged off.
pub struct Session {
    conn: Connection,
    events: Events,
    pub steam_id: u64,
    pub account_name: String,
    /// Steam's guess at our region; picks nearby content servers.
    pub cell_id: u32,
    /// The account's country (ISO 3166-1 alpha-2, e.g. "BE"): the logon's `user_country`, else the
    /// country of the IP it came from; empty when Steam names neither. The store answers for it.
    pub country: String,
    /// Our public IPv4 address as Steam saw the logon (host byte order; 0 when Steam sent none).
    /// Game auth tickets carry it.
    pub public_ip: u32,
    heartbeat: JoinHandle<()>,
    /// Messages worth keeping that arrived while logon waited for its answer.
    early: Vec<Packet>,
}

/// Unsolicited messages kept if they arrive before the logon response.
const KEEP_DURING_LOGON: &[u32] = &[emsg::CLIENT_LICENSE_LIST];

impl Session {
    /// `ClientLogon` with the saved refresh token on a connection from [`connect`].
    pub async fn logon(
        conn: Connection,
        mut events: Events,
        creds: &Credentials,
    ) -> Result<Session> {
        conn.set_session(creds.steam_id, 0);
        conn.send(emsg::CLIENT_LOGON, &logon_message(creds))?;
        let mut early = Vec::new();
        let reply = wait_keeping(&mut events, emsg::CLIENT_LOGON_RESPONSE, &mut early).await?;
        let resp: CMsgClientLogonResponse = reply.body()?;
        match resp.eresult() {
            eresult::OK => {}
            code @ (eresult::INVALID_PASSWORD | eresult::ACCESS_DENIED | eresult::EXPIRED) => {
                return Err(Error::LoginRejected(eresult::describe(code, "")));
            }
            code => return Err(net::Error::EResult(code, String::new()).into()),
        }
        let steam_id = reply
            .header
            .steamid
            .filter(|&s| s != 0)
            .unwrap_or(creds.steam_id);
        conn.set_session(steam_id, reply.header.client_sessionid());
        let heartbeat = spawn_heartbeat(conn.clone(), heartbeat_period(resp.heartbeat_seconds()));
        tracing::info!("logged on as {} ({steam_id})", creds.account_name);
        Ok(Session {
            conn,
            events,
            steam_id,
            account_name: creds.account_name.clone(),
            cell_id: resp.cell_id(),
            country: logon_country(&resp),
            public_ip: logon_public_ip(&resp),
            heartbeat,
            early,
        })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// The next unsolicited message of type `want` (skipping others).
    pub async fn wait_for(&mut self, want: u32) -> Result<Packet> {
        if let Some(i) = self.early.iter().position(|p| p.emsg == want) {
            return Ok(self.early.remove(i));
        }
        wait_keeping(&mut self.events, want, &mut Vec::new()).await
    }

    /// The next unsolicited message of any type, oldest first; `None` once the connection is
    /// gone. For a long-lived session that follows everything Steam sends (a running game).
    pub async fn next_message(&mut self) -> Option<Packet> {
        if !self.early.is_empty() {
            return Some(self.early.remove(0));
        }
        self.events.recv().await
    }

    /// Tell Steam we're leaving and wait until the message is on the wire
    /// (the process may exit right after), then stop heartbeats.
    pub async fn log_off(self) {
        let sent = self
            .conn
            .send(emsg::CLIENT_LOG_OFF, &CMsgClientLogOff::default());
        if let Err(e) = sent {
            tracing::debug!("log off: {e}");
            return;
        }
        if let Err(e) = self.conn.flush().await {
            tracing::debug!("log off: {e}");
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.heartbeat.abort();
    }
}

/// The account's country from a logon response: `user_country`, else `ip_country_code`, upper case.
fn logon_country(resp: &CMsgClientLogonResponse) -> String {
    [resp.user_country(), resp.ip_country_code()]
        .into_iter()
        .map(str::trim)
        .find(|c| !c.is_empty())
        .unwrap_or_default()
        .to_ascii_uppercase()
}

fn logon_public_ip(resp: &CMsgClientLogonResponse) -> u32 {
    match resp.public_ip.as_ref().and_then(|a| a.ip.as_ref()) {
        Some(c_msg_ip_address::Ip::V4(v4)) => *v4,
        _ => resp.deprecated_public_ip(),
    }
}

fn logon_message(creds: &Credentials) -> CMsgClientLogon {
    CMsgClientLogon {
        protocol_version: Some(PROTOCOL_VERSION),
        client_os_type: Some(OS_TYPE_WIN11 as u32),
        client_language: Some("english".into()),
        should_remember_password: Some(true),
        account_name: Some(creds.account_name.clone()),
        access_token: Some(creds.refresh_token.clone()),
        machine_name: Some(auth::Device::default().name),
        // Steam tells sessions on one account apart by this id: a second
        // logon with the same id replaces the first. Each run gets its own,
        // so steamcli never kicks out a running Steam client.
        obfuscated_private_ip: Some(CMsgIpAddress {
            ip: Some(c_msg_ip_address::Ip::V4(logon_id() ^ 0xBAAD_F00D)),
        }),
        ..Default::default()
    }
}

/// Waits for `want`, failing on `ClientLoggedOff`, disconnect or timeout.
/// Skipped messages listed in [`KEEP_DURING_LOGON`] go to `kept`.
async fn wait_keeping(events: &mut Events, want: u32, kept: &mut Vec<Packet>) -> Result<Packet> {
    let deadline = tokio::time::Instant::now() + WAIT_TIMEOUT;
    loop {
        let next = tokio::time::timeout_at(deadline, events.recv())
            .await
            .map_err(|_| net::Error::Timeout)?;
        match next {
            Some(p) if p.emsg == want => return Ok(p),
            Some(p) if p.emsg == emsg::CLIENT_LOGGED_OFF => {
                let off: CMsgClientLoggedOff = p.body()?;
                return Err(net::Error::EResult(off.eresult(), String::new()).into());
            }
            Some(p) if KEEP_DURING_LOGON.contains(&p.emsg) => kept.push(p),
            Some(_) => {}
            None => return Err(net::Error::Disconnected.into()),
        }
    }
}

fn heartbeat_period(seconds: i32) -> Duration {
    Duration::from_secs(seconds.clamp(HEARTBEAT_MIN_SECS, HEARTBEAT_MAX_SECS) as u64)
}

fn spawn_heartbeat(conn: Connection, period: Duration) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(period);
        tick.tick().await; // the first tick is immediate
        loop {
            tick.tick().await;
            if conn
                .send(emsg::CLIENT_HEARTBEAT, &CMsgClientHeartBeat::default())
                .is_err()
            {
                break;
            }
        }
    })
}

/// This run's logon id: stable for the process, different from any other
/// run or client on the same account.
fn logon_id() -> u32 {
    static ID: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mixed = (nanos as u64) ^ ((std::process::id() as u64) << 32);
        let mixed = mixed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        ((mixed >> 32) as u32).max(1)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn country_is_the_accounts_else_the_ips() {
        let resp = |user: Option<&str>, ip: Option<&str>| CMsgClientLogonResponse {
            user_country: user.map(String::from),
            ip_country_code: ip.map(String::from),
            ..Default::default()
        };
        assert_eq!(logon_country(&resp(Some("be"), Some("NL"))), "BE");
        assert_eq!(logon_country(&resp(Some(" "), Some("nl"))), "NL");
        assert_eq!(logon_country(&resp(None, None)), "");
    }

    #[test]
    fn custom_cm_url_must_be_tls_unless_local() {
        assert!(check_url("wss://cm.example:443/cmsocket/").is_ok());
        assert!(check_url("ws://127.0.0.1:1234/cmsocket/").is_ok());
        assert!(check_url("ws://localhost:1/x").is_ok());
        assert!(check_url("ws://[::1]:1/x").is_ok());
        assert!(check_url("ws://cm.example:80/cmsocket/").is_err());
        assert!(check_url("ws://127.0.0.1.evil.example/").is_err());
        assert!(check_url("http://127.0.0.1/").is_err());
    }

    #[test]
    fn heartbeat_period_is_clamped() {
        assert_eq!(heartbeat_period(0), Duration::from_secs(5));
        assert_eq!(heartbeat_period(9), Duration::from_secs(9));
        assert_eq!(heartbeat_period(3600), Duration::from_secs(60));
    }

    #[test]
    fn logon_id_is_stable_and_nonzero() {
        assert_ne!(logon_id(), 0);
        assert_eq!(logon_id(), logon_id());
    }

    #[test]
    fn endpoint_defaults_to_directory() {
        // STEAMCLI_CM_URL is never set in the test environment.
        if std::env::var_os("STEAMCLI_CM_URL").is_none() {
            assert_eq!(
                Endpoint::from_env(Some(7)),
                Endpoint::Directory { cell_id: Some(7) }
            );
        }
    }

    #[test]
    fn remembers_the_cell() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("config");
        assert_eq!(saved_cell(&dir), None);
        save_cell(&dir, 14).unwrap();
        assert_eq!(saved_cell(&dir), Some(14));
        std::fs::write(dir.join(CELL_FILE), "0").unwrap();
        assert_eq!(saved_cell(&dir), None);
    }

    #[tokio::test]
    async fn connect_any_reports_the_last_failure() {
        // Port 9 on localhost: nothing listens, so connecting fails fast.
        let err = connect_any(&["127.0.0.1:9".into()]).await.err().unwrap();
        assert!(
            matches!(
                err,
                Error::Net(net::Error::WebSocket(_) | net::Error::Io(_))
            ),
            "{err:?}"
        );
        let err = connect_any(&[]).await.err().unwrap();
        assert!(matches!(err, Error::Net(net::Error::NoServers)), "{err:?}");
    }
}
