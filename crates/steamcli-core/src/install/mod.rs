//! Installing, updating, verifying and removing games in a library.
//!
//! The transfer itself (chunk reuse, resume, verification) is the `depot`
//! crate's; this module decides what to fetch and keeps Steam's records.
//! While a transfer runs, the record says so (as Steam's does), so an
//! interrupted install is listed, resumed by the next update, and can be
//! uninstalled.

pub mod acf;
pub mod check;
pub mod content;
pub mod layout;
pub mod pick;
mod plan;
mod shared;
mod space;

pub use acf::{AppState, InstalledDepot};
pub use check::{UpdateCheck, check_update, check_updates};
pub use layout::Library;
pub use space::Space;

use crate::library::{self, AppInfo};
use crate::{Error, Result, Session};
use layout::io_error;
use pick::Picked;
use plan::Plan;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Chunk downloads in flight.
const CONCURRENCY: u32 = 16;

#[derive(Debug, Clone)]
pub struct Options {
    /// `linux`, `windows` or `macos`; default: the installed version, else
    /// Linux when there is one.
    pub os: Option<String>,
    /// Default: the installed branch, else `public`.
    pub branch: Option<String>,
    /// Default: the installed language, else `english`.
    pub language: Option<String>,
    /// Install owned DLC, also DLC bought since; false leaves the owned DLC
    /// out for good (recorded as Steam's `DisabledDLC`).
    pub dlc: bool,
    /// Check every file against the manifest and repair what's wrong.
    pub verify: bool,
    /// Refuse a download that would leave less than this many bytes free.
    pub keep_free: u64,
    /// With `os`: a version for another OS that is installed is removed
    /// first, once this one is known to fit in its place. Without this it's
    /// an error.
    pub replace: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            os: None,
            branch: None,
            language: None,
            dlc: true,
            verify: false,
            keep_free: 0,
            replace: false,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Outcome {
    pub app_id: u32,
    pub name: String,
    pub dir: PathBuf,
    pub os: String,
    pub branch: String,
    pub build_id: u64,
    /// Nothing needed downloading.
    pub up_to_date: bool,
    /// Files checked or written.
    pub files: usize,
    /// Files that were already right.
    pub unchanged_files: usize,
    pub removed_files: usize,
    pub downloaded_bytes: u64,
    pub reused_bytes: u64,
    /// Depots the account's license doesn't include (skipped).
    pub skipped_depots: Vec<u32>,
}

/// Install or update `app_id` (verify too with `opts.verify`). `owned` is
/// what the account owns (see [`library::owned_app_ids`]), for DLC. One that
/// doesn't fit on the disk is refused before anything is changed.
pub async fn install(
    session: &Session,
    library: &Library,
    app_id: u32,
    owned: &HashSet<u32>,
    opts: &Options,
    progress: Arc<depot::Progress>,
) -> Result<Outcome> {
    let app = library::app_info(session, app_id)
        .await?
        .ok_or(Error::UnknownApp(app_id))?;
    install_app(session, library, &app, owned, opts, progress).await
}

/// [`install`], for an app whose info is at hand.
pub async fn install_app(
    session: &Session,
    library: &Library,
    app: &AppInfo,
    owned: &HashSet<u32>,
    opts: &Options,
    progress: Arc<depot::Progress>,
) -> Result<Outcome> {
    let app_id = app.app_id;
    let _lock = library.lock(app_id)?;
    // Depots of other apps: their manifests, and where the shared ones go.
    let owners = shared::owners(session, app).await;
    let app = &shared::with_owner_manifests(app, &owners);
    let (existing, replaced) = match library.app_state(app_id)? {
        Some(old) if opts.replace && plan::is_other_os(&old, opts) => {
            (Some(plan::emptied(&old)), Some(old))
        }
        state => (state, None),
    };
    let plan = plan::plan(app, existing.as_ref(), owned, opts)?;
    let mut cdn = None;
    let mut job = Job {
        session,
        library,
        app,
        dir: library.app_dir(&plan.install_dir)?,
        plan: &plan,
        existing: existing.as_ref(),
        shared: Vec::new(),
    };
    // The game's own depots and the shared ones are worked out first, to be
    // refused together when they don't fit.
    let fetched = if plan.todo.is_empty() {
        Fetched::default()
    } else {
        let cdn = cdn_once(session, &mut cdn).await?;
        job.fetch(&cdn, opts.verify).await?
    };
    if let Some(old) = &replaced {
        job.replace(old, &fetched.jobs, &owners, opts, &mut cdn, &progress)
            .await?;
    }
    let Fetched {
        jobs,
        skipped,
        kept,
    } = fetched;
    let own = if jobs.is_empty() {
        None
    } else {
        Some(depot::prepare(&job.dir, jobs, &progress)?)
    };
    let shared = shared::prepare(
        session,
        library,
        app,
        &owners,
        &plan,
        opts.verify,
        &mut cdn,
        &progress,
    )
    .await?;
    let needed = own.as_ref().map_or(0, |p| p.space_needed()) + shared.space_needed();
    let ours: Vec<u32> = shared.owners().chain([app_id]).collect();
    if replaced.is_none() {
        space::check(library, &job.dir, needed, opts.keep_free, &ours)?;
    } // else it was, before the old version went
    let shared = shared
        .run(session, library, app, &plan.os, &progress)
        .await?;
    job.shared = shared.depots;
    if plan.todo.is_empty() {
        // Only shared depots, if any, came down: they leave the progress open for the game's.
        progress.set_phase(depot::Phase::Done);
        let mut out = job.settle(plan.keep.clone(), Vec::new())?;
        if shared.changed {
            out.up_to_date = false;
            out.downloaded_bytes = progress.downloaded.load(Ordering::Relaxed);
        }
        return Ok(out);
    }
    let (Some(own), Some(cdn)) = (own, cdn) else {
        progress.set_phase(depot::Phase::Done);
        return job.settle(kept, skipped);
    };
    job.transfer(cdn, own, kept, skipped, progress).await
}

/// [`cdn_for`] this session, looked up the first time it's needed.
async fn cdn_once(session: &Session, cdn: &mut Option<Arc<depot::Cdn>>) -> Result<Arc<depot::Cdn>> {
    if let Some(cdn) = cdn {
        return Ok(cdn.clone());
    }
    Ok(cdn.insert(cdn_for(session).await?).clone())
}

/// Content servers for this session. Plain-http ones only when talking to a local test CM.
async fn cdn_for(session: &Session) -> Result<Arc<depot::Cdn>> {
    let conn = session.connection();
    let local_http = conn.endpoint().starts_with("ws://");
    Ok(Arc::new(
        content::servers(conn, session.cell_id, local_http).await?,
    ))
}

/// One install, update or verify of an app.
struct Job<'a> {
    session: &'a Session,
    library: &'a Library,
    app: &'a AppInfo,
    dir: PathBuf,
    plan: &'a Plan<'a>,
    existing: Option<&'a AppState>,
    /// Other apps' depots the game uses from their folders: its `SharedDepots`.
    shared: Vec<(u32, u32)>,
}

