//! `steamcli game run`: start a game with steamcli answering its Steam calls.
//!
//! The game loads steamcli's steamclient.so (from `~/.steam/sdk*`, where Proton's
//! lsteamclient and a Linux game's libsteam_api look); `STEAMINRUST_IPC` tells it where
//! this process listens. See the gamehost crate.

use super::{Output, blocking, logon, token_store};
use crate::cli::GameRunArgs;
use anyhow::Context;
use gamehost::host::{Game, Host};
use std::os::unix::process::ExitStatusExt;
use std::time::Duration;
use steamcli_core::install::Library;

/// Signing in may not keep a game waiting longer than this; it starts offline instead.
const LOGON_TIMEOUT: Duration = Duration::from_secs(20);

/// Runs the game; its exit code (128 + signal when a signal ended it).
pub async fn run(args: &GameRunArgs, library: Library, out: Output) -> anyhow::Result<i32> {
    let app_id = args.app_id;
    let install_dir = match &args.install_dir {
        Some(dir) => dir.clone(),
        None => {
            let state = library.app_state(app_id)?.with_context(|| {
                format!(
                    "app {app_id} isn't installed in {}; give --install-dir",
                    library.root().display()
                )
            })?;
            library.app_dir(&state.install_dir)?
        }
    };
    // Who plays comes from the saved login, so a game starts without a network.
    let store = token_store().await?;
    let creds = blocking(move || Ok(store.load()?))
        .await?
        .ok_or(steamcli_core::Error::NotLoggedIn)?;
    let config = steamcli_core::paths::config_dir()?;
    let runtime = socket_parent()?;
    let game = Game {
        app_id,
        install_dir: install_dir.clone(),
        steam_root: library.root().to_path_buf(),
    };
    let (mut host, calls) = Host::new(game, creds.steam_id, &creds.account_name, &runtime, &config)
        .context("cannot open the socket for the game")?;
    host.set_refresh_token(&creds.refresh_token);

    if !args.offline {
        match tokio::time::timeout(LOGON_TIMEOUT, logon()).await {
            Ok(Ok(session)) => match host.start_online(session).await {
                // Like Steam: subscribed Workshop items are fetched and updated first.
                Ok(()) => {
                    host.sync_workshop().await;
                }
                Err(e) => tracing::warn!(
                    "signed in, but Steam didn't list what you own ({e}); starting offline"
                ),
            },
            Ok(Err(e)) => tracing::warn!("cannot sign in to Steam ({e:#}); starting offline"),
            Err(_) => tracing::warn!(
                "Steam didn't answer in {}s; starting offline",
                LOGON_TIMEOUT.as_secs()
            ),
        }
    }

    let (program, rest) = args.command.split_first().context("no command to run")?;
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(rest).env("STEAMINRUST_IPC", host.env_value());
    // The library's log of this run (what the game asked, what steamcli couldn't answer),
    // unless the caller gave one; the run before's kept beside it.
    let log = match std::env::var_os(gamehost::protocol::ENV_LOG) {
        Some(given) => std::path::PathBuf::from(given),
        None => {
            let log = game_log(app_id)?;
            cmd.env(gamehost::protocol::ENV_LOG, &log);
            log
        }
    };
    // What Steam gives a game it starts; a launcher's own values win.
    for var in ["SteamAppId", "SteamGameId"] {
        if std::env::var_os(var).is_none() {
            cmd.env(var, app_id.to_string());
        }
    }
    // Like Steam's reaper: the game is every process its program starts.
    if !gamehost::host::adopt_orphans() {
        tracing::debug!("not a child subreaper: the game ends with its first program");
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("cannot start {}", program.to_string_lossy()))?;

    let offline = args.offline;
    let reconnect = move || async move {
        if offline {
            return None;
        }
        tokio::time::timeout(LOGON_TIMEOUT, logon())
            .await
            .ok()?
            .ok()
    };
    let status = host.run(calls, child, reconnect).await?;
    let missed = unanswered(&std::fs::read_to_string(&log).unwrap_or_default());
    if !missed.is_empty() {
        tracing::warn!(
            "app {app_id} asked for {} thing(s) steamcli doesn't answer (see {}): {}",
            missed.len(),
            log.display(),
            missed.join(", ")
        );
    }
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    if out.json {
        out.result(
            &serde_json::json!({ "app_id": app_id, "exit_code": code }),
            "",
        )?;
    }
    Ok(code)
}

/// `<data>/games/<app id>.log`, empty, the last run's moved to `.log.old`.
fn game_log(app_id: u32) -> anyhow::Result<std::path::PathBuf> {
    let dir = steamcli_core::paths::data_dir()?.join("games");
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let log = dir.join(format!("{app_id}.log"));
    if log.exists() {
        let _ = std::fs::rename(&log, log.with_extension("log.old"));
    }
    Ok(log)
}

/// What a run's log says steamcli didn't answer: `Interface::Method` for each method called
/// without an implementation, `Interface (unknown)` for each interface it didn't know.
fn unanswered(log: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in log.lines() {
        let item = if let Some((_, rest)) = line.split_once("unanswered: ") {
            rest.trim_end_matches(" (returns 0)").to_string()
        } else if let Some((_, rest)) = line.split_once("] interface ")
            && let Some(version) =
                rest.strip_suffix(": unknown, a placeholder answers 0 to all of it")
        {
            format!("{version} (unknown)")
        } else {
            continue;
        };
        if !out.contains(&item) {
            out.push(item);
        }
    }
    out
}

/// Where the game's socket goes: under steamcli's data folder in the home directory, which a
/// game sees from inside Steam's runtime containers (pressure-vessel gives them their own
/// XDG_RUNTIME_DIR). The temporary folder when that path is too long for a socket.
fn socket_parent() -> anyhow::Result<std::path::PathBuf> {
    // sun_path holds 108 bytes; the server adds `/ipc-<12 hex>/s.sock`.
    const ROOM: usize = 108 - 1 - "/ipc-000000000000/s.sock".len();
    let dir = steamcli_core::paths::data_dir()?.join("run");
    if dir.as_os_str().len() <= ROOM {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        return Ok(dir);
    }
    Ok(std::env::temp_dir())
}

#[cfg(test)]
mod tests {
    use super::unanswered;

    #[test]
    fn sums_up_what_was_not_answered() {
        let log = "[1 pid 5] interface SteamUser017 (ISteamUser, 25 methods)\n\
                   [2 pid 5] interface STEAMMADEUP001: unknown, a placeholder answers 0 to all of it\n\
                   [3 pid 5] unanswered: ISteamUserStats::GetTrophy (returns 0)\n\
                   [4 pid 6] unanswered: ISteamUserStats::GetTrophy (returns 0)\n\
                   [5 pid 5] ipc: Hello -> 10 bytes in 1 ms\n";
        assert_eq!(
            unanswered(log),
            ["STEAMMADEUP001 (unknown)", "ISteamUserStats::GetTrophy"]
        );
        assert!(unanswered("").is_empty());
    }
}
