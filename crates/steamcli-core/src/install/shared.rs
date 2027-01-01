//! Depots a game takes from other apps (`depotfromapp`), installed as Steam's client does.
//!
//! - A depot whose entry in the game's app info lists manifests is the game's own content: it
//!   goes into the game's folder and record (Assassin's Creed Mirage's Ubisoft Connect, depot
//!   1716751 of app 1716750).
//! - An entry without manifests takes the version of the app it comes from (as DepotDownloader's
//!   `GetSteam3DepotManifest` does).
//! - A shared install (`sharedinstall`) goes once into that app's own folder,
//!   `steamapps/common/<its installdir>`, and that app's own install record: the Steamworks Common
//!   Redistributables (228980) keep theirs in `Steamworks Shared/_CommonRedist/...`. Every game
//!   using one names it in its `SharedDepots` (depot -> app), and an uninstall removes it only
//!   when no other installed game does. That app's app info says `onlymountshareddepots`, so an
//!   update of it keeps to the depots installed (see [`super::pick`]).
//!
//! Keys are asked for with the game's app id (its license), then the other app's; manifest
//! request codes with the other app's (DepotDownloader's `containingAppId`). The shared app's
//! record goes into the game's library (Steam's client uses the library already holding it, else
//! its root's).

use super::acf::{self, AppState, InstalledDepot};
use super::content::{self, KeyError};
use super::layout::{AppLock, Library, io_error};
use super::pick::Picked;
use super::plan::Plan;
use crate::library::{self, AppInfo, appinfo::Depot};
use crate::{Error, Result, Session};
use net::Connection;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long an install waits for another steamcli working on the same shared app.
const LOCK_WAIT: Duration = Duration::from_secs(600);

/// The apps `app` takes a shared install or a manifest from: their app info, by id. One Steam
/// can't give is left out with a warning, and its depots with it.
pub(super) async fn owners(session: &Session, app: &AppInfo) -> HashMap<u32, AppInfo> {
    let mut ids: Vec<u32> = app
        .depots
        .iter()
        .filter(|d| d.shared_install || d.manifests.is_empty())
        .filter_map(|d| d.from_app)
        .filter(|&a| a != app.app_id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let mut out = HashMap::new();
    for id in ids {
        match library::app_info(session, id).await {
            Ok(Some(info)) => {
                out.insert(id, info);
            }
            Ok(None) => tracing::warn!(
                "app {}: Steam doesn't know app {id}, whose depots it uses: those are left out",
                app.app_id
            ),
            Err(e) => tracing::warn!(
                "app {}: no app info for app {id}, whose depots it uses ({e}): those are left out",
                app.app_id
            ),
        }
    }
    out
}

/// `app` with each borrowed depot whose entry lists no manifest given the manifests of the app
/// it comes from.
pub(super) fn with_owner_manifests(app: &AppInfo, owners: &HashMap<u32, AppInfo>) -> AppInfo {
    let mut app = app.clone();
    for d in app.depots.iter_mut().filter(|d| d.manifests.is_empty()) {
        let theirs = d
            .from_app
            .and_then(|a| owners.get(&a))
            .and_then(|o| o.depots.iter().find(|x| x.id == d.id));
        if let Some(theirs) = theirs {
            d.manifests = theirs.manifests.clone();
        }
    }
    app
}

/// The app id a depot's manifest request code is asked for with: the app it comes from, if any.
pub(super) fn code_app(game: u32, depot: &Depot) -> u32 {
    depot.from_app.unwrap_or(game)
}

/// A depot's key, with the game's license, else (a borrowed depot) the other app's.
pub(super) async fn key(
    conn: &Connection,
    game: u32,
    depot: &Depot,
) -> std::result::Result<Vec<u8>, KeyError> {
    match content::depot_key(conn, game, depot.id).await {
        Err(KeyError::NotIncluded) if depot.from_app.is_some_and(|a| a != game) => {
            content::depot_key(conn, depot.from_app.unwrap_or(game), depot.id).await
        }
        other => other,
    }
}

/// The folder of a shared app's installs, under `steamapps/common`.
fn folder(owner: &AppInfo) -> String {
    super::plan::folder_name(owner)
}

/// Wait for the shared app's lock: other games' installs take it too.
async fn lock_waiting(library: &Library, app_id: u32) -> Result<AppLock> {
    let until = Instant::now() + LOCK_WAIT;
    loop {
        match library.lock(app_id) {
            Err(Error::Busy(_)) if Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            other => return other,
        }
    }
}

/// What [`Prepared::run`] did.
#[derive(Debug, Default)]
pub(super) struct Done {
    /// Each shared depot of the game now installed, (depot, app), for its `SharedDepots`.
    pub depots: Vec<(u32, u32)>,
    /// Something was downloaded or written.
    pub changed: bool,
}

/// The shared depots an install needs, worked out with nothing written yet.
pub(super) struct Prepared<'a> {
    /// Already installed at the version wanted: (depot, app).
    there: Vec<(u32, u32)>,
    work: Vec<Work<'a>>,
}

