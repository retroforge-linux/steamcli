# steamcli

A headless Steam client for Linux: install and update games, and sync Steam
Cloud saves, from the command line.

> Work in progress. Phase 0 (build tooling) is done; login, library,
> installs and Cloud sync follow.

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
