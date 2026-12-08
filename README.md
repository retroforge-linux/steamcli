# steamcli

A headless Steam client for Linux: install and update games, and sync Steam
Cloud saves, from the command line.

> Work in progress. Login and the library listing are done; installs and
> Cloud sync follow.

## Usage

```sh
steamcli login              # prints a local URL and a QR code
steamcli login --terminal   # account, password and Steam Guard code in the terminal
steamcli whoami             # checks the saved login with Steam
steamcli logout             # forgets the saved login on this computer
steamcli apps list          # games, applications and demos you own (--all: every type)
steamcli apps info 440      # platforms, branches, depots, Steam Cloud quota of any app
```

`login` serves a page on `http://127.0.0.1:<port>/<random token>/` with a QR
code (scan it in the Steam mobile app) and a password form that walks through
Steam Guard. The page is only reachable from this computer; on a remote
machine use the terminal QR code, `--terminal`, or `ssh -L`. Global flags:
`--json` (results as JSON on stdout) and `-v`/`-vv` (logging).

The login is kept as a Steam refresh token, never the password:

| Variable | Meaning |
|---|---|
| `STEAMCLI_TOKEN_STORE` | `auto` (default: desktop keyring, else file), `keyring` or `file` |
| `STEAMCLI_CONFIG_DIR` | where `credentials.json` (mode 0600) goes; default `$XDG_CONFIG_HOME/steamcli` |
| `STEAMCLI_PROXY` | `http://host:port` proxy for the Steam connection |

`logout` only forgets the token locally; to revoke it, use "Deauthorize all
other devices" in Steam's Steam Guard settings.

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
