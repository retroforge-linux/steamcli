//! The steamcli side of a game running with our steamclient.so (`crates/steamclient`).
//!
//! `steamcli game run <app> -- <command>` starts the game with `STEAMINRUST_IPC`
//! (socket path and a one-time token). The library sends the game's Steam calls
//! over that socket; [`host`] answers them from steamcli's own signed-in CM
//! connection, or from the offline cache when Steam can't be reached.
//! Ported from SteamInRust (MIT; see NOTICE).

// SteamInRust's style, kept as it came so the files stay easy to compare with theirs.
#![allow(
    clippy::chunks_exact_to_as_chunks,
    clippy::collapsible_if,
    clippy::needless_bool,
    clippy::too_many_arguments
)]

#[path = "../../steamclient/src/protocol.rs"]
pub mod protocol;

pub mod gameserver;
pub mod host;
pub mod input_config;
pub mod inventory;
pub mod keyboard;
pub mod legacy_keys;
pub mod offline;
pub mod pics;
pub mod server;
pub mod servers;
pub mod steam;
pub mod ugc;
pub mod workshop;

pub type AppId = u32;
pub type SteamId = u64;

/// The account part of a Steam id.
pub fn account_id(steam_id: SteamId) -> u32 {
    (steam_id & 0xFFFF_FFFF) as u32
}
