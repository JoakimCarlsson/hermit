export CARGO_TARGET_DIR := build
export CARGO_BUILD_JOBS ?= 8
export CEF_PATH ?= $(HOME)/.cache/hermit/cef

.PHONY: fmt lint test build cef bench bench-login

cef:
	cargo build -p cef-dll-sys

fmt:
	cargo fmt --all

lint: cef
	cargo fmt --all --check && cargo clippy --workspace --all-targets -- -D warnings

test: build
	cargo test --workspace

build: cef
	cargo build --workspace

bench: build
	cargo run -p hermit-mcp --example login_bench

bench-login: bench
