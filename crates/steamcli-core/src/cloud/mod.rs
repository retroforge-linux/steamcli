//! Steam Cloud saves: what an app keeps in the Cloud, and a two-way sync
//! with this computer. `places` says where files go here, `local` touches
//! them, `diff` says what a sync does with each, `state` remembers the
//! last sync, `remote` talks to Steam.
//!
//! A save is only lost on the player's say: a sync with conflicts changes
//! nothing, a deletion never wins a conflict, a missing folder or the loss
//! of every file on one side is no deletion, and a file is checked again
//! right before it is overwritten.

mod delete;
mod diff;
mod local;
mod names;
mod places;
mod remote;
mod state;

pub use delete::{Selection, delete};
pub use diff::{Action, Prefer};
pub use places::HomeDirs;
pub use remote::Quota;

use crate::install::layout::io_error;
use crate::install::{AppState, Library};
use crate::library::{self, AppInfo, appinfo::CloudConfig};
use crate::{Error, Result, Session};
use depot::chunk::hex;
use local::{Found, Target};
use places::Places;
use remote::RemoteFile;
use serde::Serialize;
use state::{State, Synced};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::Duration;

const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
/// The sync record, in `userdata/<account>/<app>/`.
const STATE_FILE: &str = ".steamcli-cloud.json";

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Settles conflicts; without it, a sync with conflicts changes nothing.
    pub prefer: Option<Prefer>,
    /// Only say what a sync would do.
    pub dry_run: bool,
    /// Whose save locations: `linux`, or `windows` (Proton). Default: the
    /// installed version, else Linux when the game has one.
    pub os: Option<String>,
    /// A Wine or Proton prefix for Windows saves. Default: the game's
    /// Proton prefix in the library.
    pub prefix: Option<PathBuf>,
    /// Default: from the environment.
    pub home: Option<HomeDirs>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub app_id: u32,
    pub name: String,
    /// Whose save locations were used.
    pub os: String,
    pub files: Vec<FileReport>,
    /// Nothing was changed.
    pub dry_run: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota: Option<Quota>,
}

impl Report {
    pub fn count(&self, action: Action) -> usize {
        self.files.iter().filter(|f| f.action == action).count()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct FileReport {
    /// The Cloud name.
    pub name: String,
    pub action: Action,
    /// Where it is, or goes, here.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<Version>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote: Option<Version>,
    /// Why it's skipped, or why it's a conflict when that isn't plain.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Version {
    pub size: u64,
    /// Unix seconds.
    pub time: u64,
}

/// The app's Cloud files (and files here that would go there), with what
/// a sync would do. Changes nothing.
pub async fn list(
    session: &Session,
    library: &Library,
    app_id: u32,
    opts: &Options,
) -> Result<Report> {
    let ctx = Context::open(session, library, app_id, opts).await?;
    let (items, _) = ctx.plan().await?;
    let quota = remote::quota(session.connection(), app_id)
        .await
        .inspect_err(|e| {
            tracing::warn!(
                code = "cloud_quota_unavailable",
                "app {app_id}: no Cloud quota: {e}"
            );
        })
        .ok();
    Ok(ctx.report(items, true, quota))
}

/// Bring this computer and the Cloud level. With conflicts (and no
/// `prefer`), changes nothing: `Error::CloudConflict`.
pub async fn sync(
    session: &Session,
    library: &Library,
    app_id: u32,
    opts: &Options,
) -> Result<Report> {
    let _lock = library.lock(app_id)?;
    let ctx = Context::open(session, library, app_id, opts).await?;
    let (items, mut state) = ctx.plan().await?;
    if opts.dry_run {
        return Ok(ctx.report(items, true, None));
    }
    let conflicts = items
        .iter()
        .filter(|i| i.action == Action::Conflict)
        .count();
    if conflicts > 0 {
        return Err(Error::CloudConflict(conflicts));
    }
    let items = ctx.apply(items, &mut state).await?;
    Ok(ctx.report(items, false, None))
}

/// One file of a sync.
#[derive(Debug, Clone)]
struct Item {
    name: String,
    action: Action,
    target: Option<Target>,
    local: Option<Found>,
    remote: Option<RemoteFile>,
    reason: Option<String>,
}

impl Item {
    fn skip(name: String, target: Option<Target>, remote: Option<RemoteFile>, why: String) -> Item {
        Item {
            name,
            action: Action::Skip,
            target,
            local: None,
            remote,
            reason: Some(why),
        }
    }

    fn with(self, action: Action, why: &str) -> Item {
        Item {
            action,
            reason: Some(why.to_string()),
            ..self
        }
    }
}

struct Context<'a> {
    session: &'a Session,
    app: AppInfo,
    cloud: CloudConfig,
    places: Places,
    state_path: PathBuf,
    prefer: Option<Prefer>,
}

impl<'a> Context<'a> {
    async fn open(
        session: &'a Session,
        library: &Library,
        app_id: u32,
        opts: &Options,
    ) -> Result<Context<'a>> {
        let app = library::app_info(session, app_id)
            .await?
            .ok_or(Error::UnknownApp(app_id))?;
        let cloud = app.cloud.clone().ok_or(Error::NoCloud(app_id))?;
        let installed = library.app_state(app_id)?;
        let account = session.steam_id & 0xffff_ffff;
        let user_dir = library
            .root()
            .join("userdata")
            .join(account.to_string())
            .join(app_id.to_string());
        let places = Places {
            os: pick_os(opts.os.as_deref(), installed.as_ref(), &app)?,
            install_dir: installed
                .map(|s| library.app_dir(&s.install_dir))
                .transpose()?,
            api_dir: user_dir.join("remote"),
            home: opts.home.clone().map_or_else(HomeDirs::from_env, Ok)?,
            windows_user: windows_user(library, app_id, opts.prefix.as_deref())?,
            overrides: cloud.root_overrides.clone(),
            steam_id: session.steam_id,
        };
        Ok(Context {
            session,
            app,
            cloud,
            places,
            state_path: user_dir.join(STATE_FILE),
            prefer: opts.prefer,
        })
    }

