# steamcli

A headless Steam client for Linux: install and update games, and sync Steam
Cloud saves, from the command line.

Changes per release: `CHANGELOG.md`.

## Install

Static binaries for Linux on x86_64 and aarch64 (any distribution; see
[Runtime requirements](#runtime-requirements)) are attached to each GitHub
release, with a `SHA256SUMS` file:

```sh
arch=$(uname -m)   # x86_64 or aarch64
sha256sum -c --ignore-missing SHA256SUMS   # in the folder with the archive
tar -xzf steamcli-0.1.0-$arch-linux-musl.tar.gz
install -m 0755 steamcli-0.1.0-$arch-linux-musl/steamcli ~/.local/bin/
```

Releases carry GitHub build provenance: `gh attestation verify
steamcli-0.1.0-$arch-linux-musl.tar.gz --repo <owner>/<repo>`.

## Usage

```sh
steamcli login              # prints a local URL and a QR code
steamcli login --terminal   # account, password and Steam Guard code in the terminal
steamcli whoami             # checks the saved login with Steam
steamcli logout             # forgets the saved login on this computer
steamcli apps list          # games, applications and demos you own (--all: every type), with their art (--json)
steamcli apps info 440      # platforms, branches, depots, launch entries, Steam Cloud quota of any app
steamcli install 440        # download and install (Linux version when there is one)
steamcli install 440 --os windows --branch beta --language german --no-dlc
steamcli install 440 --os linux --replace   # in place of its Windows version
steamcli update 440         # or: steamcli update --all
steamcli update --check --all   # which games have an update (downloads nothing)
steamcli verify 440         # check every file, repair what's wrong
steamcli installed          # what's installed in the library
steamcli uninstall 440      # asks first; --yes to skip
steamcli cloud list 440     # Cloud saves, here and in the Cloud, and what a sync would do
steamcli cloud sync 440     # sync saves both ways: before and after playing
steamcli cloud sync 440 --prefer remote   # settle files changed on both sides
steamcli cloud delete 440 '%GameInstall%save.dat'   # delete files in the Cloud and here (asks; --all, --yes)
steamcli shaders fetch 440  # Steam's shader pre-cache into steamapps/shadercache/440
steamcli game run 480 -- ./game   # run a game; steamcli answers its Steam calls
```

`login` serves a page on `http://127.0.0.1:<port>/<random token>/` with a QR
code (scan it in the Steam mobile app) and a password form that walks through
Steam Guard. The page is only reachable from this computer; on a remote
machine use the terminal QR code, `--terminal`, or `ssh -L`. Global flags:
`--json` (JSON events on stdout, see below) and `-v`/`-vv` (logging).

The login is kept as a Steam refresh token, never the password:

| Variable | Meaning |
|---|---|
| `STEAMCLI_TOKEN_STORE` | `auto` (default: desktop keyring, else file), `keyring` or `file` |
| `STEAMCLI_CONFIG_DIR` | where `credentials.json` (mode 0600) and `cell` (Steam's region for this computer, to pick nearby servers) go; default `$XDG_CONFIG_HOME/steamcli` |
| `STEAMCLI_PROXY` | `http://host:port` proxy for the Steam connection (downloads use the usual `HTTPS_PROXY`) |
| `STEAMCLI_LIBRARY` | library folder, same as `--library` |
| `STEAMCLI_KEEP_FREE` | bytes an install or update must leave free on the disk, same as `--keep-free`; default 0 |

Games go into a library laid out like Steam's (`steamapps/common/<game>`,
`steamapps/appmanifest_<appid>.acf`), so Steam and Proton launchers can use
it. The default is steamcli's own, `$XDG_DATA_HOME/steamcli/library`;
`--library PATH` (or `STEAMCLI_LIBRARY`) points at another one, such as
`~/.local/share/Steam`. An install or update stopped by Ctrl-C (exit code 130),
a crash or a lost connection continues where it left off when run again; an
update downloads only the chunks that changed. One that doesn't fit on the disk
is refused before it downloads or changes anything; `--keep-free BYTES` asks for
that much to stay free as well. A game keeps the OS, branch and
language it was installed with until you pass `--os`, `--branch` or
`--language` again. Another `--os` also takes `--replace`: the version installed
is removed, folder and all, but only once the new one is known to fit in its
place. Not supported yet: password-protected branches,
shared redistributables (`from_app` depots) and install scripts.

`cloud sync` compares each save here and in the Cloud with how both were at
the last sync: a change on one side goes to the other (deletions too), and a
file changed on both sides is a conflict. With conflicts, a sync changes
nothing until `--prefer local` or `--prefer remote` says which side wins;
`--dry-run` shows the plan. A save is only lost on your say:

- a file missing because its whole folder is gone (a reinstalled game, a
  new Proton prefix) is restored, not deleted from the Cloud;
- a deletion sent to the Cloud when none of its files are left here (or the
  other way round) is a conflict, even for a game's only save; to delete
  saves for good, use `cloud delete`;
- in a conflict, a deletion never wins: the copy that still exists is kept;
- a file is checked again just before it is overwritten or deleted, and if
  the game saved meanwhile it becomes a conflict;
- uploads only count once Steam completes the whole batch;
- nothing is deleted here when Steam's file list is incomplete;
- symbolic links, files over 256 MiB, files that several Cloud names lead
  to, Cloud entries steamcli can't read and downloads that fail (damaged,
  encrypted) are skipped, with the reason, and the rest of the sync goes on.

Saves go where Steam on Linux puts them:

| In the Cloud | Here |
|---|---|
| files the game writes through Steam's API | `<library>/userdata/<account id>/<appid>/remote/` |
| `%GameInstall%…` | the game's folder in the library (installed games only) |
| `%LinuxXdgDataHome%…`, `%LinuxXdgConfigHome%…`, `%LinuxHome%…` | your XDG folders and home (Linux version) |
| `%WinMyDocuments%…`, `%WinAppDataLocal%…`, `%WinSavedGames%…` … | the game's Proton prefix, `<library>/steamapps/compatdata/<appid>/pfx/drive_c/users/steamuser/…` (Windows version; once Proton made it), or the Wine prefix given with `--prefix` |

The game's root overrides apply (a Linux version may keep its Windows-named
saves under `~/.local/share/<Game>/`), so saves follow you between Linux and
Windows. Whose locations are used: the installed version, else Linux when
the game has one; `--os linux|windows` chooses. Saves of the macOS version
and encrypted Cloud files are not supported. The record of the last sync is
`<library>/userdata/<account id>/<appid>/.steamcli-cloud.json`.

