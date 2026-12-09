//! `shaders fetch`.

use super::{Output, logon};
use crate::cli::ShadersCommand;
use crate::format::{self, clean};
use crate::progress;
use std::fmt::Write as _;
use std::sync::Arc;
use steamcli_core::install::Library;
use steamcli_core::shaders::{self, BucketState, Report};

pub async fn run(cmd: &ShadersCommand, library: Library, out: Output) -> anyhow::Result<()> {
    let ShadersCommand::Fetch(args) = cmd;
    let interrupt = progress::Interrupt::listen(out.json);
    let session = logon().await?;
    let p = Arc::new(depot::Progress::default());
    let subject = progress::Subject {
        app_id: args.app_id,
        name: format!("shader pre-cache of app {}", args.app_id),
    };
    let display = progress::Display::start(subject, p.clone(), &interrupt);
    let report = shaders::fetch(&session, &library, args.app_id, p).await;
    drop(display);
    session.log_off().await;
    let report = report?;
    out.result(&report, &describe(&report))
}

fn describe(r: &Report) -> String {
    let mut s = format!(
        "App {}: shader pre-cache in {}",
        r.app_id,
        clean(&r.dir.display().to_string())
    );
    for b in &r.buckets {
        let which = b
            .engine_hash
            .as_deref()
            .map_or_else(|| "shared".to_string(), |h| format!("engine {h}"));
        let what = match b.state {
            BucketState::Downloaded => format!(
                "downloaded ({}, manifest {})",
                format::size(b.bytes),
                b.manifest_id
            ),
            BucketState::Unchanged => format!("up to date (manifest {})", b.manifest_id),
            BucketState::None => "none on Steam".to_string(),
        };
        let _ = write!(s, "\n  {which}: {what}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use steamcli_core::shaders::Bucket;

    #[test]
    fn describes_each_bucket() {
        let r = Report {
            app_id: 7,
            dir: "/l/steamapps/shadercache/7".into(),
            buckets: vec![
                Bucket {
                    driver_desc: "G7:VulkanPipelinesV6".into(),
                    engine_hash: None,
                    manifest_id: 9,
                    bytes: 2048,
                    state: BucketState::Downloaded,
                },
                Bucket {
                    driver_desc: "G7:VulkanPipelinesV6_00ff".into(),
                    engine_hash: Some("00ff".into()),
                    manifest_id: 0,
                    bytes: 0,
                    state: BucketState::None,
                },
            ],
        };
        assert_eq!(
            describe(&r),
            "App 7: shader pre-cache in /l/steamapps/shadercache/7\n  \
             shared: downloaded (2.0 KiB, manifest 9)\n  engine 00ff: none on Steam"
        );
    }
}