/// The depots to install of one app, which stays locked until they are in.
struct Work<'a> {
    _lock: AppLock,
    owner: &'a AppInfo,
    existing: Option<AppState>,
    dir: PathBuf,
    cdn: Arc<depot::Cdn>,
    download: depot::Prepared,
}

/// Find out which of `plan.shared` need installing into the folder and record of the app they
/// come from; the ones already there at the version wanted stay as they are (all checked with
/// `verify`).
#[allow(clippy::too_many_arguments)]
pub(super) async fn prepare<'a>(
    session: &Session,
    library: &Library,
    game: &AppInfo,
    owners: &'a HashMap<u32, AppInfo>,
    plan: &Plan<'_>,
    verify: bool,
    cdn: &mut Option<Arc<depot::Cdn>>,
    progress: &depot::Progress,
) -> Result<Prepared<'a>> {
    let mut by_owner: BTreeMap<u32, Vec<&Picked>> = BTreeMap::new();
    for p in &plan.shared {
        if let Some(owner) = p.depot.from_app {
            by_owner.entry(owner).or_default().push(p);
        }
    }
    let mut out = Prepared {
        there: Vec::new(),
        work: Vec::new(),
    };
    for (owner_id, picks) in by_owner {
        let Some(owner) = owners.get(&owner_id) else {
            continue;
        };
        let lock = lock_waiting(library, owner_id).await?;
        let existing = library.app_state(owner_id)?;
        let installed = |depot: u32| {
            existing
                .as_ref()
                .and_then(|e| e.depots.iter().find(|d| d.depot == depot))
        };
        let finished = existing.as_ref().is_some_and(|e| e.complete);
        let todo: Vec<&Picked> = picks
            .iter()
            .copied()
            .filter(|p| {
                verify
                    || !finished
                    || installed(p.depot.id).is_none_or(|d| d.manifest != p.manifest.gid)
            })
            .collect();
        out.there.extend(
            picks
                .iter()
                .filter(|p| !todo.iter().any(|t| t.depot.id == p.depot.id))
                .map(|p| (p.depot.id, owner_id)),
        );
        if todo.is_empty() {
            continue;
        }
        let cdn = super::cdn_once(session, cdn).await?;
        let conn = session.connection();
        let mut jobs = Vec::new();
        for p in &todo {
            let (depot, gid) = (p.depot.id, p.manifest.gid);
            let key = match key(conn, game.app_id, p.depot).await {
                Ok(k) => k,
                Err(KeyError::NotIncluded) => {
                    tracing::info!(
                        "depot {depot} of app {owner_id}: not included in your license, skipped"
                    );
                    continue;
                }
                Err(KeyError::Other(e)) => return Err(e),
            };
            let code = content::request_code(conn, owner_id, depot, gid, "public").await;
            let manifest = content::manifest(&cdn, depot, gid, code, &key).await?;
            let old = installed(depot)
                .filter(|d| !verify && finished && d.manifest != gid)
                .and_then(|d| library.cached_manifest(depot, d.manifest));
            jobs.push(depot::DepotJob {
                depot,
                manifest,
                key,
                old,
            });
        }
        if jobs.is_empty() {
            continue;
        }
        let dir = library.app_dir(&folder(owner))?;
        let download = depot::prepare(&dir, jobs, progress)?;
        out.work.push(Work {
            _lock: lock,
            owner,
            existing,
            dir,
            cdn,
            download,
        });
    }
    Ok(out)
}

