# All builds run in Docker (see Dockerfile); nothing Rust is needed on the host.
#
#   make check         fmt, clippy, tests, cargo-deny
#   make cov           tests with coverage (fails under COV_MIN % lines)
#   make test-aarch64  the tests as aarch64 binaries (QEMU through binfmt_misc)
#   make build         static musl binaries (x86_64, aarch64) into dist/
#   make package       release archives + SHA256SUMS from the dist/ binaries
#   make shell         a shell in the toolchain container
#   make run CMD=…     any command in the toolchain container
#
# CARGO_VOLUME may be a named volume (default) or a host path (CI cache).
# NO_IMAGE_BUILD=1 skips `docker build` when the image already exists (CI).

IMAGE        ?= steamcli-toolchain
CARGO_VOLUME ?= steamcli-cargo
# Line coverage gate (project rule: 80%).
COV_MIN      ?= 80
# Generated protobuf code, the CLI entry point and test-only crates aren't counted, nor
# SteamInRust's code kept as it came: the steamclient library (C ABI for games) and the
# game host's Steam calls (which need Steam itself); gamehost's own parts count.
COV_IGNORE   ?= (crates/proto/|crates/fakecm/|crates/fakecdn/|crates/fakecloud/|apps/steamcli/src/main.rs|crates/steamclient/|crates/gamehost/src/(steam|ugc|workshop|inventory|input_config|servers|gameserver)\.rs)
# CPUs of the release binaries (each <arch>-unknown-linux-musl).
ARCHES       ?= x86_64 aarch64
VERSION      := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

DOCKER_RUN = docker run --rm $(DOCKER_TTY) \
	-u $(shell id -u):$(shell id -g) \
	-v "$(CURDIR)":/src \
	-v "$(CARGO_VOLUME)":/cargo \
	-e CARGO_TERM_COLOR=always \
	-e RUST_LOG \
	-e STEAMCLI_LIVE \
	$(IMAGE)
DOCKER_TTY := $(shell [ -t 0 ] && echo -it)
IMAGE_DEP  := $(if $(NO_IMAGE_BUILD),,image)

.PHONY: image check fmt fmt-fix clippy test test-aarch64 cov deny build package \
	version notes shell run clean

image:
	docker build -q --target toolchain -t $(IMAGE) . >/dev/null

check: fmt clippy test deny

fmt: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo fmt --all -- --check

fmt-fix: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo fmt --all

clippy: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo clippy --workspace --all-targets --locked -- -D warnings

test: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo test --workspace --locked

cov: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo llvm-cov --workspace --locked \
		--ignore-filename-regex '$(COV_IGNORE)' --fail-under-lines $(COV_MIN)

deny: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo deny --locked check

test-aarch64: $(IMAGE_DEP)
	$(DOCKER_RUN) scripts/cross-test.sh aarch64-unknown-linux-musl

build: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo zigbuild --release --locked -p steamcli \
		$(foreach a,$(ARCHES),--target $(a)-unknown-linux-musl)
	mkdir -p dist
	$(foreach a,$(ARCHES),cp target/$(a)-unknown-linux-musl/release/steamcli dist/steamcli-$(a)-linux-musl;)
	# The steamclient.so games load (`steamcli game run`), against glibc 2.17 like
	# Steam's runtimes; each named for the ~/.steam/sdk* folder it is loaded from:
	# sdkarm64 (Proton ARM64), sdk64 and sdk32 (x86 Linux games and Proton x86).
	$(DOCKER_RUN) cargo zigbuild --release --locked -p steamclient \
		--target aarch64-unknown-linux-gnu.2.17 --target x86_64-unknown-linux-gnu.2.17 \
		--target i686-unknown-linux-gnu.2.17
	cp target/aarch64-unknown-linux-gnu/release/libsteamclient.so dist/steamclient-sdkarm64.so
	cp target/x86_64-unknown-linux-gnu/release/libsteamclient.so dist/steamclient-sdk64.so
	cp target/i686-unknown-linux-gnu/release/libsteamclient.so dist/steamclient-sdk32.so

# On the host (tar, sha256sum): the binaries from `make build`, or from
# CI artifacts put in dist/. Archives are reproducible (sorted, fixed
# owner and times).
package:
	@test -n "$(VERSION)" || { echo "no version in Cargo.toml" >&2; exit 1; }
	rm -rf dist/pkg dist/*.tar.gz dist/SHA256SUMS
	$(foreach a,$(ARCHES),scripts/package.sh $(VERSION) $(a) &&) true
	cd dist && sha256sum *.tar.gz > SHA256SUMS

version:
	@echo $(VERSION)

# This version's section of CHANGELOG.md (the release notes).
notes:
	@awk '/^## /{on = ($$2 == "$(VERSION)")} on' CHANGELOG.md

shell: $(IMAGE_DEP)
	$(DOCKER_RUN) bash

run: $(IMAGE_DEP)
	$(DOCKER_RUN) $(CMD)

clean:
	rm -rf target dist
