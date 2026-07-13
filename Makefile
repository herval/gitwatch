.PHONY: help setup run build test install
.DEFAULT_GOAL := help

VERSION := $(shell sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
BIN := target/release/gitwatch
INSTALL_DIR := $(HOME)/.cargo/bin

help: ## list available commands (the default)
	@echo "gitwatch $(VERSION) - make <command>"
	@echo
	@grep -E '^[a-z-]+:.*##' $(MAKEFILE_LIST) | \
		awk -F':.*## ' '{printf "  %-9s %s\n", $$1, $$2}'

setup: ## check Rust and Git, then fetch dependencies
	@command -v cargo >/dev/null || { echo "Rust toolchain not found — install it from https://rustup.rs"; exit 1; }
	@command -v git >/dev/null || { echo "Git not found — install it with your system package manager"; exit 1; }
	cargo fetch --locked

run: ## build and run gitwatch (release)
	cargo run --release

build: ## build an optimized binary
	cargo build --release --locked

test: ## run formatting, lint, and test checks
	cargo fmt --check
	cargo clippy --all-targets -- -D warnings
	cargo test --locked

install: build ## install gitwatch into ~/.cargo/bin
	mkdir -p $(INSTALL_DIR)
	cp $(BIN) $(INSTALL_DIR)/gitwatch
	@echo "installed $(INSTALL_DIR)/gitwatch"