impl Prepared<'_> {
    /// Disk space they take, beyond what is used now.
    pub fn space_needed(&self) -> u64 {
        self.work.iter().map(|w| w.download.space_needed()).sum()
    }

    /// The apps locked until [`Prepared::run`] is done with them.
    pub fn owners(&self) -> impl Iterator<Item = u32> {
        self.work.iter().map(|w| w.owner.app_id)
    }

    /// Install them. `os`: the version of `game` they are for.
    pub async fn run(
        self,
        session: &Session,
        library: &Library,
        game: &AppInfo,
        os: &str,
        progress: &Arc<depot::Progress>,
    ) -> Result<Done> {
        let mut done = Done {
            depots: self.there,
            changed: !self.work.is_empty(),
        };
        for work in self.work {
            let owner = work.owner.app_id;
            let installed = work.run(session, library, game, os, progress).await?;
            done.depots.extend(installed.iter().map(|d| (*d, owner)));
        }
        done.depots.sort_unstable();
        Ok(done)
    }
}

impl Work<'_> {
    /// Install one app's depots: their ids.
    async fn run(
        self,
        session: &Session,
        library: &Library,
        game: &AppInfo,
        os: &str,
        progress: &Arc<depot::Progress>,
    ) -> Result<Vec<u32>> {
        let (owner, existing) = (self.owner, self.existing.as_ref());
        let before = existing.map_or_else(Vec::new, |e| e.depots.clone());
        let os = existing.map_or(os, |e| &e.os);
        let record = |depots: Vec<InstalledDepot>, complete: bool| {
            owner_record(owner, existing, depots, os, complete, library)
        };
        write(library, &record(before.clone(), false), session.steam_id)?;
        let manifests: Vec<depot::Manifest> = self.download.manifests().cloned().collect();
        tracing::info!(
            "app {}: {} shared depot(s) of app {} into {}",
            game.app_id,
            manifests.len(),
            owner.app_id,
            self.dir.display()
        );
        self.download
            .run(self.cdn, progress.clone())
            .await
            .map_err(super::download_error)?;
        // The game's own depots follow in the same progress: the download ended it as done,
        // which showed the game done at 100% and then its own download from the start.
        progress.set_phase(depot::Phase::Preparing);
        for m in &manifests {
            library.cache_manifest(m)?;
        }
        let mut depots: Vec<InstalledDepot> = before
            .iter()
            .filter(|d| !manifests.iter().any(|m| m.depot == d.depot))
            .cloned()
            .collect();
        for old in before.iter().filter(|d| {
            manifests
                .iter()
                .any(|m| m.depot == d.depot && m.gid != d.manifest)
        }) {
            library.forget_manifest(old.depot, old.manifest);
        }
        depots.extend(manifests.iter().map(|m| InstalledDepot {
            depot: m.depot,
            manifest: m.gid,
            size: m.original_size,
            dlc_app: None,
        }));
        depots.sort_by_key(|d| d.depot);
        write(library, &record(depots, true), session.steam_id)?;
        Ok(manifests.iter().map(|m| m.depot).collect())
    }
}

/// The shared app's own record, with `depots`: what every game put there.
fn owner_record(
    owner: &AppInfo,
    existing: Option<&AppState>,
    depots: Vec<InstalledDepot>,
    os: &str,
    complete: bool,
    library: &Library,
) -> AppState {
    let install_scripts = library.install_scripts(&depots);
    let build_id = owner
        .branches
        .iter()
        .find(|b| b.name == "public")
        .map_or(0, |b| b.build_id);
    AppState {
        app_id: owner.app_id,
        name: owner.name.clone(),
        install_dir: existing.map_or_else(|| folder(owner), |e| e.install_dir.clone()),
        build_id: if complete {
            build_id
        } else {
            existing.map_or(0, |e| e.build_id)
        },
        size_on_disk: depots.iter().map(|d| d.size).sum(),
        last_updated: super::now(),
        depots,
        branch: "public".into(),
        language: existing.map_or_else(|| "english".into(), |e| e.language.clone()),
        os: os.to_string(),
        complete,
        disabled_dlc: Vec::new(),
        shared_depots: Vec::new(),
        install_scripts,
    }
}

fn write(library: &Library, state: &AppState, owner: u64) -> Result<()> {
    let path = library.app_manifest(state.app_id);
    acf::write(&path, state, owner).map_err(|e| io_error(&path, e))
}

