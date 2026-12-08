//! `cloud list`, `cloud sync` and `cloud delete`.

use super::{Output, logon};
use crate::cli::{CloudArgs, CloudCommand, DeleteArgs, Side, SyncArgs};
use crate::format::{self, clean};
use std::fmt::Write as _;
use steamcli_core::cloud::{self, Action, FileReport, Options, Prefer, Report, Selection, Version};
use steamcli_core::install::Library;

pub async fn run(cmd: &CloudCommand, library: Library, out: Output) -> anyhow::Result<()> {
    if let CloudCommand::Delete(a) = cmd
        && !a.yes
    {
        super::can_ask(
            out.json,
            "add --yes to delete Cloud files without asking".into(),
        )?;
    }
    let session = logon().await?;
    let report = match cmd {
        CloudCommand::List(a) => cloud::list(&session, &library, a.app_id, &options(a))
            .await
            .map(Some),
        CloudCommand::Sync(a) => cloud::sync(&session, &library, a.target.app_id, &sync_options(a))
            .await
            .map(Some),
        CloudCommand::Delete(a) => delete(&session, &library, a).await,
    };
    session.log_off().await;
    let Some(report) = report? else {
        eprintln!("Nothing deleted.");
        return Ok(());
    };
    let text = match cmd {
        CloudCommand::List(_) => listing(&report),
        CloudCommand::Sync(_) => summary(&report),
        CloudCommand::Delete(_) => deleted(&report),
    };
    out.result(&report, &text)
}

async fn delete(
    session: &steamcli_core::Session,
    library: &Library,
    args: &DeleteArgs,
) -> steamcli_core::Result<Option<Report>> {
    let which = if args.all {
        Selection::All
    } else {
        Selection::Names(args.names.clone())
    };
    let opts = options(&args.target);
    // The prompt waits on the terminal: off the async workers.
    let confirm = |plan: &Report| args.yes || tokio::task::block_in_place(|| ask_delete(plan));
    cloud::delete(session, library, args.target.app_id, &which, &opts, confirm).await
}

/// The files, then the question. A failed read is a no.
fn ask_delete(plan: &Report) -> bool {
    for f in &plan.files {
        match &f.reason {
            Some(why) => eprintln!("  {}  ({})", clean(&f.name), clean(why)),
            None => eprintln!("  {}", clean(&f.name)),
        }
    }
    let question = format!(
        "Delete {} of {} from Steam Cloud and from this computer?",
        format::files(plan.files.len() as u64),
        clean(&plan.name)
    );
    super::ask(&question).unwrap_or(false)
}

fn deleted(r: &Report) -> String {
    let name = clean(&r.name);
    if r.files.is_empty() {
        return format!("{name}: nothing in Steam Cloud.");
    }
    let mut s = format!(
        "{name}: {} deleted from Steam Cloud and here.",
        format::files(r.files.len() as u64)
    );
    for f in r.files.iter().filter(|f| f.reason.is_some()) {
        let reason = f.reason.as_deref().unwrap_or_default();
        let _ = write!(s, "\n{}: {}", clean(&f.name), clean(reason));
    }
    s
}

fn options(args: &CloudArgs) -> Options {
    Options {
        os: args.os.clone(),
        prefix: args.prefix.clone(),
        ..Options::default()
    }
}

fn sync_options(args: &SyncArgs) -> Options {
    Options {
        prefer: args.prefer.map(|side| match side {
            Side::Local => Prefer::Local,
            Side::Remote => Prefer::Remote,
        }),
        dry_run: args.dry_run,
        ..options(&args.target)
    }
}

fn listing(r: &Report) -> String {
    let mut s = format!(
        "{} ({}): Steam Cloud, with the {} version's save locations",
        clean(&r.name),
        r.app_id,
        r.os
    );
    if let Some(q) = &r.quota {
        let _ = write!(
            s,
            "\n{}, {} of {} used",
            format::files(q.files),
            format::size(q.bytes),
            format::size(q.max_bytes)
        );
    }
    if r.files.is_empty() {
        s.push_str("\nNothing in Steam Cloud, and nothing here to send there.");
        return s;
    }
    let _ = write!(
        s,
        "\n\n{:<16}  {:>10}  {:<10}  FILE",
        "STATUS", "SIZE", "MODIFIED"
    );
    for f in &r.files {
        let _ = write!(s, "\n{}", row(f));
    }
    if r.count(Action::Conflict) > 0 {
        let _ = write!(
            s,
            "\n\nChanged on both sides: keep one with `steamcli cloud sync {} --prefer local` \
             (or `remote`).",
            r.app_id
        );
    }
    s
}

