# steamcli

A headless Steam client for Linux: install and update games, and sync Steam
Cloud saves, from the command line.

> Work in progress. Login, the library listing and installs are done; Cloud
> sync follows.

## Usage

```sh
steamcli login              # prints a local URL and a QR code
steamcli login --terminal   # account, password and Steam Guard code in the terminal
steamcli whoami             # checks the saved login with Steam
steamcli logout             # forgets the saved login on this computer
steamcli apps list          # games, applications and demos you own (--all: every type)
steamcli apps info 440      # platforms, branches, depots, Steam Cloud quota of any app
steamcli install 440        # download and install (Linux version when there is one)
steamcli install 440 --os windows --branch beta --language german --no-dlc
steamcli update 440         # or: steamcli update --all
steamcli verify 440         # check every file, repair what's wrong
steamcli installed          # what's installed in the library
steamcli uninstall 440      # asks first; --yes to skip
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
| `STEAMCLI_CONFIG_DIR` | where `credentials.json` (mode 0600) goes; default `$XDG_CONFIG_HOME/steamcli` |
| `STEAMCLI_PROXY` | `http://host:port` proxy for the Steam connection (downloads use the usual `HTTPS_PROXY`) |
| `STEAMCLI_LIBRARY` | library folder, same as `--library` |

Games go into a library laid out like Steam's (`steamapps/common/<game>`,
`steamapps/appmanifest_<appid>.acf`), so Steam and Proton launchers can use
it. The default is steamcli's own, `$XDG_DATA_HOME/steamcli/library`;
`--library PATH` (or `STEAMCLI_LIBRARY`) points at another one, such as
`~/.local/share/Steam`. An install or update stopped by Ctrl-C (exit code 130),
a crash or a lost connection continues where it left off when run again; an
update downloads only the chunks that changed. A game keeps the OS, branch and
language it was installed with until you pass `--os`, `--branch` or
`--language` again. Not supported yet: password-protected branches,
shared redistributables (`from_app` depots) and install scripts.

`logout` only forgets the token locally; to revoke it, use "Deauthorize all
other devices" in Steam's Steam Guard settings.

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
| `error` | `code`, `message`, `exit` | the command failed |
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
`not_installed`, `unknown_app`, `no_content`, `os_change`, `no_branch`,
`branch_password`, `no_content_servers`, `app_info_unreadable`,
`download`, `network`, `auth`, `io`, `credential_store`, `no_home`,
`invalid_argument`, `confirmation_required` (pass `--yes`; there are no
prompts with `--json`), `declined`, `update_failed`, `internal` (a crash; exit 101), `error`
(anything else). Warning `code`s: `apps_unreadable`, `app_info_unavailable`,
`bad_install_record`, `no_manifest_request_code`, `resume_not_saved`,
`saved_login_ignored`, `cm_directory_unavailable`, `cm_url_override`,
`warning` (others).

To stop a download, send SIGINT: the `stopping` event follows, then an
`error` with code `stopped` once the chunks in flight are written. Running
the same command again continues where it left off. A second SIGINT quits
at once (`cancelled`). Other commands, and a login, end on the first
SIGINT with `cancelled` (exit 130).

## Building

Everything builds in Docker; no Rust toolchain is needed on the host.

```sh
make check   # fmt, clippy (-D warnings), tests, cargo-deny
make cov     # tests with line coverage gate
make build   # static binary: dist/steamcli-x86_64-linux-musl
make shell   # shell inside the toolchain container
make run CMD="cargo tree --workspace"
```

The toolchain image (`Dockerfile`, target `toolchain`) pins Rust, Zig (the
cross linker for static musl builds) and the cargo tools. The cargo registry
is kept in the `steamcli-cargo` Docker volume and `target/` in the checkout,
so rebuilds are incremental. Containers run as your user.

CI (`.github/workflows/ci.yml`) runs the same `make` targets.

## Layout

| Path | What |
|---|---|
| `apps/steamcli` | The CLI |
| `crates/steamcli-core` | Session, library, installs, Cloud sync |
| `crates/net` | WebSocket connection to Steam's CM servers |
| `crates/auth` | Login: password + Steam Guard, QR code |
| `crates/depot` | Content download: CDN, manifests, chunks, resume |
| `crates/vdf` | Valve KeyValues (VDF/ACF) parser |
| `crates/proto` | Steam protobuf messages (built without `protoc`) |
| `crates/fakecm` | Fake Steam CM server for tests |
| `crates/fakecdn` | Fake Steam content server for tests |

## Credits

`vdf`, `proto`, `net`, `auth` and `depot` come from
[SteamInRust](https://github.com/madonchik123/SteamInRust) (MIT); see
`NOTICE` and `LICENSE-SteamInRust`. Changes from upstream: rustls (ring)
instead of OpenSSL, zip 9 / ruzstd 0.9 (security advisories), renamed temp
files and environment variables, and clippy fixes.

## Runtime requirements

The binary is static, but TLS trusts the **system CA bundle** (the usual
`/etc/ssl/certs` locations, or `SSL_CERT_FILE`). Any normal Linux install has
one; minimal containers need `ca-certificates`.

## License

MIT, see `LICENSE`. Salvaged code keeps its upstream MIT notice
(`LICENSE-SteamInRust`).
