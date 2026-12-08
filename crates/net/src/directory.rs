//! Finds CM servers through Steam's public directory API.

use crate::{Error, Result};
use serde::Deserialize;

const DIRECTORY: &str =
    "https://api.steampowered.com/ISteamDirectory/GetCMListForConnect/v1/?format=json";

/// Fallback servers if the directory itself is unreachable.
const FALLBACK: &[&str] = &[
    "ext1-fra2.steamserver.net:443",
    "ext2-ams1.steamserver.net:443",
];

#[derive(Deserialize)]
struct Envelope {
    response: Body,
}
#[derive(Deserialize)]
struct Body {
    #[serde(default)]
    serverlist: Vec<Server>,
}
#[derive(Deserialize)]
struct Server {
    endpoint: String,
    #[serde(rename = "type")]
    kind: String,
}

/// WebSocket CM endpoints (`host:port`), best first: near `cell_id`
/// (Steam's region for this computer, from an earlier logon), else near
/// this computer's address. Falls back to a few well-known servers when
/// the directory can't be reached.
pub async fn websocket_servers(cell_id: Option<u32>) -> Result<Vec<String>> {
    pick(fetch(&directory_url(cell_id)).await)
}

fn directory_url(cell_id: Option<u32>) -> String {
    match cell_id {
        Some(cell) => format!("{DIRECTORY}&cellid={cell}"),
        None => DIRECTORY.to_string(),
    }
}

async fn fetch(url: &str) -> Result<Vec<String>> {
    // Without a timeout a dead network can hang here for a long time.
    ensure_crypto_provider();
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(8))
        .build()?;
    let env: Envelope = http
        .get(url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    Ok(env
        .response
        .serverlist
        .into_iter()
        .filter(|s| s.kind == "websockets")
        .map(|s| s.endpoint)
        .collect())
}

fn pick(fetched: Result<Vec<String>>) -> Result<Vec<String>> {
    match fetched {
        Ok(list) if !list.is_empty() => Ok(list),
        Ok(_) => fallback(),
        Err(e) => {
            tracing::warn!(
                code = "cm_directory_unavailable",
                "CM directory unavailable ({e}), using fallback servers"
            );
            fallback()
        }
    }
}

fn fallback() -> Result<Vec<String>> {
    if FALLBACK.is_empty() {
        return Err(Error::NoServers);
    }
    Ok(FALLBACK.iter().map(|s| s.to_string()).collect())
}

/// rustls is built without a bundled crypto provider (see the workspace
/// Cargo.toml), so make ring the process default before any TLS client
/// (reqwest here, the CM WebSocket in `connection`) is built.
#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange; aws-lc-rs would need a C/cmake \
              build for the static musl cross-builds, and Steam doesn't require PQ"
)]
/// Install rustls's ring provider once; call before building an HTTP client.
pub fn ensure_crypto_provider() {
    // An error only means a provider is already installed, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_for_servers_near_the_cell() {
        assert!(directory_url(Some(14)).ends_with("?format=json&cellid=14"));
        assert!(!directory_url(None).contains("cellid"));
    }
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Serve one canned HTTP response on 127.0.0.1 and return its URL.
    async fn serve_once(status: &str, body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/dir", listener.local_addr().unwrap());
        let status = status.to_string();
        tokio::spawn(async move {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = tcp.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            tcp.write_all(resp.as_bytes()).await.unwrap();
        });
        url
    }

    #[tokio::test]
    async fn keeps_only_websocket_servers_in_order() {
        let url = serve_once(
            "200 OK",
            r#"{"response":{"serverlist":[
                {"endpoint":"a:443","type":"websockets"},
                {"endpoint":"b:27017","type":"netfilter"},
                {"endpoint":"c:443","type":"websockets"}]}}"#,
        )
        .await;
        assert_eq!(fetch(&url).await.unwrap(), vec!["a:443", "c:443"]);
    }

    #[tokio::test]
    async fn http_error_is_reported() {
        let url = serve_once("503 Service Unavailable", "{}").await;
        assert!(fetch(&url).await.is_err());
    }

    #[test]
    fn falls_back_when_directory_is_empty_or_down() {
        let fallback: Vec<String> = FALLBACK.iter().map(|s| s.to_string()).collect();
        assert_eq!(pick(Ok(vec![])).unwrap(), fallback);
        assert_eq!(pick(Err(Error::Timeout)).unwrap(), fallback);
        assert_eq!(pick(Ok(vec!["x:1".into()])).unwrap(), vec!["x:1"]);
    }
}