/// The transfer jobs, and what had to be left out.
#[derive(Default)]
struct Fetched {
    jobs: Vec<depot::DepotJob>,
    /// Depots the license doesn't include.
    skipped: Vec<u32>,
    /// `plan.keep`, plus installed depots that were skipped this time.
    kept: Vec<InstalledDepot>,
}

impl Job<'_> {
    fn installed(&self, depot: u32) -> Option<&InstalledDepot> {
        self.existing?.depots.iter().find(|d| d.depot == depot)
    }

    /// Remove `old`, the version for another OS, once `jobs` are known to
    /// fit in its place. Until then nothing is changed.
    async fn replace(
        &self,
        old: &AppState,
        jobs: &[depot::DepotJob],
        owners: &HashMap<u32, AppInfo>,
        opts: &Options,
        cdn: &mut Option<Arc<depot::Cdn>>,
        progress: &depot::Progress,
    ) -> Result<()> {
        if jobs.is_empty() {
            return Err(self.no_content());
        }
        refuse_used(self.library, old)?;
        // Only for its size: worked out again once `old` is gone.
        let shared = shared::prepare(
            self.session,
            self.library,
            self.app,
            owners,
            self.plan,
            opts.verify,
            cdn,
            &depot::Progress::default(),
        )
        .await?;
        let needed = depot::space_from_scratch(&self.dir, jobs)
            .saturating_add(shared.space_needed())
            .saturating_sub(depot::space::used(&self.dir));
        let ours: Vec<u32> = shared.owners().chain([self.app.app_id]).collect();
        space::check(self.library, &self.dir, needed, opts.keep_free, &ours)?;
        drop(shared);
        if progress.stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        tracing::info!(
            "app {}: removing its {} version for the {} one",
            old.app_id,
            old.os,
            self.plan.os
        );
        remove_folder(self.library, old)?;
        self.write(&self.state(Vec::new(), false))?;
        forget_manifests(self.library, old);
        let still = |depot: u32| self.plan.shared.iter().any(|p| p.depot.id == depot);
        let mut gone = old.clone();
        gone.shared_depots.retain(|(depot, _)| !still(*depot));
        shared::release(self.library, &gone);
        Ok(())
    }

    fn no_content(&self) -> Error {
        Error::NoContent {
            app: self.app.name.clone(),
            os: self.plan.os.clone(),
        }
    }

    /// Nothing to download: keep the record in step with the version asked
    /// for (a branch with the same files, a new build id) and report.
    fn settle(&self, kept: Vec<InstalledDepot>, skipped: Vec<u32>) -> Result<Outcome> {
        let Some(existing) = self.existing.filter(|_| !kept.is_empty()) else {
            return Err(self.no_content());
        };
        let state = self.state(kept, true);
        let unchanged = |s: &AppState| AppState {
            last_updated: 0,
            ..s.clone()
        };
        if unchanged(existing) != unchanged(&state) {
            self.write(&state)?;
        }
        Ok(Outcome {
            up_to_date: true,
            skipped_depots: skipped,
            ..self.outcome(state.build_id)
        })
    }

    async fn fetch(&self, cdn: &depot::Cdn, verify: bool) -> Result<Fetched> {
        let mut out = Fetched {
            jobs: Vec::new(),
            skipped: Vec::new(),
            kept: self.plan.keep.clone(),
        };
        for p in &self.plan.todo {
            match self.depot_job(cdn, p, verify).await? {
                Some(job) => out.jobs.push(job),
                None => {
                    out.skipped.push(p.depot.id);
                    out.kept.extend(self.installed(p.depot.id).cloned());
                }
            }
        }
        Ok(out)
    }

    /// `None` when the license doesn't include the depot.
    async fn depot_job(
        &self,
        cdn: &depot::Cdn,
        p: &Picked<'_>,
        verify: bool,
    ) -> Result<Option<depot::DepotJob>> {
        let (app_id, depot, gid) = (self.app.app_id, p.depot.id, p.manifest.gid);
        let conn = self.session.connection();
        let key = match shared::key(conn, app_id, p.depot).await {
            Ok(k) => k,
            Err(content::KeyError::NotIncluded) => {
                tracing::info!("depot {depot}: not included in your license, skipped");
                return Ok(None);
            }
            Err(content::KeyError::Other(e)) => return Err(e),
        };
        let code_app = shared::code_app(app_id, p.depot);
        let code = content::request_code(conn, code_app, depot, gid, &self.plan.branch).await;
        let manifest = content::manifest(cdn, depot, gid, code, &key).await?;
        // The files on disk are trusted to match the old version only for
        // an update; a verify, or a version left unfinished, checks them all.
        let finished = self.existing.is_some_and(|e| e.complete);
        let old = self
            .installed(depot)
            .filter(|d| !verify && finished && d.manifest != gid)
            .and_then(|d| self.library.cached_manifest(depot, d.manifest));
        Ok(Some(depot::DepotJob {
            depot,
            manifest,
            key,
            old,
        }))
    }

    async fn transfer(
        &self,
        cdn: Arc<depot::Cdn>,
        prepared: depot::Prepared,
        kept: Vec<InstalledDepot>,
        skipped: Vec<u32>,
        progress: Arc<depot::Progress>,
    ) -> Result<Outcome> {
        if progress.stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        let before = self.existing.map_or_else(Vec::new, |e| e.depots.clone());
        self.write(&self.state(before, false))?;
        let manifests: Vec<depot::Manifest> = prepared.manifests().cloned().collect();
        // The caller may have chosen how many downloads run at once.
        let _ = progress.concurrency.compare_exchange(
            0,
            CONCURRENCY,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
        let report = prepared.run(cdn, progress).await.map_err(download_error)?;
        let state = self.finish(&manifests, kept)?;
        Ok(Outcome {
            files: report.files,
            unchanged_files: report.skipped,
            removed_files: report.removed,
            downloaded_bytes: report.downloaded_bytes,
            reused_bytes: report.reused_bytes,
            skipped_depots: skipped,
            ..self.outcome(state.build_id)
        })
    }

    /// Keep the new manifests (and drop the ones no longer installed), then
    /// record the app as installed.
    fn finish(&self, manifests: &[depot::Manifest], kept: Vec<InstalledDepot>) -> Result<AppState> {
        for m in manifests {
            self.library.cache_manifest(m)?;
        }
        let depots = installed_depots(self.app, kept, manifests);
        for old in self.existing.iter().flat_map(|e| &e.depots) {
            let still = |d: &InstalledDepot| d.depot == old.depot && d.manifest == old.manifest;
            if !depots.iter().any(still) {
                self.library.forget_manifest(old.depot, old.manifest);
            }
        }
        let state = self.state(depots, true);
        self.write(&state)?;
        Ok(state)
    }

    /// The record for these depots. An unfinished one keeps the old build.
    fn state(&self, depots: Vec<InstalledDepot>, complete: bool) -> AppState {
        let build_id = if complete {
            let branch = self
                .app
                .branches
                .iter()
                .find(|b| b.name == self.plan.branch);
            branch.map_or(0, |b| b.build_id)
        } else {
            self.existing.map_or(0, |e| e.build_id)
        };
        let install_scripts = self.library.install_scripts(&depots);
        AppState {
            app_id: self.app.app_id,
            name: self.app.name.clone(),
            install_dir: self.plan.install_dir.clone(),
            build_id,
            size_on_disk: depots.iter().map(|d| d.size).sum(),
            last_updated: now(),
            depots,
            branch: self.plan.branch.clone(),
            language: self.plan.language.clone(),
            os: self.plan.os.clone(),
            complete,
            disabled_dlc: self.plan.disabled_dlc.clone(),
            shared_depots: self.shared.clone(),
            install_scripts,
        }
    }

    fn write(&self, state: &AppState) -> Result<()> {
        let path = self.library.app_manifest(self.app.app_id);
        acf::write(&path, state, self.session.steam_id).map_err(|e| io_error(&path, e))
    }

    /// Nothing done yet.
    fn outcome(&self, build_id: u64) -> Outcome {
        Outcome {
            app_id: self.app.app_id,
            name: self.app.name.clone(),
            dir: self.dir.clone(),
            os: self.plan.os.clone(),
            branch: self.plan.branch.clone(),
            build_id,
            up_to_date: false,
            files: 0,
            unchanged_files: 0,
            removed_files: 0,
            downloaded_bytes: 0,
            reused_bytes: 0,
            skipped_depots: Vec::new(),
        }
    }
}

