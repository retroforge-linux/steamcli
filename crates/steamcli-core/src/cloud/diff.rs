//! What a sync does with a file, from three versions of it: here, in the
//! Cloud, and as both were at the last sync. A side that still has the
//! last-synced version didn't change; the other side's change wins. When
//! both changed (differently), it's a conflict: only the player can say
//! which to keep. Without a last sync, nothing is deleted.

use serde::Serialize;

/// SHA-1 of a file's content, as Steam Cloud uses.
pub type Sha = [u8; 20];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// The same here and in the Cloud.
    InSync,
    Download,
    Upload,
    /// Deleted from the Cloud since the last sync: delete it here.
    DeleteLocal,
    /// Deleted here since the last sync: delete it from the Cloud.
    DeleteRemote,
    /// Changed on both sides.
    Conflict,
    /// Gone from both sides: only the sync record keeps it.
    Forget,
    /// It has no place on this computer (see the reason): left alone.
    Skip,
    /// `cloud delete`: taken out of the Cloud and off this computer.
    Delete,
}

/// Which side wins conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Prefer {
    Local,
    Remote,
}

/// Versions are compared as given (SHA-1s, raw or hex).
pub fn decide<V: PartialEq>(base: Option<&V>, local: Option<&V>, remote: Option<&V>) -> Action {
    if local == remote {
        return if local.is_some() {
            Action::InSync
        } else {
            Action::Forget
        };
    }
    match (local == base, remote == base) {
        // Only the Cloud changed.
        (true, false) if remote.is_some() => Action::Download,
        (true, false) => Action::DeleteLocal,
        // Only this side changed.
        (false, true) if local.is_some() => Action::Upload,
        (false, true) => Action::DeleteRemote,
        _ => Action::Conflict,
    }
}

/// A conflict settled once a side is preferred: the preferred side's
/// version goes to the other side. A deletion never wins a conflict:
/// when one side no longer has the file, the other side's copy is kept
/// (restored), whichever side is preferred.
pub fn settle(action: Action, local: bool, remote: bool, prefer: Option<Prefer>) -> Action {
    match (action, prefer, local, remote) {
        (Action::Conflict, None, _, _) => Action::Conflict,
        (Action::Conflict, Some(_), true, false) => Action::Upload,
        (Action::Conflict, Some(_), false, true) => Action::Download,
        (Action::Conflict, Some(Prefer::Local), _, _) => Action::Upload,
        (Action::Conflict, Some(Prefer::Remote), _, _) => Action::Download,
        _ => action,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Sha = [1; 20];
    const B: Sha = [2; 20];
    const C: Sha = [3; 20];

    fn d(base: Option<Sha>, local: Option<Sha>, remote: Option<Sha>) -> Action {
        decide(base.as_ref(), local.as_ref(), remote.as_ref())
    }

    #[test]
    fn one_side_changed() {
        assert_eq!(d(Some(A), Some(A), Some(B)), Action::Download);
        assert_eq!(d(Some(A), Some(B), Some(A)), Action::Upload);
        assert_eq!(d(Some(A), Some(A), None), Action::DeleteLocal);
        assert_eq!(d(Some(A), None, Some(A)), Action::DeleteRemote);
    }

    #[test]
    fn same_on_both_sides() {
        assert_eq!(d(Some(A), Some(A), Some(A)), Action::InSync);
        assert_eq!(d(None, Some(B), Some(B)), Action::InSync);
        assert_eq!(d(Some(A), Some(B), Some(B)), Action::InSync);
        assert_eq!(d(Some(A), None, None), Action::Forget);
    }

    #[test]
    fn first_sync_never_deletes() {
        assert_eq!(d(None, Some(A), None), Action::Upload);
        assert_eq!(d(None, None, Some(A)), Action::Download);
        assert_eq!(d(None, Some(A), Some(B)), Action::Conflict);
    }

    #[test]
    fn both_changed() {
        assert_eq!(d(Some(A), Some(B), Some(C)), Action::Conflict);
        assert_eq!(d(Some(A), None, Some(B)), Action::Conflict);
        assert_eq!(d(Some(A), Some(B), None), Action::Conflict);
    }

    #[test]
    fn conflicts_settled_by_preference() {
        let c = Action::Conflict;
        let local = Some(Prefer::Local);
        let remote = Some(Prefer::Remote);
        assert_eq!(settle(c, true, true, local), Action::Upload);
        assert_eq!(settle(c, true, true, remote), Action::Download);
        assert_eq!(settle(c, true, true, None), Action::Conflict);
        assert_eq!(settle(Action::Upload, true, true, remote), Action::Upload);
    }

    #[test]
    fn a_deletion_never_wins_a_conflict() {
        let c = Action::Conflict;
        for prefer in [Some(Prefer::Local), Some(Prefer::Remote)] {
            assert_eq!(settle(c, false, true, prefer), Action::Download);
            assert_eq!(settle(c, true, false, prefer), Action::Upload);
        }
    }
}