    /// Every file in the Cloud, in the last sync or here, and what to do.
    async fn plan(&self) -> Result<(Vec<Item>, State)> {
        let listing = remote::listing(self.session.connection(), self.app.app_id).await?;
        let mut state = state::load(&self.state_path);
        for forgotten in &listing.forgotten {
            state.files.remove(forgotten);
        }
        let left_alone: BTreeSet<&str> = listing
            .forgotten
            .iter()
            .map(String::as_str)
            .chain(listing.unreadable.iter().map(|(n, _)| n.as_str()))
            .collect();
        let remote: BTreeMap<&str, &RemoteFile> =
            listing.files.iter().map(|f| (f.name.as_str(), f)).collect();
        let mut names: BTreeSet<String> = remote.keys().map(|n| n.to_string()).collect();
        names.extend(state.files.keys().cloned());
        names.extend(self.places.scan(&self.cloud.save_files));
        let planned = names
            .into_iter()
            .filter(|n| !left_alone.contains(n.as_str()))
            .filter_map(|n| {
                let r = remote.get(n.as_str()).copied();
                self.item(n, r, &state)
            });
        let unreadable = listing.unreadable.iter().map(|(name, why)| {
            Item::skip(name.clone(), None, None, format!("in the Cloud, but {why}"))
        });
        let mut items =
            guard_mass_deletion(guard_shared_paths(planned.chain(unreadable).collect()));
        if listing.incomplete {
            items = hold_local_deletions(items);
        }
        Ok((self.settle(items), state))
    }

    /// Conflicts settled for `--prefer`; a settled item drops the reason
    /// it was a conflict.
    fn settle(&self, items: Vec<Item>) -> Vec<Item> {
        items
            .into_iter()
            .map(|i| {
                let action =
                    diff::settle(i.action, i.local.is_some(), i.remote.is_some(), self.prefer);
                let reason = if action == i.action { i.reason } else { None };
                Item {
                    action,
                    reason,
                    ..i
                }
            })
            .collect()
    }

