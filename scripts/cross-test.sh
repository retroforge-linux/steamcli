#!/usr/bin/env bash
# Run the workspace tests as binaries for another target, e.g.
#   scripts/cross-test.sh aarch64-unknown-linux-musl
#
# cargo-zigbuild builds but doesn't run tests, so this builds the test
# binaries with it and runs each from its crate's folder, as `cargo test`
# does. Binaries for another CPU run through the kernel's binfmt_misc with
# QEMU (registered with the F flag, so they run inside containers too):
#   docker run --privileged --rm tonistiigi/binfmt --install arm64
set -euo pipefail

target=${1:?usage: $0 <target triple>}
list=$(mktemp)
trap 'rm -f "$list"' EXIT

# One line per test binary: "<crate folder> <binary>".
cargo zigbuild --workspace --tests --locked --target "$target" \
        --message-format=json-render-diagnostics \
    | grep '"reason":"compiler-artifact"' \
    | grep '"profile":{[^}]*"test":true' \
    | sed -n 's|.*"manifest_path":"\([^"]*\)/Cargo.toml".*"executable":"\([^"]*\)".*|\1 \2|p' \
    > "$list"

if [ ! -s "$list" ]; then
    echo "no test binaries built for $target" >&2
    exit 1
fi

failed=0
while read -r dir exe; do
    echo "== $(basename "$exe")"
    (cd "$dir" && "$exe" -q) || failed=1
done < "$list"
exit "$failed"
