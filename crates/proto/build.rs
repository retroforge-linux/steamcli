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
];

fn main() {
    println!("cargo:rerun-if-changed=protos");
    let fds = protox::compile(FILES, ["protos"]).expect("compile protos");
    prost_build::Config::new()
        .compile_fds(fds)
        .expect("generate rust from protos");
}