    /// One file: where it goes here, both versions, what to do.
    fn item(&self, name: String, remote: Option<&RemoteFile>, state: &State) -> Option<Item> {
        let target = match self.places.target(&name) {
            Ok(t) => t,
            // Only worth reporting for a file in the Cloud.
            Err(why) => return remote.map(|r| Item::skip(name, None, Some(r.clone()), why)),
        };
        let local = match target.version() {
            Ok(v) => v,
            Err(e) => {
                return Some(Item::skip(
                    name,
                    Some(target),
                    remote.cloned(),
                    e.to_string(),
                ));
            }
        };
        // Without its folder, a missing file isn't a deletion.
        let base = if local.is_none() && !target.folder_exists() {
            None
        } else {
            state.base(&name, Some(&target.path()))
        };
        let remote_sha = remote.map(|r| hex(&r.sha));
        let local_sha = local.as_ref().map(|l| &l.sha);
        Some(Item {
            action: diff::decide(base.as_ref(), local_sha, remote_sha.as_ref()),
            name,
            target: Some(target),
            local,
            remote: remote.cloned(),
            reason: None,
        })
    }

    /// Do the plan; returns it as done. The record is saved even when
    /// something fails, so what was done isn't taken for a change.
    async fn apply(&self, items: Vec<Item>, state: &mut State) -> Result<Vec<Item>> {
        let done = self.apply_items(items, state).await;
        let saved = state::save(&self.state_path, state);
        let items = done?;
        saved?;
        Ok(items)
    }

    async fn apply_items(&self, items: Vec<Item>, state: &mut State) -> Result<Vec<Item>> {
        let http = http_client()?;
        let mut done = Vec::with_capacity(items.len());
        for item in items {
            done.push(self.apply_here(&http, item, state).await?);
        }
        self.push(&http, &done, state).await?;
        Ok(done)
    }

    /// What the sync changes here, recorded as it goes. A file that can't
    /// be brought here (damaged, too big, unwritable) is skipped, with the
    /// reason; the others go on.
    async fn apply_here(
        &self,
        http: &reqwest::Client,
        item: Item,
        state: &mut State,
    ) -> Result<Item> {
        let Some(target) = item.target.clone() else {
            return Ok(item);
        };
        match self.change_here(http, &item, &target, state).await {
            Ok(true) => Ok(item),
            Ok(false) => {
                Ok(item.with(Action::Conflict, "changed here during the sync; sync again"))
            }
            Err(e @ (Error::Cloud(_) | Error::Io { .. })) => {
                Ok(item.with(Action::Skip, &e.to_string()))
            }
            Err(e) => Err(e),
        }
    }

    /// `false`: the file here changed since the plan, and is left alone.
    async fn change_here(
        &self,
        http: &reqwest::Client,
        item: &Item,
        target: &Target,
        state: &mut State,
    ) -> Result<bool> {
        let path = target.path();
        match item.action {
            Action::Download => return self.download(http, item, target, state).await,
            Action::DeleteLocal => {
                if !unchanged(item, target)? {
                    return Ok(false);
                }
                target.remove().map_err(|e| io_error(&path, e))?;
                state.files.remove(&item.name);
            }
            Action::InSync => {
                if let Some(l) = &item.local {
                    record(state, &item.name, l.sha.clone(), &path);
                }
            }
            Action::Forget => {
                state.files.remove(&item.name);
            }
            _ => {}
        }
        Ok(true)
    }

    /// Checked before and after the transfer: the game may save meanwhile.
    async fn download(
        &self,
        http: &reqwest::Client,
        item: &Item,
        target: &Target,
        state: &mut State,
    ) -> Result<bool> {
        let Some(remote) = &item.remote else {
            return Ok(true);
        };
        if !unchanged(item, target)? {
            return Ok(false);
        }
        let conn = self.session.connection();
        let data = remote::download(conn, http, self.app.app_id, &item.name).await?;
        if !unchanged(item, target)? {
            return Ok(false);
        }
        let path = target.path();
        target
            .write(&data, remote.time)
            .map_err(|e| io_error(&path, e))?;
        record(state, &item.name, hex(&remote::sha1(&data)), &path);
        Ok(true)
    }

