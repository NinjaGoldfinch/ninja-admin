# CLAUDE.md

## What this repository is

One hub and one web UI that show every repository, service and host the owner
runs, and that start deploys and releases through the existing pipeline. The
documents are `docs/CONTRACT.md`, `docs/ARCHITECTURE.md`, `docs/DECISIONS.md`
and `docs/IMPLEMENTATION_PLAN.md`. `docs/PLAN_HANDOFF.md` is the original
handoff, kept for history. It is no longer the source of truth: the task list is
`docs/IMPLEMENTATION_PLAN.md` and the four docs files win.

## How to work

- Statuses are kept apart on purpose: **Agreed** (the owner said yes),
  **Proposed** (recommended, not yet confirmed) and **Open** (the owner must
  choose). Do not treat a Proposed line as decided. If a task depends on an Open
  or Proposed line, say so in the plan you propose and stop at the plan gate.
- When the code disagrees with a document, the code is right and the document is
  corrected.
- British spelling in prose. Copy identifiers exactly.
- The task text is the same for every task:

```text
Implement task <ID>, <title>, of docs/IMPLEMENTATION_PLAN.md.

Read CLAUDE.md, "How to use this plan" in that document, and task <ID> first.
Do task <ID> only. Its boxes are what the tests must prove: one test or more
per box. Tick each box you meet in the same change. If the code differs from
what the task says, say so in your plan and propose the change; do not work
around it silently.
```

## Commands

The machine must already have `just`, rustup 1.28 or newer, and Node 22.12 or
newer with npm. `just setup` does not install them.

- `just setup` installs the pinned Rust toolchain, fetches the Rust crates and
  runs `npm ci` in `web/`. It also installs Playwright's Chromium headless
  shell (`playwright install --only-shell chromium`). It needs network and runs
  once.
- `just check` is the gate. It runs formatting, lint, type checks, the frontend
  tests, the Linux-only screenshot test, a build of the UI to `web/dist`, the
  Rust tests and clippy with warnings as errors, and it needs no network once
  `just setup` has run. The UI is built before the Rust steps because the hub
  embeds it.
- `just check-ci` is what CI calls. It runs the steps of `just check`, except
  that the Rust tests run once, under `cargo llvm-cov nextest`, writing
  `reports/junit.xml` and `reports/coverage.xml`, and then the doctests run by
  themselves. It also needs cargo-nextest, cargo-llvm-cov and the llvm-tools
  component, which `just setup` does not install. `just check` stays the local
  and factory gate.
- `just screenshots` regenerates the reference image in `web/screenshots`.
  Review the PNG before you commit it.
- `just dev` builds the UI and runs the hub (`ninja-admin-hub`).
- `just --list` shows every recipe. Each step of `just check` also runs alone
  by its recipe name.

## Repository layout and conventions (proposed)

```text
crates/contract/     contract types, and an optional axum router for Rust services
crates/hub/          the hub binary
web/                 Svelte 5, Vite, Tailwind 4, ninja-design tokens; built to web/dist
fixtures/            recorded GitHub, Cloudflare, ingest and contract responses
config/              services.example.toml, hub.example.toml, hub.dev.toml
scripts/             release-*.sh, called by the release workflow
deploy/              proxmox-setup.sh, install-hub.sh and the hub's unit, config template and env example
docs/                CONTRACT.md, ARCHITECTURE.md, DECISIONS.md, IMPLEMENTATION_PLAN.md
.github/workflows/   ci.yml, release.yml, deploy.yml
justfile  CLAUDE.md  README.md  rust-toolchain.toml
```

- **The gate is `just check`.** `just setup` installs what it needs, with
  network. `just check` then runs with no network. Model both on
  `kage-recorder`'s `justfile`, which runs lint, type checks, Vitest, screenshot
  tests, a contract check, Rust tests and clippy. CI calls `just check-ci`.
- **Pinned toolchains.** `rust-toolchain.toml` pins an exact Rust version, as
  `riot-proxy` and `kage-recorder` do. No floating channel.
- **No network in tests.** Each outside system sits behind a trait with a fake
  that reads `fixtures/`. A test that needs a real token or a real host is not
  an agent's task.
- **Config files are validated and unknown keys are errors.**
- **Release shape.** A `.tar.gz` named `<name>-<arch>-linux.tar.gz` with one
  top-level directory holding the static binary and `version.json`, listed in a
  checksums file. This is the form `ninja-deploy` takes.
- **Commits and pull requests.** One task per branch and per pull request. No
  AI attribution of any kind in a commit, pull request, issue or document, as in
  the owner's other repositories. The owner signs and merges.
- **Dependencies.** Keep to what `docs/ARCHITECTURE.md` lists. Ask before adding
  one.

## Security rules that are part of the design

- Tailnet only. The hub and all admin listeners are on the tailnet. Admin routes
  are served on a separate listener bound to the tailnet interface, never on the
  public port (D4, Agreed).
- Each service has its own bearer token, with separate `read` and `act` scopes
  (D5, Agreed).
- Secrets are read from a root-owned environment file into memory. Never in the
  repository, the config file, a log line or the audit log, not even partly.
  Examples use obvious placeholders such as `<ACCOUNT_ID>`.
- Every write route records an audit row: who, what, the request, and whether it
  was refused.
- The hub never holds a deploy SSH key. Hosts are changed only by
  `ninja-deploy`, called by the runner.
- The hub never holds an R2 or B2 key that can read or list objects.
- The hub holds no long-lived token that can write code. For releases it holds
  one signing-only SSH key (ed25519). At release time it asks GitHub for a
  short-lived contents-write token for the one repository, uses it to create the
  tag and later to add the release notes, and drops it. For a version bump it
  asks for a short-lived token with contents and pull requests write on the one
  repository, uses it for the commit, the branch and the pull request, and
  drops it; it never merges.
- No network in tests.
- Passkey sign-in and step-up are part of the design (D6, Agreed on
  2026-12-15).
