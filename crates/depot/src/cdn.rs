//! Content servers (Steam's CDN). Servers are ranked by measured speed, and a
//! failing server is skipped automatically.

use crate::{Error, Result};
use std::sync::Mutex;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct Server {
    pub host: String,
    pub https: bool,
    /// Steam's reported load (lower is better).
    pub load: f32,
}

pub struct Cdn {
    http: reqwest::Client,
    /// Servers best-first; reordered as we learn which are fast.
    servers: Mutex<Vec<(Server, f64)>>,
}

impl Server {
    fn scheme(&self) -> &'static str {
        if self.https { "https" } else { "http" }
    }
}

fn is_local(host: &str) -> bool {
    let name = host.rsplit_once(':').map_or(host, |(h, _)| h);
    matches!(name, "127.0.0.1" | "localhost")
}

pub fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'))
}

impl Cdn {
    /// HTTPS servers only (others are dropped).
    pub fn new(servers: Vec<Server>) -> Result<Self> {
        Self::build(servers, false)
    }

    /// Also plain-http servers on this machine (127.0.0.1, localhost): for
    /// tests against a local fake CDN. Chunks are SHA-1 checked either way.
    pub fn with_local_http(servers: Vec<Server>) -> Result<Self> {
        Self::build(servers, true)
    }

    fn build(servers: Vec<Server>, local_http: bool) -> Result<Self> {
        ensure_crypto_provider();
        let builder = reqwest::Client::builder()
            .user_agent("Valve/Steam HTTP Client 1.0")
            .timeout(Duration::from_secs(60))
            .pool_max_idle_per_host(32)
            .https_only(!local_http)
            .http1_only();
        // Plain http is for a local fake CDN: never followed anywhere else.
        let builder = if local_http {
            builder.redirect(reqwest::redirect::Policy::none())
        } else {
            builder
        };
        let http = builder.build()?;
        let allowed =
            |s: &Server| valid_host(&s.host) && (s.https || (local_http && is_local(&s.host)));
        let mut s: Vec<(Server, f64)> = servers
            .into_iter()
            .filter(allowed)
            .map(|s| (s, 0.0))
            .collect();
        s.sort_by(|a, b| a.0.load.total_cmp(&b.0.load));
        Ok(Self {
            http,
            servers: Mutex::new(s),
        })
    }

    pub fn server_count(&self) -> usize {
        self.servers.lock().unwrap().len()
    }

    /// Measure each server with a tiny request and put the fastest first.
    /// (Steam just takes the directory's order; this is noticeably quicker.)
    pub async fn rank(&self) {
        let list: Vec<Server> = self
            .servers
            .lock()
            .unwrap()
            .iter()
            .map(|s| s.0.clone())
            .collect();
        // All at once: at most one timeout's wait.
        let probes = list.into_iter().take(8).map(|s| async move {
            let url = format!("{}://{}/", s.scheme(), s.host);
            let start = Instant::now();
            let ok = tokio::time::timeout(Duration::from_secs(3), self.http.head(&url).send())
                .await
                .is_ok();
            let ms = if ok {
                start.elapsed().as_secs_f64() * 1000.0
            } else {
                10_000.0
            };
            (s, ms)
        });
        let mut timed: Vec<(Server, f64)> = futures_util::future::join_all(probes).await;
        if !timed.is_empty() {
            timed.sort_by(|a, b| a.1.total_cmp(&b.1));
            tracing::info!(
                "fastest content server: {} ({:.0} ms)",
                timed[0].0.host,
                timed[0].1
            );
            let mut servers = self.servers.lock().unwrap();
            let rest: Vec<(Server, f64)> = servers
                .drain(..)
                .filter(|s| !timed.iter().any(|t| t.0.host == s.0.host))
                .collect();
            servers.extend(timed);
            servers.extend(rest);
        }
    }

    fn pick(&self, attempt: usize) -> Result<Server> {
        let servers = self.servers.lock().unwrap();
        if servers.is_empty() {
            return Err(Error::NoServers);
        }
        Ok(servers[attempt % servers.len().min(4)].0.clone())
    }

    fn demote(&self, host: &str) {
        let mut servers = self.servers.lock().unwrap();
        if let Some(i) = servers.iter().position(|s| s.0.host == host) {
            let s = servers.remove(i);
            servers.push(s);
        }
    }

    async fn get(&self, path: &str) -> Result<Vec<u8>> {
        let mut last = None;
        for attempt in 0..5 {
            let s = self.pick(attempt)?;
            let url = format!("{}://{}{}", s.scheme(), s.host, path);
            match self
                .http
                .get(&url)
                .send()
                .await
                .and_then(|r| r.error_for_status())
            {
                Ok(r) => match r.bytes().await {
                    Ok(b) => return Ok(b.to_vec()),
                    Err(e) => last = Some(e),
                },
                Err(e) => {
                    if e.status().map(|s| s.as_u16()) == Some(401)
                        || e.status().map(|s| s.as_u16()) == Some(403)
                    {
                        return Err(Error::Http(e));
                    }
                    last = Some(e);
                }
            }
            self.demote(&s.host);
            tokio::time::sleep(Duration::from_millis(250 * (attempt as u64 + 1))).await;
        }
        Err(last.map(Error::Http).unwrap_or(Error::NoServers))
    }

    pub async fn manifest(&self, depot: u32, gid: u64, request_code: u64) -> Result<Vec<u8>> {
        let path = if request_code > 0 {
            format!("/depot/{depot}/manifest/{gid}/5/{request_code}")
        } else {
            format!("/depot/{depot}/manifest/{gid}/5")
        };
        self.get(&path).await
    }

    pub async fn chunk(&self, depot: u32, sha: &[u8]) -> Result<Vec<u8>> {
        self.get(&format!("/depot/{depot}/chunk/{}", crate::chunk::hex(sha)))
            .await
    }
}

/// reqwest is built without a bundled crypto provider (see the workspace
/// Cargo.toml), so make ring the process default before building a client
/// (any HTTPS client: Steam Cloud's too).
#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange; aws-lc-rs would need a C/cmake \
              build for the static musl cross-builds, and Steam doesn't require PQ"
)]
pub fn ensure_crypto_provider() {
    // An error only means a provider is already installed, which is fine.
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_out_plaintext_http_servers() {
        let c = Cdn::new(vec![
            Server {
                host: "plain.example.com".into(),
                https: false,
                load: 0.0,
            },
            Server {
                host: "tls.example.com".into(),
                https: true,
                load: 50.0,
            },
        ])
        .unwrap();
        assert_eq!(c.server_count(), 1);
        assert_eq!(c.pick(0).unwrap().host, "tls.example.com");

        let only_http = Cdn::new(vec![Server {
            host: "plain.example.com".into(),
            https: false,
            load: 0.0,
        }])
        .unwrap();
        assert_eq!(only_http.server_count(), 0);
        assert!(matches!(only_http.pick(0), Err(Error::NoServers)));
    }

    #[test]
    fn local_http_only_for_this_machine() {
        let server = |host: &str| Server {
            host: host.into(),
            https: false,
            load: 0.0,
        };
        let c = Cdn::with_local_http(vec![
            server("127.0.0.1:8080"),
            server("localhost:1"),
            server("cdn.example.com"),
            server("127.0.0.1.evil.com"),
        ])
        .unwrap();
        assert_eq!(c.server_count(), 2);
        assert_eq!(c.pick(0).unwrap().scheme(), "http");
        assert_eq!(
            Cdn::new(vec![server("127.0.0.1:8080")])
                .unwrap()
                .server_count(),
            0
        );
    }
}