    /// Uploads and Cloud deletions, in one batch; recorded only once the
    /// batch is complete (Steam may drop an incomplete one).
    async fn push(&self, http: &reqwest::Client, items: &[Item], state: &mut State) -> Result<()> {
        let of = |a: Action| -> Vec<&Item> { items.iter().filter(|i| i.action == a).collect() };
        let (uploads, deletes) = (of(Action::Upload), of(Action::DeleteRemote));
        if uploads.is_empty() && deletes.is_empty() {
            return Ok(());
        }
        let names = |v: &[&Item]| -> Vec<String> { v.iter().map(|i| i.name.clone()).collect() };
        let (conn, app_id) = (self.session.connection(), self.app.app_id);
        let batch = remote::begin_batch(conn, app_id, &names(&uploads), &names(&deletes)).await?;
        let mut done = Vec::new();
        let pushed = self
            .push_batch(http, batch, (&uploads, &deletes), &mut done)
            .await;
        let completed = remote::complete_batch(conn, app_id, batch, pushed.is_ok()).await;
        if pushed.is_ok() && completed.is_ok() {
            for (name, synced) in done {
                match synced {
                    Some(s) => state.files.insert(name, s),
                    None => state.files.remove(&name),
                };
            }
        }
        pushed.and(completed)
    }

    async fn push_batch(
        &self,
        http: &reqwest::Client,
        batch: u64,
        (uploads, deletes): (&[&Item], &[&Item]),
        done: &mut Vec<(String, Option<Synced>)>,
    ) -> Result<()> {
        let (conn, app_id) = (self.session.connection(), self.app.app_id);
        for item in uploads {
            let Some(target) = &item.target else {
                continue;
            };
            let path = target.path();
            let data = target.read().map_err(|e| io_error(&path, e))?;
            let file = remote::Upload {
                name: &item.name,
                data: &data,
                time: item.local.as_ref().map_or(0, |l| l.time),
            };
            remote::upload(conn, http, app_id, batch, &file).await?;
            let sha = hex(&remote::sha1(&data));
            done.push((item.name.clone(), Some(Synced { sha, path })));
        }
        for item in deletes {
            remote::delete(conn, app_id, batch, &item.name).await?;
            done.push((item.name.clone(), None));
        }
        Ok(())
    }

    fn report(&self, items: Vec<Item>, dry_run: bool, quota: Option<Quota>) -> Report {
        let files = items
            .into_iter()
            .map(|i| FileReport {
                local: i.local.map(|l| Version {
                    size: l.size,
                    time: l.time,
                }),
                remote: i.remote.map(|r| Version {
                    size: r.size,
                    time: r.time,
                }),
                path: i.target.map(|t| t.path()),
                name: i.name,
                action: i.action,
                reason: i.reason,
            })
            .collect();
        Report {
            app_id: self.app.app_id,
            name: self.app.name.clone(),
            os: self.places.os.clone(),
            files,
            dry_run,
            quota,
        }
    }
}

/// Names that lead to the same file here (`a\b` and `a/b`, roots moved
/// to the same folder) can't both be synced: they're skipped.
fn guard_shared_paths(items: Vec<Item>) -> Vec<Item> {
    let mut seen: HashMap<PathBuf, usize> = HashMap::new();
    for t in items.iter().filter_map(|i| i.target.as_ref()) {
        *seen.entry(t.path()).or_default() += 1;
    }
    let shared = |i: &Item| i.target.as_ref().is_some_and(|t| seen[&t.path()] > 1);
    items
        .into_iter()
        .map(|i| {
            if shared(&i) && i.action != Action::Skip {
                i.with(Action::Skip, "several Cloud files lead to this file here")
            } else {
                i
            }
        })
        .collect()
}

/// Deletions sent to the Cloud when none of its files are left here (a
/// lost folder, a reinstall, a new prefix) look like an accident rather
/// than the player's doing, even for a game's only save; likewise the
/// other way. They become conflicts, which keep the files.
fn guard_mass_deletion(items: Vec<Item>) -> Vec<Item> {
    let wiped = |delete: Action, kept: fn(&Item) -> (bool, bool)| {
        let known = items.iter().filter(|i| i.action != Action::Skip);
        let any_delete = items.iter().any(|i| i.action == delete);
        // (on the side deleted from, on the side deleting)
        let survivors = known
            .map(kept)
            .filter(|(there, _)| *there)
            .any(|(_, here)| here);
        any_delete && !survivors
    };
    let cloud_wiped = wiped(Action::DeleteRemote, |i| {
        (i.remote.is_some(), i.local.is_some())
    });
    let here_wiped = wiped(Action::DeleteLocal, |i| {
        (i.local.is_some(), i.remote.is_some())
    });
    items
        .into_iter()
        .map(|i| match i.action {
            Action::DeleteRemote if cloud_wiped => i.with(
                Action::Conflict,
                "none of the Cloud's files are here any more",
            ),
            Action::DeleteLocal if here_wiped => i.with(
                Action::Conflict,
                "none of the files here are in the Cloud any more",
            ),
            _ => i,
        })
        .collect()
}

