export CARGO_TARGET_DIR := build
export CARGO_BUILD_JOBS ?= 8
export CEF_PATH ?= $(HOME)/.cache/hermit/cef

UNAME := $(shell uname -s)
CEF_MAC_DIR = $(lastword $(wildcard $(CEF_PATH)/*/cef_macos_*))

CEF_CODECS_DIR ?= $(HOME)/.cache/hermit/cef-codecs/158.0.7
CEF_CODECS_URL := https://github.com/anomalyco/cef-builds/releases/download/158.0.7%2Bg8900448%2Bchromium-158.0.8127.108/cef_binary_158.0.7%2Bg8900448%2Bchromium-158.0.8127.108_linux64_minimal.tar.bz2
CEF_CODECS_SHA256 := 660cb52d5e8436c417173f503ef0ad0ebbb68bac2bd95da28665da672d2d6ff8

.DEFAULT_GOAL := cef

.PHONY: fmt lint test build cef cef-codecs bench bench-login bundle

cef-codecs:
	@if [ -f "$(CEF_CODECS_DIR)/libcef.so" ]; then echo "codec-enabled CEF already in $(CEF_CODECS_DIR)"; exit 0; fi; \
	set -e; stage="$(CEF_CODECS_DIR).part"; rm -rf "$$stage"; mkdir -p "$$stage"; \
	curl -fsSL "$(CEF_CODECS_URL)" -o "$$stage/cef.tar.bz2"; \
	echo "$(CEF_CODECS_SHA256)  $$stage/cef.tar.bz2" | sha256sum -c -; \
	tar -xjf "$$stage/cef.tar.bz2" -C "$$stage" --strip-components=1; \
	mkdir -p "$(CEF_CODECS_DIR)"; cp -r "$$stage/Release/." "$$stage/Resources/." "$(CEF_CODECS_DIR)/"; \
	rm -rf "$$stage"; \
	echo "codec-enabled CEF installed; run the helper with HERMIT_CEF_DIR=$(CEF_CODECS_DIR)"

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
ifeq ($(UNAME),Darwin)
	bash scripts/bundle-macos.sh build/debug "$(CEF_MAC_DIR)"
endif

bundle:
	bash scripts/bundle-macos.sh build/$(or $(PROFILE),debug) "$(CEF_MAC_DIR)"

bench: build
	cargo run -p hermit-mcp --example login_bench

bench-login: bench
