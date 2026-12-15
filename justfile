# `just check` is the only command a change must pass. Run `just setup` once
# first, with network. The machine must already have just, rustup 1.28 or
# newer, and Node 22.12 or newer with npm: `just setup` does not install them.

export NPM_CONFIG_UPDATE_NOTIFIER := "false"

default:
    just --list

# Install what the gate needs. Needs network. Run once.
setup: rust-toolchain rust-crates npm-install playwright-browser

rust-toolchain:
    rustup toolchain install --no-self-update

rust-crates:
    cargo fetch --locked

npm-install:
    npm --prefix web ci

# Playwright's Chromium headless shell only, never a full Chromium.
playwright-browser:
    npm --prefix web run playwright:install

# The gate. Needs no network once `just setup` has run.
check: fmt lint typecheck test-frontend test-screenshots build-web test-rust clippy
    @echo "all gates passed"

fmt:
    cargo fmt --all --check

lint:
    npm --prefix web run check

typecheck:
    npm --prefix web run typecheck

test-frontend:
    npm --prefix web test

# Linux only: the reference image is the Linux render.
test-screenshots:
    {{ if os() == "linux" { "npm --prefix web run test:screenshots" } else { "echo 'screenshot tests skipped: Linux only'" } }}

# Regenerate the reference images in web/screenshots (Linux only).
screenshots:
    npm --prefix web run screenshots

# Set the workspace version and update Cargo.lock; never commits, tags or pushes.
bump-version version:
    bash scripts/bump-version.sh {{ quote(version) }}

# Build the UI that the hub embeds. Run before the Rust tests and clippy.
build-web:
    npm --prefix web run build

test-rust:
    cargo test --workspace --all-features --locked --offline

clippy:
    cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
    cargo clippy -p ninja-admin-contract --all-targets --locked --offline -- -D warnings

# Run the hub with its UI.
dev: build-web
    mkdir -p target
    cargo run --locked -p ninja-admin-hub -- --config config/hub.dev.toml