/// Steam's list left some files out (their names can't be told): a file
/// missing from it may still be in the Cloud, so nothing is deleted here.
fn hold_local_deletions(items: Vec<Item>) -> Vec<Item> {
    items
        .into_iter()
        .map(|i| match i.action {
            Action::DeleteLocal => i.with(Action::Skip, "Steam's file list is incomplete"),
            _ => i,
        })
        .collect()
}

/// The file here is still as planned.
fn unchanged(item: &Item, target: &Target) -> Result<bool> {
    let now = target.version().map_err(|e| io_error(&target.path(), e))?;
    Ok(now.map(|f| f.sha) == item.local.as_ref().map(|l| l.sha.clone()))
}

/// The version asked for, else the installed one, else Linux when the
/// game has one (Windows otherwise, for Proton).
fn pick_os(asked: Option<&str>, installed: Option<&AppState>, app: &AppInfo) -> Result<String> {
    let os = asked
        .map(str::to_string)
        .or_else(|| installed.map(|s| s.os.clone()))
        .unwrap_or_else(|| {
            let linux = app.os_list.iter().any(|o| o == "linux");
            if linux { "linux" } else { "windows" }.to_string()
        });
    match os.as_str() {
        "linux" | "windows" => Ok(os),
        other => Err(Error::Config(format!(
            "Cloud saves of the {other} version aren't supported; use --os linux or --os windows"
        ))),
    }
}

/// The Windows user folder of the prefix given, else of the game's Proton
/// prefix once it exists.
fn windows_user(library: &Library, app_id: u32, prefix: Option<&Path>) -> Result<Option<PathBuf>> {
    let Some(prefix) = prefix else {
        let user = library
            .steamapps()
            .join("compatdata")
            .join(app_id.to_string())
            .join("pfx/drive_c/users/steamuser");
        return Ok(user.is_dir().then_some(user));
    };
    let users = prefix.join("drive_c/users");
    let login = std::env::var("USER").unwrap_or_default();
    ["steamuser", login.as_str()]
        .into_iter()
        .filter(|u| !u.is_empty() && !u.contains(['/', '\\']) && *u != "..")
        .map(|u| users.join(u))
        .find(|p| p.is_dir())
        .map(Some)
        .ok_or_else(|| {
            Error::Config(format!(
                "{} has no drive_c/users/steamuser (or your user): not a Wine prefix?",
                prefix.display()
            ))
        })
}

fn record(state: &mut State, name: &str, sha: String, path: &Path) {
    let synced = Synced {
        sha,
        path: path.to_path_buf(),
    };
    state.files.insert(name.to_string(), synced);
}