`logout` only forgets the token locally; to revoke it, use "Deauthorize all
other devices" in Steam's Steam Guard settings.

## Running a game without Steam's client

`steamcli game run <appid> [--install-dir DIR] [--offline] -- <command…>` starts
the command and answers the game's Steam calls until it exits, with the game's
exit code: achievements and stats, friends and their status, rich presence,
lobbies and P2P, leaderboards, auth tickets, Workshop, inventory, the server
browser and game servers, and the game's legacy CD keys (which Ubisoft Connect
checks). Steam shows the game as played and counts its time.

Without `--library`, the library is the one `--install-dir` sits in
(`<library>/steamapps/common/<game>`); its install record and `userdata` are
the game's.

The game finds steamcli through `steamclient.so`, which the release archives
carry under `steamclient/<sdk>/`. Link each where its loader looks:

| Archive folder | Link as | Loaded by |
|---|---|---|
| `steamclient/sdkarm64` | `~/.steam/sdkarm64/steamclient.so` | Proton ARM64 (lsteamclient) |
| `steamclient/sdk64` | `~/.steam/sdk64/steamclient.so` | 64-bit Linux games, Proton x86_64 |
| `steamclient/sdk32` | `~/.steam/sdk32/steamclient.so` | 32-bit Linux games |

The library talks to steamcli over a private socket named in
`STEAMINRUST_IPC`, which `game run` sets. A game run without that variable
gets no Steam. Without a connection (or with `--offline`) the game still
starts as the saved account: stats come from the last time online, and new
ones and the time played are kept in `<config>/offline/` and sent once a later
run reaches Steam. The ownership tickets and CD keys Steam last gave are kept
there too (owner-only files), for games that check them at every start.

### Controllers

A Linux game that uses Steam Input gets its pads from `steamclient.so`, which reads
them from `/dev/input` (the player needs read access, and write access for rumble)
and applies the game's own layout for an Xbox pad. Windows games under Proton use
their own controller support; for them no pad is reported through Steam Input.

### Showing a keyboard (for frontends)

A game can ask Steam for an on-screen keyboard. `game run --text-input SOCKET`
(or `STEAMCLI_TEXT_INPUT`) names a Unix socket where a frontend listens for
that; without it the game is told there is no keyboard. Each request is one
connection: steamcli writes one JSON line, and the frontend answers.

```json
{"app_id":480,"pid":4242,"floating":false,"password":false,"multiline":false,"email":false,"numeric":false,"description":"Your name","text":"Bob","max_chars":16,"field":[0,0,0,0]}
```

