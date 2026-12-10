//! The apps an account owns, and any app's details, from Steam's licenses
//! and product info (PICS).

pub mod appinfo;
pub mod art;
mod pics;

pub use appinfo::AppInfo;
pub use pics::app_info_text;

use crate::{Error, Result, Session};
use net::{emsg, eresult};
use proto::CMsgClientLicenseList;
use std::collections::HashSet;

/// App types listed by default; `ListFilter::all` lists every type (DLC,
/// tools, music, videos, configs, …).
const DEFAULT_KINDS: &[&str] = &["game", "application", "demo"];

/// One package the account owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct License {
    pub package_id: u32,
    pub access_token: u64,
}

/// What `owned_apps` returns.
#[derive(Debug, Clone, Copy, Default)]
pub struct ListFilter {
    /// Every app type, not only games, applications and demos.
    pub all: bool,
}

impl ListFilter {
    fn keeps(&self, app: &AppInfo) -> bool {
        self.all || DEFAULT_KINDS.contains(&app.kind.as_str())
    }
}

/// `ELicenseFlags::Expired`: a free weekend or other license that ended.
const LICENSE_EXPIRED: u32 = 0x08;

/// The account's current licenses (expired ones left out). Steam sends them
/// on its own right after logon.
pub async fn licenses(session: &mut Session) -> Result<Vec<License>> {
    let packet = session.wait_for(emsg::CLIENT_LICENSE_LIST).await?;
    let list: CMsgClientLicenseList = packet.body()?;
    if list.eresult() != eresult::OK {
        return Err(net::Error::EResult(list.eresult(), "license list".into()).into());
    }
    Ok(list
        .licenses
        .iter()
        .filter(|l| l.flags() & LICENSE_EXPIRED == 0)
        .map(|l| License {
            package_id: l.package_id(),
            access_token: l.access_token(),
        })
        .collect())
}

/// Every app id the licenses include (games, DLC, tools, …).
pub async fn owned_app_ids(session: &Session, licenses: &[License]) -> Result<HashSet<u32>> {
    let ids = pics::package_apps(session.connection(), licenses).await?;
    Ok(ids.into_iter().collect())
}

/// The apps in `licenses`, sorted by name (case-insensitive), then id.
pub async fn owned_apps(
    session: &Session,
    licenses: &[License],
    filter: ListFilter,
) -> Result<Vec<AppInfo>> {
    let conn = session.connection();
    let ids: Vec<u32> = pics::package_apps(conn, licenses)
        .await?
        .into_iter()
        .collect();
    tracing::info!("{} licenses, {} apps", licenses.len(), ids.len());
    let tokens = pics::app_tokens(conn, &ids).await?;
    let mut apps = pics::app_infos(conn, &ids, &tokens).await?.apps;
    apps.retain(|a| filter.keeps(a));
    art::add_store_art(conn, &session.country, &mut apps).await;
    apps.sort_by_cached_key(|a| (a.name.to_lowercase(), a.app_id));
    Ok(apps)
}

/// One app's details, owned or not (unowned apps show only public info).
/// `None` when Steam doesn't know the app.
pub async fn app_info(session: &Session, app_id: u32) -> Result<Option<AppInfo>> {
    let conn = session.connection();
    let tokens = pics::app_tokens(conn, &[app_id]).await?;
    let fetched = pics::app_infos(conn, &[app_id], &tokens).await?;
    if fetched.unreadable.contains(&app_id) {
        return Err(Error::AppInfoUnreadable(app_id));
    }
    let mut app: Vec<AppInfo> = fetched
        .apps
        .into_iter()
        .filter(|a| a.app_id == app_id)
        .take(1)
        .collect();
    art::add_store_art(conn, &session.country, &mut app).await;
    Ok(app.pop())
}