fn row(f: &FileReport) -> String {
    let version = f.remote.or(f.local);
    let size = version.map_or_else(String::new, |v| format::size(v.size));
    let date = version.map_or_else(String::new, |v| format::date(v.time));
    let mut line = format!(
        "{:<16}  {size:>10}  {date:<10}  {}",
        status(f.action),
        clean(&f.name)
    );
    if let Some(reason) = &f.reason {
        let _ = write!(line, "  ({})", clean(reason));
    }
    if f.action == Action::Conflict {
        for (side, v) in [("here", f.local), ("in the Cloud", f.remote)] {
            let _ = write!(line, "\n{:>18}{side}: {}", "", described(v));
        }
    }
    line
}

/// A conflicting file's version on one side, to choose between them.
fn described(v: Option<Version>) -> String {
    v.map_or_else(
        || "deleted".to_string(),
        |v| format!("{}, {}", format::size(v.size), format::time(v.time)),
    )
}

fn status(action: Action) -> &'static str {
    match action {
        Action::InSync => "in sync",
        Action::Download => "to download",
        Action::Upload => "to upload",
        Action::DeleteLocal => "to delete here",
        Action::DeleteRemote => "to delete in Cloud",
        Action::Conflict => "CONFLICT",
        Action::Forget => "gone",
        Action::Skip => "skipped",
        Action::Delete => "deleted",
    }
}

fn summary(r: &Report) -> String {
    let done = [
        (Action::Download, "downloaded", "to download"),
        (Action::Upload, "uploaded", "to upload"),
        (Action::DeleteLocal, "deleted here", "to delete here"),
        (
            Action::DeleteRemote,
            "deleted from the Cloud",
            "to delete from the Cloud",
        ),
        (Action::Conflict, "", "changed on both sides"),
    ];
    let parts: Vec<String> = done
        .iter()
        .filter(|(a, _, _)| r.count(*a) > 0)
        .map(|(a, past, planned)| {
            format!("{} {}", r.count(*a), if r.dry_run { planned } else { past })
        })
        .collect();
    let name = clean(&r.name);
    let mut s = if parts.is_empty() {
        format!(
            "{name}: in sync ({}).",
            format::files(r.count(Action::InSync) as u64)
        )
    } else if r.dry_run {
        format!("{name}: {} (dry run: nothing changed).", parts.join(", "))
    } else {
        format!("{name}: {}.", parts.join(", "))
    };
    for f in r.files.iter().filter(|f| f.action == Action::Skip) {
        let reason = f.reason.as_deref().unwrap_or_default();
        let _ = write!(s, "\nskipped {}: {}", clean(&f.name), clean(reason));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, action: Action) -> FileReport {
        FileReport {
            name: name.into(),
            action,
            path: None,
            local: None,
            remote: Some(Version {
                size: 2048,
                time: 1_700_000_000,
            }),
            reason: (action == Action::Skip).then(|| "no place".into()),
        }
    }

    fn report(files: Vec<FileReport>, dry_run: bool) -> Report {
        Report {
            app_id: 500,
            name: "Tiny\u{1b}[31m Game".into(),
            os: "linux".into(),
            files,
            dry_run,
            quota: None,
        }
    }

    #[test]
    fn summaries() {
        let r = report(
            vec![
                file("a", Action::Download),
                file("b", Action::Download),
                file("c", Action::Upload),
                file("d", Action::Skip),
            ],
            false,
        );
        assert_eq!(
            summary(&r),
            "Tiny[31m Game: 2 downloaded, 1 uploaded.\nskipped d: no place"
        );
        let dry = report(vec![file("a", Action::Conflict)], true);
        assert_eq!(
            summary(&dry),
            "Tiny[31m Game: 1 changed on both sides (dry run: nothing changed)."
        );
        let level = report(vec![file("a", Action::InSync)], false);
        assert_eq!(summary(&level), "Tiny[31m Game: in sync (1 file).");
    }

    #[test]
    fn deletions() {
        let mut r = report(
            vec![file("a", Action::Delete), file("b", Action::Delete)],
            false,
        );
        assert_eq!(
            deleted(&r),
            "Tiny[31m Game: 2 files deleted from Steam Cloud and here."
        );
        r.files[1].reason = Some("deleted from the Cloud, but not here: busy".into());
        assert!(deleted(&r).ends_with("\nb: deleted from the Cloud, but not here: busy"));
        assert_eq!(
            deleted(&report(Vec::new(), false)),
            "Tiny[31m Game: nothing in Steam Cloud."
        );
    }

    #[test]
    fn listings() {
        let r = report(vec![file("%GameInstall%s/1.sav", Action::Conflict)], true);
        let text = listing(&r);
        assert!(
            text.contains("CONFLICT") && text.contains("2.0 KiB"),
            "{text}"
        );
        assert!(text.contains("--prefer local"), "{text}");
        assert!(
            text.contains("here: deleted")
                && text.contains("in the Cloud: 2.0 KiB, 2023-11-14 22:13 UTC"),
            "{text}"
        );
        assert!(listing(&report(Vec::new(), true)).contains("Nothing in Steam Cloud"));
        assert_eq!(status(Action::DeleteRemote), "to delete in Cloud");
    }
}
