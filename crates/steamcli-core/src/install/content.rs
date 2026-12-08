//! What an install asks the CM for: content servers, depot keys and
//! manifest request codes. Ported from SteamInRust's `download.rs`.

use crate::{Error, Result};
use net::{Connection, emsg, eresult};
use proto::{
    CContentServerDirectoryGetManifestRequestCodeRequest,
    CContentServerDirectoryGetManifestRequestCodeResponse,
    CContentServerDirectoryGetServersForSteamPipeRequest,
    CContentServerDirectoryGetServersForSteamPipeResponse, CMsgClientGetDepotDecryptionKey,
    CMsgClientGetDepotDecryptionKeyResponse,
};

/// Servers asked for; the fastest few are used.
const MAX_SERVERS: u32 = 20;
const DEPOT_KEY_LEN: usize = 32;

/// Content servers near `cell_id`: Valve's CDN and Steam caches, HTTPS
/// only, except plain http on this machine when `local_http` (tests).
pub async fn servers(conn: &Connection, cell_id: u32, local_http: bool) -> Result<depot::Cdn> {
    let r: CContentServerDirectoryGetServersForSteamPipeResponse = conn
        .call(
            "ContentServerDirectory.GetServersForSteamPipe#1",
            &CContentServerDirectoryGetServersForSteamPipeRequest {
                cell_id: Some(cell_id),
                max_servers: Some(MAX_SERVERS),
                ..Default::default()
            },
        )
        .await?;
    let servers: Vec<depot::Server> = r
        .servers
        .into_iter()
        .filter(|s| matches!(s.r#type(), "SteamCache" | "CDN"))
        .map(|s| depot::Server {
            host: if s.vhost().is_empty() {
                s.host()
            } else {
                s.vhost()
            }
            .to_string(),
            https: !s.https_support().is_empty() && !s.https_support().eq_ignore_ascii_case("none"),
            load: s.weighted_load(),
        })
        .collect();
    let cdn = if local_http {
        depot::Cdn::with_local_http(servers)?
    } else {
        depot::Cdn::new(servers)?
    };
    if cdn.server_count() == 0 {
        return Err(Error::NoContentServers);
    }
    tracing::info!("{} content servers for cell {cell_id}", cdn.server_count());
    cdn.rank().await;
    Ok(cdn)
}

/// Why a depot key wasn't given.
#[derive(Debug)]
pub enum KeyError {
    /// The license doesn't include this depot (optional content, a DLC not
    /// owned): skipped, like Steam does.
    NotIncluded,
    Other(Error),
}

pub async fn depot_key(
    conn: &Connection,
    app_id: u32,
    depot: u32,
) -> std::result::Result<Vec<u8>, KeyError> {
    let req = CMsgClientGetDepotDecryptionKey {
        depot_id: Some(depot),
        app_id: Some(app_id),
    };
    let reply = conn
        .request(emsg::CLIENT_GET_DEPOT_DECRYPTION_KEY, &req)
        .await
        .map_err(|e| KeyError::Other(e.into()))?;
    let r: CMsgClientGetDepotDecryptionKeyResponse =
        reply.body().map_err(|e| KeyError::Other(e.into()))?;
    match r.eresult() {
        eresult::OK if r.depot_encryption_key().len() == DEPOT_KEY_LEN => {
            Ok(r.depot_encryption_key().to_vec())
        }
        eresult::OK => Err(KeyError::Other(Error::Config(format!(
            "Steam sent a bad key for depot {depot}"
        )))),
        eresult::ACCESS_DENIED => Err(KeyError::NotIncluded),
        code => Err(KeyError::Other(
            net::Error::EResult(code, format!("depot {depot} key")).into(),
        )),
    }
}

/// The code the CDN wants for this manifest (0 if Steam gives none; older
/// manifests are served without one).
pub async fn request_code(
    conn: &Connection,
    app_id: u32,
    depot: u32,
    gid: u64,
    branch: &str,
) -> u64 {
    let req = CContentServerDirectoryGetManifestRequestCodeRequest {
        app_id: Some(app_id),
        depot_id: Some(depot),
        manifest_id: Some(gid),
        app_branch: Some(branch.to_string()),
        branch_password_hash: None,
    };
    match conn
        .call::<_, CContentServerDirectoryGetManifestRequestCodeResponse>(
            "ContentServerDirectory.GetManifestRequestCode#1",
            &req,
        )
        .await
    {
        Ok(r) => r.manifest_request_code(),
        Err(e) => {
            // Older manifests need none; for the others the download fails next.
            tracing::warn!(
                code = "no_manifest_request_code",
                "depot {depot}: Steam gave no manifest request code: {e}"
            );
            0
        }
    }
}

/// A depot version's manifest from the CDN, checked to be the one asked
/// for, with its file names decrypted.
pub async fn manifest(
    cdn: &depot::Cdn,
    depot: u32,
    gid: u64,
    code: u64,
    key: &[u8],
) -> Result<depot::Manifest> {
    let raw = cdn.manifest(depot, gid, code).await?;
    let mut manifest = depot::Manifest::from_cdn(&raw)?;
    check_version(&manifest, depot, gid)?;
    manifest.decrypt_names(key)?;
    Ok(manifest)
}

/// The manifest is of `depot` at version `gid`.
pub fn check_version(manifest: &depot::Manifest, depot: u32, gid: u64) -> Result<()> {
    if manifest.depot == depot && manifest.gid == gid {
        return Ok(());
    }
    Err(Error::Depot(depot::Error::Format(format!(
        "asked for manifest {gid} of depot {depot}, got {} of depot {}",
        manifest.gid, manifest.depot
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifests_must_be_the_version_asked_for() {
        let m = depot::Manifest {
            depot: 5,
            gid: 6,
            ..Default::default()
        };
        assert!(check_version(&m, 5, 6).is_ok());
        assert!(check_version(&m, 5, 7).is_err());
        assert!(check_version(&m, 4, 6).is_err());
    }
}