/// For Steam's storage hosts: no redirects (Steam names the host).
fn http_client() -> Result<reqwest::Client> {
    depot::cdn::ensure_crypto_provider();
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| Error::Cloud(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(name: &str, action: Action, path: &str, local: bool, remote: bool) -> Item {
        Item {
            name: name.into(),
            action,
            target: Some(Target {
                base: "/b".into(),
                rel: path.into(),
            }),
            local: local.then(|| Found {
                sha: "aa".into(),
                size: 1,
                time: 1,
            }),
            remote: remote.then(|| RemoteFile {
                name: name.into(),
                sha: [1; 20],
                size: 1,
                time: 1,
            }),
            reason: None,
        }
    }

    fn actions(items: &[Item]) -> Vec<Action> {
        items.iter().map(|i| i.action).collect()
    }

    #[test]
    fn names_sharing_a_file_are_skipped() {
        let items = guard_shared_paths(vec![
            item("a/b", Action::Download, "a/b", false, true),
            item("a\\b", Action::Upload, "a/b", true, false),
            item("c", Action::Download, "c", false, true),
        ]);
        assert_eq!(
            actions(&items),
            [Action::Skip, Action::Skip, Action::Download]
        );
    }

    #[test]
    fn wiping_a_side_is_a_conflict() {
        // Nothing of the Cloud's left here: even one deletion is held.
        let one = vec![item("a", Action::DeleteRemote, "a", false, true)];
        assert_eq!(actions(&guard_mass_deletion(one)), [Action::Conflict]);
        // A file changed elsewhere and a new one here don't count.
        let cloud = vec![
            item("a", Action::DeleteRemote, "a", false, true),
            item("b", Action::DeleteRemote, "b", false, true),
            item("c", Action::Conflict, "c", false, true),
            item("d", Action::Upload, "d", true, false),
        ];
        assert_eq!(
            actions(&guard_mass_deletion(cloud)),
            [
                Action::Conflict,
                Action::Conflict,
                Action::Conflict,
                Action::Upload
            ]
        );
        let here = vec![
            item("a", Action::DeleteLocal, "a", true, false),
            item("b", Action::DeleteLocal, "b", true, false),
            item("c", Action::Skip, "c", true, true),
        ];
        assert_eq!(
            actions(&guard_mass_deletion(here)),
            [Action::Conflict, Action::Conflict, Action::Skip]
        );
        // Some of the Cloud's files stay here: an ordinary deletion.
        let some = vec![
            item("a", Action::DeleteRemote, "a", false, true),
            item("b", Action::InSync, "b", true, true),
            item("c", Action::DeleteLocal, "c", true, false),
        ];
        assert_eq!(
            actions(&guard_mass_deletion(some)),
            [Action::DeleteRemote, Action::InSync, Action::DeleteLocal]
        );
    }

    #[test]
    fn an_incomplete_list_deletes_nothing_here() {
        let items = hold_local_deletions(vec![
            item("a", Action::DeleteLocal, "a", true, false),
            item("b", Action::Download, "b", false, true),
        ]);
        assert_eq!(actions(&items), [Action::Skip, Action::Download]);
    }

    #[test]
    fn picks_the_version_played() {
        let app = |os: &[&str]| AppInfo {
            app_id: 1,
            name: "G".into(),
            kind: "game".into(),
            os_list: os.iter().map(|s| s.to_string()).collect(),
            parent: None,
            install_dir: "G".into(),
            depots: Vec::new(),
            branches: Vec::new(),
            cloud: None,
            launch: Vec::new(),
            deck_runtime: String::new(),
            frame_runtime: String::new(),
            frame_tso: String::new(),
            tool_mappings: Vec::new(),
            art: Default::default(),
            only_shared_depots: false,
            install_script_keys: false,
        };
        assert_eq!(
            pick_os(None, None, &app(&["windows", "linux"])).unwrap(),
            "linux"
        );
        assert_eq!(pick_os(None, None, &app(&["windows"])).unwrap(), "windows");
        assert_eq!(pick_os(None, None, &app(&[])).unwrap(), "windows");
        assert_eq!(
            pick_os(Some("windows"), None, &app(&["linux"])).unwrap(),
            "windows"
        );
        assert!(pick_os(Some("macos"), None, &app(&["macos"])).is_err());
    }

    #[test]
    fn prefixes_need_a_windows_user() {
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::new(tmp.path().join("lib"));
        assert_eq!(windows_user(&library, 7, None).unwrap(), None);
        let proton = tmp
            .path()
            .join("lib/steamapps/compatdata/7/pfx/drive_c/users/steamuser");
        std::fs::create_dir_all(&proton).unwrap();
        assert_eq!(windows_user(&library, 7, None).unwrap(), Some(proton));
        let wine = tmp.path().join("wine");
        assert!(windows_user(&library, 7, Some(&wine)).is_err());
        std::fs::create_dir_all(wine.join("drive_c/users/steamuser")).unwrap();
        assert!(windows_user(&library, 7, Some(&wine)).unwrap().is_some());
    }
}
