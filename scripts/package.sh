#!/usr/bin/env bash
# One release archive: scripts/package.sh <version> <arch>
#   dist/steamcli-<arch>-linux-musl   (from `make build` or CI)
#   → dist/steamcli-<version>-<arch>-linux-musl.tar.gz
# holding steamcli-<version>-<arch>-linux-musl/{steamcli, docs, licenses}.
# Reproducible: sorted entries, fixed owner, every time the last commit's
# (or SOURCE_DATE_EPOCH).
set -euo pipefail

version=${1:?usage: $0 <version> <arch>}
arch=${2:?usage: $0 <version> <arch>}
name="steamcli-$version-$arch-linux-musl"
binary="dist/steamcli-$arch-linux-musl"

if [ ! -f "$binary" ]; then
    echo "$binary is missing: run make build first" >&2
    exit 1
fi
epoch=${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}

stage="dist/pkg/$name"
rm -rf "$stage"
mkdir -p "$stage"
install -m 0755 "$binary" "$stage/steamcli"
install -m 0644 README.md CHANGELOG.md LICENSE LICENSE-SteamInRust NOTICE "$stage/"

tar --sort=name --mtime="@$epoch" --owner=0 --group=0 --numeric-owner \
    -C dist/pkg -cf - "$name" | gzip -9n > "dist/$name.tar.gz"
rm -rf "$stage"
rmdir dist/pkg 2>/dev/null || true
echo "dist/$name.tar.gz"
