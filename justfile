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

# The same steps as `just check`, but the Rust tests run once, under coverage.
# It also needs cargo-nextest, cargo-llvm-cov and the llvm-tools component,
# which `just setup` does not install.
# CI's form of `just check`.
check-ci: fmt lint typecheck test-frontend test-screenshots build-web test-rust-ci test-doc clippy
    @echo "all CI gates passed"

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

# Writes reports/junit.xml and reports/coverage.xml. Old reports are removed
# first, so none is read as this run's. `--ignore-run-fail` writes the coverage
# report but exits 0 when tests fail, so the JUnit counts on the last line
# decide. A build failure stops at the cargo line.
# `test-rust` for CI, with test and coverage reports.
test-rust-ci:
    mkdir -p reports
    rm -f target/nextest/ci/junit.xml reports/junit.xml reports/coverage.xml
    cargo llvm-cov nextest --workspace --all-features --locked --offline --profile ci --ignore-run-fail --cobertura --output-path reports/coverage.xml
    cp target/nextest/ci/junit.xml reports/junit.xml
    ! grep -qE '<testsuites[^>]* (failures|errors)="[1-9]' reports/junit.xml

# nextest does not run doctests, so CI runs them here.
test-doc:
    cargo test --workspace --all-features --locked --offline --doc

clippy:
    cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
    cargo clippy -p ninja-admin-contract --all-targets --locked --offline -- -D warnings

# Run the hub with its UI.
dev: build-web
    mkdir -p target
    cargo run --locked -p ninja-admin-hub -- --config config/hub.dev.toml
