//! `cloud delete`: Cloud files taken out of the Cloud and off this
//! computer, on the player's say. The one way to delete a game's last
//! save, which a sync never does (see the guards in `mod.rs`).

use super::{Action, Context, Item, Options, Report, remote, state};
use crate::install::Library;
use crate::{Error, Result, Session};
use state::State;

/// Which Cloud files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    All,
    /// Cloud names, as `cloud list` shows them.
    Names(Vec<String>),
}

/// Delete the chosen files, in the Cloud first, then here, once `confirm`
/// agrees to the list (a report with action `delete` for each; a reason
/// marks changes here that were never uploaded). `None` when it doesn't:
/// nothing is deleted.
pub async fn delete(
    session: &Session,
    library: &Library,
    app_id: u32,
    which: &Selection,
    opts: &Options,
    confirm: impl FnOnce(&Report) -> bool,
) -> Result<Option<Report>> {
    let _lock = library.lock(app_id)?;
    let ctx = Context::open(session, library, app_id, opts).await?;
    let (items, mut state) = ctx.plan().await?;
    let chosen = choose(items, which, &state)?;
    if chosen.is_empty() {
        return Ok(Some(ctx.report(chosen, false, None)));
    }
    if !confirm(&ctx.report(chosen.clone(), true, None)) {
        return Ok(None);
    }
    let chosen = chosen
        .into_iter()
        .map(|i| Item { reason: None, ..i })
        .collect();
    let done = ctx.delete(chosen, &mut state).await;
    let saved = state::save(&ctx.state_path, &state);
    let done = done?;
    saved?;
    Ok(Some(ctx.report(done, false, None)))
}

/// What `which` names among the files in the Cloud, and those synced
/// before and still here (left by a delete that stopped half way). An
/// unknown name is an error: nothing is deleted.
fn choose(items: Vec<Item>, which: &Selection, state: &State) -> Result<Vec<Item>> {
    let known =
        |i: &Item| i.remote.is_some() || (i.local.is_some() && state.files.contains_key(&i.name));
    let candidates = items.into_iter().filter(known);
    let chosen: Vec<Item> = match which {
        Selection::All => candidates.collect(),
        Selection::Names(names) => {
            let chosen: Vec<Item> = candidates.filter(|i| names.contains(&i.name)).collect();
            if let Some(missing) = names.iter().find(|n| !chosen.iter().any(|i| &i.name == *n)) {
                return Err(Error::Config(format!(
                    "{missing:?} isn't in Steam Cloud (see `steamcli cloud list`)"
                )));
            }
            chosen
        }
    };
    Ok(chosen
        .into_iter()
        .map(|i| {
            let reason = unsynced(&i, state).then(|| UNSYNCED.to_string());
            Item {
                action: Action::Delete,
                reason,
                ..i
            }
        })
        .collect())
}

const UNSYNCED: &str = "changed here since the last sync, never uploaded";

/// The copy here isn't the one last synced.
fn unsynced(item: &Item, state: &State) -> bool {
    let Some(local) = &item.local else {
        return false;
    };
    let path = item.target.as_ref().map(super::local::Target::path);
    state.base(&item.name, path.as_deref()).as_ref() != Some(&local.sha)
}

impl Context<'_> {
    /// In one batch in the Cloud; only once it's complete, here.
    async fn delete(&self, items: Vec<Item>, state: &mut State) -> Result<Vec<Item>> {
        let names: Vec<String> = items
            .iter()
            .filter(|i| i.remote.is_some())
            .map(|i| i.name.clone())
            .collect();
        if !names.is_empty() {
            self.delete_in_cloud(&names).await?;
        }
        Ok(items.into_iter().map(|i| remove_here(i, state)).collect())
    }

    async fn delete_in_cloud(&self, names: &[String]) -> Result<()> {
        let (conn, app_id) = (self.session.connection(), self.app.app_id);
        let batch = remote::begin_batch(conn, app_id, &[], names).await?;
        let mut deleted = Ok(());
        for name in names {
            deleted = remote::delete(conn, app_id, batch, name).await;
            if deleted.is_err() {
                break;
            }
        }
        let completed = remote::complete_batch(conn, app_id, batch, deleted.is_ok()).await;
        deleted.and(completed)
    }
}

/// The copy here, and its record. A copy that can't go keeps its record:
/// `cloud delete` again finishes the job.
fn remove_here(item: Item, state: &mut State) -> Item {
    match item.target.as_ref().map(super::local::Target::remove) {
        Some(Err(e)) => {
            let why = format!("deleted from the Cloud, but not here ({e}): delete it again");
            item.with(Action::Delete, &why)
        }
        _ => {
            state.files.remove(&item.name);
            item
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cloud::remote::RemoteFile;

    fn item(name: &str, in_cloud: bool) -> Item {
        Item {
            name: name.into(),
            action: Action::InSync,
            target: None,
            local: None,
            remote: in_cloud.then(|| RemoteFile {
                name: name.into(),
                sha: [1; 20],
                size: 1,
                time: 1,
            }),
            reason: Some("old".into()),
        }
    }

    fn names(items: &[Item]) -> Vec<&str> {
        items.iter().map(|i| i.name.as_str()).collect()
    }

    #[test]
    fn chooses_files_in_the_cloud() {
        let items = || vec![item("a", true), item("b", true), item("here only", false)];
        let all = choose(items(), &Selection::All, &State::default()).unwrap();
        assert_eq!(names(&all), ["a", "b"]);
        assert!(
            all.iter()
                .all(|i| i.action == Action::Delete && i.reason.is_none())
        );
        let some = choose(
            items(),
            &Selection::Names(vec!["b".into()]),
            &State::default(),
        )
        .unwrap();
        assert_eq!(names(&some), ["b"]);
        let unknown = Selection::Names(vec!["b".into(), "here only".into()]);
        let e = choose(items(), &unknown, &State::default()).unwrap_err();
        assert!(
            e.to_string().contains("\"here only\" isn't in Steam Cloud"),
            "{e}"
        );
    }
}
