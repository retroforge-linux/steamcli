//! Compiles the vendored Steam .proto files with a pure-Rust compiler (protox),
//! so no `protoc` install is needed. To support a new message, drop its .proto
//! file (and its imports) into ./protos from
//! github.com/SteamTracking/Protobufs (`steam/`) and add it below.
//!
//! Originally from SteamInRust (MIT), trimmed to what steamcli uses.

/// Client/CM protocol (flat module at the crate root). Imports are pulled in
/// automatically.
const FILES: &[&str] = &[
    "steammessages_base.proto",
    "enums_clientserver.proto",
    "steammessages_clientserver_login.proto",
    "steammessages_clientserver.proto",
    "steammessages_clientserver_2.proto",
    "steammessages_clientserver_appinfo.proto",
    "steammessages_auth.steamclient.proto",
    "content_manifest.proto",
    "steammessages_contentsystem.steamclient.proto",
    "steammessages_cloud.steamclient.proto",
    "steammessages_shader.steamclient.proto",
    // Trimmed: StoreBrowse.GetItems only (see the file).
    "steammessages_storebrowse.steamclient.proto",
    // A running game's Steam calls (crates/gamehost): friends and their status,
    // game invites, achievement percentages and playtime, Workshop items,
    // inventory, the game server browser and game servers.
    "steammessages_clientserver_friends.proto",
    "steammessages_friendmessages.steamclient.proto",
    "steammessages_player.steamclient.proto",
    "steammessages_publishedfile.steamclient.proto",
    "steammessages_inventory.steamclient.proto",
    "steammessages_clientserver_gameservers.proto",
    "steammessages_gameservers.steamclient.proto",
];

/// The web UI's shared messages (./protos/webui, from SteamTracking's `webui/`):
/// lobbies (`CMsgClientMMS*`) and P2P rendezvous for running games. A separate
/// module because they redefine some client types.
const WEBUI: &[&str] = &["common.proto"];

fn main() {
    println!("cargo:rerun-if-changed=protos");
    let fds = protox::compile(FILES, ["protos"]).expect("compile protos");
    prost_build::Config::new()
        .compile_fds(fds)
        .expect("generate rust from protos");

    let out = std::path::PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("webui");
    std::fs::create_dir_all(&out).expect("webui out dir");
    let fds = protox::compile(WEBUI, ["protos/webui"]).expect("compile webui protos");
    prost_build::Config::new()
        .out_dir(&out)
        .compile_fds(fds)
        .expect("generate webui protos");
}