/// A download's error, as the install's.
fn download_error(e: depot::Error) -> Error {
    match e {
        depot::Error::Stopped => Error::Stopped,
        depot::Error::Cancelled => Error::Cancelled,
        e => Error::Depot(e),
    }
}

/// `kept`, with the depots of `manifests` at their new versions.
fn installed_depots(
    app: &AppInfo,
    kept: Vec<InstalledDepot>,
    manifests: &[depot::Manifest],
) -> Vec<InstalledDepot> {
    let dlc_of = |depot: u32| {
        app.depots
            .iter()
            .find(|d| d.id == depot)
            .and_then(|d| d.dlc_app)
    };
    let mut depots: Vec<InstalledDepot> = kept
        .into_iter()
        .filter(|k| !manifests.iter().any(|m| m.depot == k.depot))
        .chain(manifests.iter().map(|m| InstalledDepot {
            depot: m.depot,
            manifest: m.gid,
            size: m.original_size,
            dlc_app: dlc_of(m.depot),
        }))
        .collect();
    depots.sort_by_key(|d| d.depot);
    depots
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Remove an installed (or partly installed) app: its folder, install
/// record and cached manifests, and the shared depots (see [`shared`]) no
/// other installed game uses. A game folder that is a symlink loses the
/// link only. Returns what was installed.
pub fn uninstall(library: &Library, app_id: u32) -> Result<AppState> {
    let _lock = library.lock(app_id)?;
    let state = library
        .app_state(app_id)?
        .ok_or(Error::NotInstalled(app_id))?;
    refuse_used(library, &state)?;
    remove_folder(library, &state)?;
    let acf = library.app_manifest(app_id);
    std::fs::remove_file(&acf).map_err(|e| io_error(&acf, e))?;
    forget_manifests(library, &state);
    shared::release(library, &state);
    Ok(state)
}

/// The Steamworks redistributables and the like stay while games use them.
fn refuse_used(library: &Library, state: &AppState) -> Result<()> {
    let users = shared::used_by(library, state.app_id)?;
    if users.is_empty() {
        return Ok(());
    }
    Err(Error::Config(format!(
        "{} is used by installed games ({}); it goes when the last of them is uninstalled",
        state.name,
        users
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// The game's folder, or the link to it.
fn remove_folder(library: &Library, state: &AppState) -> Result<()> {
    let dir = library.app_entry(&state.install_dir)?;
    match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_symlink() => std::fs::remove_file(&dir),
        Ok(_) => std::fs::remove_dir_all(&dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
    .map_err(|e| io_error(&dir, e))
}

fn forget_manifests(library: &Library, state: &AppState) {
    for d in &state.depots {
        library.forget_manifest(d.depot, d.manifest);
    }
}
