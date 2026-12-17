//! Whether `update` would change an installed game, found from app info
//! alone: no manifest or chunk downloads, no writes, and no lock (a check
//! neither waits for an install nor holds one up).

use super::content::KeyError;
use super::{AppState, Library, Options, plan, shared};
use crate::library::{self, AppInfo};
use crate::{Error, Result, Session};
use serde::Serialize;
use std::collections::HashSet;

/// What an update of an installed game would do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdateCheck {
    pub app_id: u32,
    pub name: String,
    /// A depot needs another manifest (or is new to the install).
    pub update: bool,
    /// The installed branch, which the check is made against.
    pub branch: String,
    /// The installed build.
    pub build_id: u64,
    /// The branch's build in app info (0 when it isn't listed).
    pub latest_build_id: u64,
    /// What the update would download, from app info; `None` when Steam
    /// doesn't give the size of every depot to fetch.
    pub download_bytes: Option<u64>,
}

/// Check each installed app; one app's failure is its own result.
pub async fn check_updates(
    session: &Session,
    library: &Library,
    app_ids: &[u32],
    owned: &HashSet<u32>,
) -> Vec<(u32, Result<UpdateCheck>)> {
    let mut out = Vec::with_capacity(app_ids.len());
    for &id in app_ids {
        out.push((id, check_update(session, library, id, owned).await));
    }
    out
}

/// Check one installed app. `owned` is what the account owns, as for
/// [`super::install`].
pub async fn check_update(
    session: &Session,
    library: &Library,
    app_id: u32,
    owned: &HashSet<u32>,
) -> Result<UpdateCheck> {
    let state = library
        .app_state(app_id)?
        .ok_or(Error::NotInstalled(app_id))?;
    let app = library::app_info(session, app_id)
        .await?
        .ok_or(Error::UnknownApp(app_id))?;
    check_app(session, library, &app, &state, owned).await
}

/// [`check_update`], for an app whose info and install record are at hand. `library` holds the
/// records of the apps its shared depots come from.
pub async fn check_app(
    session: &Session,
    library: &Library,
    app: &AppInfo,
    state: &AppState,
    owned: &HashSet<u32>,
) -> Result<UpdateCheck> {
    let owners = shared::owners(session, app).await;
    let app = &shared::with_owner_manifests(app, &owners);
    // The installed version: OS, branch and language from the record.
    let plan = plan::plan(app, Some(state), owned, &Options::default())?;
    let conn = session.connection();
    let mut update = false;
    let mut download_bytes = Some(0u64);
    // Shared installs count when the game doesn't name them yet or their app's record has
    // another version.
    let shared_todo = plan.shared.iter().filter(|p| {
        let Some(owner) = p.depot.from_app else {
            return false;
        };
        let there = library
            .app_state(owner)
            .ok()
            .flatten()
            .and_then(|s| s.depots.iter().find(|d| d.depot == p.depot.id).cloned());
        !(there.is_some_and(|d| d.manifest == p.manifest.gid)
            && state.shared_depots.contains(&(p.depot.id, owner)))
    });
    for p in plan.todo.iter().chain(shared_todo) {
        // As the update does: a depot the license doesn't include is
        // skipped, so it is no update.
        match shared::key(conn, app.app_id, p.depot).await {
            Ok(_) => {}
            Err(KeyError::NotIncluded) => continue,
            Err(KeyError::Other(e)) => return Err(e),
        }
        update = true;
        download_bytes = match p.manifest.download {
            0 => None,
            n => download_bytes.map(|b| b + n),
        };
    }
    let latest_build_id = app
        .branches
        .iter()
        .find(|b| b.name == plan.branch)
        .map_or(0, |b| b.build_id);
    Ok(UpdateCheck {
        app_id: app.app_id,
        name: app.name.clone(),
        update,
        branch: plan.branch,
        build_id: state.build_id,
        latest_build_id,
        download_bytes,
    })
}