1. `{"shown":true}` within 3 seconds, once the keyboard is up. The game waits
   for it. Anything else, or closing the connection, means no keyboard.
2. `{"text":"…"}` when the player accepts. Closing the connection without it
   means they cancelled.

With `floating` the game has its own text field, at `field` (x, y, width and
height in its window): the keyboard types into the game, and step 2 is `{}` or
closing the connection. steamcli closes the connection when the game takes its
request back or ends; close the keyboard then.

## JSON output (for frontends)

With `--json`, stdout carries one JSON object per line
([JSON Lines](https://jsonlines.org/)), each with a `type`; nothing on
stdout needs text parsing, and stderr stays quiet unless `-v` is given.
(`--help` and `--version` still print plain text.)
The last line is a `result` (exit code 0) or an `error` (exit code ≠ 0);
`update` with some failures prints its `result`, then an `error`.

| `type` | Fields | When |
|---|---|---|
| `result` | `command` (`install`, `apps list`, …), `data` | the command succeeded |
| `error` | `code`, `message`, `exit`, and `space` with `no_space` | the command failed |
| `progress` | `app_id`, `name`, `phase`, `fraction`, `downloaded`, `download_total`, `written`, `write_total`, `bytes_per_sec` | every 0.5 s during install, update, verify |
| `stopping` | | SIGINT received: downloads finish the chunks in flight |
| `login` | `url` (the local page; absent with `--terminal`), `qr_url` and `qr_png` (while a QR code is offered), `status` | each change of what the login waits for |
| `warning` | `code`, `message` | something skipped or ignored |

```json
{"type":"progress","app_id":480,"name":"Spacewar","phase":"downloading","fraction":0.42,"downloaded":331776,"download_total":797593,"written":786432,"write_total":1887436,"bytes_per_sec":10905190}
{"type":"result","command":"install","data":{"app_id":480,"name":"Spacewar","build_id":3538192,"up_to_date":false,"…":"…"}}
{"type":"error","code":"not_installed","message":"app 500 is not installed in this library","exit":1}
```

`phase` is `preparing`, `checking`, `downloading`, `finishing` or `done`.
A login `status` has a `state`: `waiting` (with `qr_url`, the challenge to
render as a QR code, and `error` after a failed attempt), `working`,
`need_code` (`email`, `hint`, `can_approve`, `error`), `approve` (`email`),
`done` or `failed`. `qr_png` is the QR code as a base64 PNG (black on
white, quiet zone included, about 330 px), made again when Steam renews
the challenge. A frontend can show `qr_png` as is, render `qr_url` itself,
show the page `url` in a web view, or run `login --terminal --json` and
write the account name, password and Steam Guard code as lines on stdin
(no prompts are printed: the `login` events say what is expected).

Error `code`s: `usage` (exit 2), `not_logged_in`, `login_rejected`,
`cancelled` (exit 130), `stopped` (exit 130; resumable), `busy`,
`no_space` (`space` has the bytes: `needed` beyond what is on disk already
(with `--replace`, beyond what the version removed takes),
`free`, `keep_free` as asked for, and `others`, what other downloads running in
this library still have to write; `update` gives it with a game's `error`),
`not_installed`, `unknown_app`, `no_content`, `os_change`, `no_branch`,
`branch_password`, `no_content_servers`, `app_info_unreadable`,
`download`, `network`, `auth`, `io`, `credential_store`, `no_home`,
`invalid_argument`, `confirmation_required` (pass `--yes`; there are no
prompts with `--json`), `update_failed`, `no_cloud`,
`cloud_conflict` (see below), `cloud` (a Cloud transfer failed),
`no_shader_access` (the license doesn't give the shader pre-cache),
`internal` (a crash; exit 101), `error` (anything else). Warning `code`s:
`apps_unreadable`, `app_info_unavailable`, `bad_install_record`,
`no_manifest_request_code`, `resume_not_saved`, `saved_login_ignored`,
`cm_directory_unavailable`, `cm_url_override`, `bad_sync_record`,
`free_space_unknown` (the download goes ahead),
`cloud_quota_unavailable`, `cloud_scan_truncated` (more than 10,000 files
match the save rules), `warning` (others).

The `result` of `cloud list`, `cloud sync` and `cloud delete` has `app_id`, `name`, `os`,
`dry_run`, `quota` (`cloud list`: `files`, `bytes`, `max_files`,
`max_bytes`) and `files`: each with `name` (in the Cloud), `action`,
`path` (here), `local` and `remote` (`size`, `time` in Unix seconds) and,
when skipped (or a conflict made by the rules above), `reason`. `action` is `in_sync`, `download`, `upload`,
`delete_local`, `delete_remote`, `conflict`, `forget`, `skip`, or `delete`
(`cloud delete`; with a `reason` if the copy here couldn't go); after a
sync it says what was done. `cloud delete` with `--json` needs `--yes`
(run `cloud list` first to show what there is); it asks with the files
listed, a `reason` marking changes here never uploaded, and running it
again finishes a delete that stopped half way. On `cloud_conflict`, run `cloud sync --dry-run`
(or `cloud list`) to show the conflicting files with both versions, then
sync again with `--prefer local` or `--prefer remote`.

The `result` of `shaders fetch` has `app_id`, `dir` and `buckets`: each with
`driver_desc` (`G7:VulkanPipelinesV6` for the bucket every GPU shares,
`G7:VulkanPipelinesV6_<hash>` for an engine bucket, with `engine_hash`),
`manifest_id`, `bytes` and `state`: `downloaded`, `unchanged` (already here
at that version) or `none` (Steam has no such bucket: no error). Engine
buckets are those of the game's own recording folders,
`fozpipelinesv6/steamapprun_pipeline_cache.<hash>`; their `bucket.json` is
left as it is.

To stop a download, send SIGINT: the `stopping` event follows, then an
`error` with code `stopped` once the chunks in flight are written. Running
the same command again continues where it left off. A second SIGINT quits
at once (`cancelled`). Other commands, and a login, end on the first
SIGINT with `cancelled` (exit 130).

## Building

Everything builds in Docker; no Rust toolchain is needed on the host.

```sh
make check         # fmt, clippy (-D warnings), tests, cargo-deny
make cov           # tests with line coverage gate
make test-aarch64  # the tests again, as aarch64 binaries (QEMU)
make build         # static binaries: dist/steamcli-{x86_64,aarch64}-linux-musl
make package       # release archives + SHA256SUMS from those (reproducible)
make shell         # shell inside the toolchain container
make run CMD="cargo tree --workspace"
```

`make test-aarch64` runs the aarch64 test binaries through the kernel's
binfmt_misc and QEMU. Register it once if `/proc/sys/fs/binfmt_misc` has no
`qemu-aarch64`: `docker run --privileged --rm tonistiigi/binfmt --install arm64`.

The toolchain image (`Dockerfile`, target `toolchain`) pins Rust, Zig (the
cross linker for static musl builds) and the cargo tools. The cargo registry
is kept in the `steamcli-cargo` Docker volume and `target/` in the checkout,
so rebuilds are incremental. Containers run as your user.

CI (`.github/workflows/ci.yml`) runs the same `make` targets, both
architectures included. To release: set the version in `Cargo.toml`, add
its section to `CHANGELOG.md`, commit, then push a tag `v<version>`; the
release workflow (`.github/workflows/release.yml`) runs the checks, then
publishes the archives, `SHA256SUMS` and build provenance.

## Layout

| Path | What |
|---|---|
| `apps/steamcli` | The CLI |
| `crates/steamcli-core` | Session, library, installs, Cloud sync |
| `crates/steamclient` | The `steamclient.so` games load (`game run`) |
| `crates/gamehost` | What answers it: the socket and the game's Steam calls |
| `crates/net` | WebSocket connection to Steam's CM servers |
| `crates/auth` | Login: password + Steam Guard, QR code |
| `crates/depot` | Content download: CDN, manifests, chunks, resume |
| `crates/vdf` | Valve KeyValues (VDF/ACF) parser |
| `crates/proto` | Steam protobuf messages (built without `protoc`) |
| `crates/fakecm` | Fake Steam CM server for tests |
| `crates/fakecdn` | Fake Steam content server for tests |
| `crates/fakecloud` | Fake Steam Cloud (CM methods + file storage) for tests |

## Credits

`vdf`, `proto`, `net`, `auth` and `depot` come from
[SteamInRust](https://github.com/madonchik123/SteamInRust) (MIT); see
`NOTICE` and `LICENSE-SteamInRust`. Changes from upstream: rustls (ring)
instead of OpenSSL, zip 9 (security advisory), libzstd instead of ruzstd, renamed temp
files and environment variables, and clippy fixes.

## Runtime requirements

The binary is static, but TLS trusts the **system CA bundle** (the usual
`/etc/ssl/certs` locations, or `SSL_CERT_FILE`). Any normal Linux install has
one; minimal containers need `ca-certificates`.

## License

MIT, see `LICENSE`. Salvaged code keeps its upstream MIT notice
(`LICENSE-SteamInRust`).
