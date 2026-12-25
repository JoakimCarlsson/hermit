export CARGO_TARGET_DIR := build
export CARGO_BUILD_JOBS ?= 8
export CEF_PATH ?= $(HOME)/.cache/hermit/hermit-cef

UNAME := $(shell uname -s)
CEF_MAC_DIR = $(lastword $(wildcard $(CEF_PATH)/*/cef_macos_*))

.DEFAULT_GOAL := cef

.PHONY: fmt lint test build cef bench bench-login bundle

cef:
	bash scripts/fetch-cef.sh
	cargo build -p cef-dll-sys

fmt:
	cargo fmt --all

lint: cef
	cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings

test: build
	cargo test --workspace

build: cef
	cargo build --workspace
ifeq ($(UNAME),Darwin)
	bash scripts/bundle-macos.sh build/debug "$(CEF_MAC_DIR)"
endif

bundle:
	bash scripts/bundle-macos.sh build/$(or $(PROFILE),debug) "$(CEF_MAC_DIR)"

bench: build
	cargo run -p hermit-mcp --example login_bench

bench-login: bench
