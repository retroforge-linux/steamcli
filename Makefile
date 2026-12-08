# All builds run in Docker (see Dockerfile); nothing Rust is needed on the host.
#
#   make check      fmt, clippy, tests, cargo-deny
#   make cov        tests with coverage (fails under COV_MIN % lines)
#   make build      static x86_64 musl binary into dist/
#   make shell      a shell in the toolchain container
#   make run CMD=…  any command in the toolchain container
#
# CARGO_VOLUME may be a named volume (default) or a host path (CI cache).
# NO_IMAGE_BUILD=1 skips `docker build` when the image already exists (CI).

IMAGE        ?= steamcli-toolchain
CARGO_VOLUME ?= steamcli-cargo
# Ratchet: the copied network code (net, auth) has no tests upstream. Phase 1
# adds a fake CM server; raise this to 80 at the end of phase 1.
COV_MIN      ?= 60
# Generated protobuf code and the CLI entry point aren't counted.
COV_IGNORE   ?= (crates/proto/|apps/steamcli/src/main.rs)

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

.PHONY: image check fmt fmt-fix clippy test cov deny build shell run clean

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

build: $(IMAGE_DEP)
	$(DOCKER_RUN) cargo zigbuild --release --locked -p steamcli --target x86_64-unknown-linux-musl
	mkdir -p dist
	cp target/x86_64-unknown-linux-musl/release/steamcli dist/steamcli-x86_64-linux-musl

shell: $(IMAGE_DEP)
	$(DOCKER_RUN) bash

run: $(IMAGE_DEP)
	$(DOCKER_RUN) $(CMD)

clean:
	rm -rf target dist