/// Apps whose `SharedDepots` name each depot, among the installed ones (but `except`).
fn users(library: &Library, except: u32) -> Result<HashMap<u32, Vec<u32>>> {
    let mut users: HashMap<u32, Vec<u32>> = HashMap::new();
    for app in library.installed()? {
        if app.app_id == except {
            continue;
        }
        for (depot, _) in &app.shared_depots {
            users.entry(*depot).or_default().push(app.app_id);
        }
    }
    Ok(users)
}

/// The installed games that use `app_id`'s depots (an app such as 228980), for an uninstall
/// of that app to refuse while they're there.
pub(super) fn used_by(library: &Library, app_id: u32) -> Result<Vec<u32>> {
    let mut games: Vec<u32> = library
        .installed()?
        .iter()
        .filter(|a| a.app_id != app_id && a.shared_depots.iter().any(|(_, o)| *o == app_id))
        .map(|a| a.app_id)
        .collect();
    games.sort_unstable();
    Ok(games)
}

/// After `game` was uninstalled: each of its shared depots that no other installed game uses
/// loses its files (by its kept manifest) and its entry in its app's record, which goes with
/// its last depot. What can't be removed stays, with a warning: an uninstall doesn't fail on it.
/// Returns the depots removed.
pub(super) fn release(library: &Library, game: &AppState) -> Vec<u32> {
    let users = match users(library, game.app_id) {
        Ok(u) => u,
        Err(e) => {
            tracing::warn!("shared depots of app {} kept: {e}", game.app_id);
            return Vec::new();
        }
    };
    let mut removed = Vec::new();
    for &(depot, owner) in &game.shared_depots {
        if let Some(others) = users.get(&depot) {
            tracing::info!("shared depot {depot} of app {owner} kept: apps {others:?} use it");
            continue;
        }
        match remove_one(library, depot, owner) {
            Ok(true) => removed.push(depot),
            Ok(false) => {}
            Err(e) => tracing::warn!("shared depot {depot} of app {owner} kept: {e}"),
        }
    }
    removed
}

/// Remove one shared depot; `false` when there was nothing to remove or it can't be known what.
fn remove_one(library: &Library, depot: u32, owner: u32) -> Result<bool> {
    let _lock = library.lock(owner)?;
    let Some(mut state) = library.app_state(owner)? else {
        return Ok(false);
    };
    let Some(entry) = state.depots.iter().find(|d| d.depot == depot).cloned() else {
        return Ok(false);
    };
    let Some(manifest) = library.cached_manifest(depot, entry.manifest) else {
        tracing::warn!(
            "shared depot {depot} of app {owner} kept: its file list (manifest {}) isn't here",
            entry.manifest
        );
        return Ok(false);
    };
    let dir = library.app_dir(&state.install_dir)?;
    let mut folders: HashSet<std::path::PathBuf> = HashSet::new();
    let mut failed = None;
    for f in &manifest.files {
        let Ok(path) = depot::install::resolve_inside_allow_link(&dir, &f.name) else {
            continue;
        };
        // Every folder on the way, under the app's folder.
        folders.extend(
            path.ancestors()
                .skip(usize::from(!f.directory))
                .take_while(|a| a.starts_with(&dir) && *a != dir)
                .map(std::path::Path::to_path_buf),
        );
        if f.directory {
            continue;
        }
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => failed = Some(io_error(&path, e)),
        }
    }
    // No session here: the record keeps the account it names.
    let owner_id = acf::last_owner(&library.app_manifest(owner));
    if let Some(e) = failed {
        // Some files are gone: not installed at its version any more, so an install fetches it again.
        if let Some(d) = state.depots.iter_mut().find(|d| d.depot == depot) {
            d.manifest = 0;
        }
        write(library, &state, owner_id)?;
        return Err(e);
    }
    // Emptied folders go, deepest first; others (other depots' files) stay.
    let mut folders: Vec<_> = folders.into_iter().collect();
    folders.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
    for f in folders {
        let _ = std::fs::remove_dir(f);
    }
    library.forget_manifest(depot, entry.manifest);
    state.depots.retain(|d| d.depot != depot);
    if state.depots.is_empty() {
        let path = library.app_manifest(owner);
        std::fs::remove_file(&path).map_err(|e| io_error(&path, e))?;
        let _ = std::fs::remove_dir(&dir);
    } else {
        state.size_on_disk = state.depots.iter().map(|d| d.size).sum();
        write(library, &state, owner_id)?;
    }
    tracing::info!("shared depot {depot} of app {owner} removed: no installed game uses it");
    Ok(true)
}
