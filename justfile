# `just check` is the only command a change must pass. Run `just setup` once
# first, with network. The machine must already have just, rustup 1.28 or
# newer, and Node 22.12 or newer with npm: `just setup` does not install them.

export NPM_CONFIG_UPDATE_NOTIFIER := "false"

default:
    just --list

# Install what the gate needs. Needs network. Run once.
setup: rust-toolchain rust-crates npm-install

rust-toolchain:
    rustup toolchain install --no-self-update

rust-crates:
    cargo fetch --locked

npm-install:
    npm --prefix web ci

# The gate. Needs no network once `just setup` has run.
check: fmt lint typecheck test-frontend test-rust clippy
    @echo "all gates passed"

fmt:
    cargo fmt --all --check

lint:
    npm --prefix web run check

typecheck:
    npm --prefix web run typecheck

test-frontend:
    npm --prefix web test

test-rust:
    cargo test --workspace --all-features --locked --offline

clippy:
    cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
    cargo clippy -p ninja-admin-contract --all-targets --locked --offline -- -D warnings

# Run the hub. P0-06 extends this.
dev:
    mkdir -p target
    cargo run --locked -p ninja-admin-hub -- --config config/hub.dev.toml
