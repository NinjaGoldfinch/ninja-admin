# Admin panel: plan and handoff

One hub and one web UI that show every repository, service and host the owner
runs, and that start deploys and releases through the pipeline that already
exists. This document is the starting point for the panel's own repository. It
holds the decisions so far, the architecture, a draft of the service contract
and the ordered task list.

`ninja-panel` is a **working name** for the repository and the hub binary. The
owner has not chosen the name. Every other name for something that does not
exist yet (a crate, a route, a table) is a proposal until the code exists. When
the code disagrees with this document, the code is right and the document is
corrected.

## How to use this document

- The first agent session does task **P0-01 only**: it turns this document into
  the repository's own documents. The prompt for that session is at the end.
- After P0-01, the task list lives in `docs/IMPLEMENTATION_PLAN.md` in the new
  repository and this file is no longer the source of truth.
- Statuses are kept apart on purpose: **Agreed** (the owner said yes),
  **Proposed** (recommended, not yet confirmed) and **Open** (the owner must
  choose). Do not treat a Proposed line as decided. If a task depends on an Open
  or Proposed line, say so in the plan you propose and stop at the plan gate.
- British spelling, as in the other repositories.

## Decisions

| # | Decision | Status |
|---|---|---|
| D1 | The universal part is a small HTTP and JSON admin contract that any language can implement. The panel speaks only that contract and a few collectors. | Agreed |
| D2 | Live data reaches the browser over one multiplexed SSE stream from the hub. Commands are ordinary POSTs. WebSockets are used only if an interactive console is ever added. | Agreed |
| D3 | The browser talks only to the hub. The hub keeps the last known state of every source, so a restarting service shows as stale and not blank. | Agreed |
| D4 | The hub and every service's admin listener are reachable only over Tailscale. Admin routes are served on a separate listener bound to the tailnet interface, never on the public port. | Agreed |
| D5 | Hub to service calls carry a static bearer token per service, with separate `read` and `act` scopes, on top of the tailnet. | Agreed |
| D6 | The owner signs in to the hub with a passkey. Sessions are server-side with a 30-day sliding expiry. Destructive actions ask for a fresh passkey check. | Proposed |
| D7 | Cloudflare and R2 summaries come from one collector in the hub that reads Cloudflare's GraphQL Analytics API with an analytics-read token. The hub never holds a key that can read objects. Each service keeps its own R2 keys. | Agreed |
| D8 | The hub is Rust (axum, tokio, rusqlite) and ships as one static binary. The UI is Svelte 5 with Vite and Tailwind 4, built to static files and embedded in the binary. | Proposed |
| D9 | The panel is a new repository. It reads host metrics from `ninja-ingest` and does not collect them again. | Proposed |
| D10 | Deploys stay in `ninja-actions`. The panel dispatches each repository's `deploy.yml` and follows the run. The hub holds no deploy SSH key. | Proposed |
| D11 | `ninja-monitor` stays read-only. Every privileged change on a host goes through `ninja-deploy`. | Proposed |
| D12 | Tagged releases move from the factory to the panel once the read-only views work. The factory keeps its own self-deploy. | Proposed |
| D13 | The plan for `ninja-proxmox` becomes a module of the hub instead of a separate control plane. | Proposed |
| D14 | The Discord status bot and the test-results view are hub modules, not repositories. | Proposed |

### Open, for the owner

| # | Question | Recommendation | Blocks |
|---|---|---|---|
| O1 | Repository name and visibility. | None given. | P0-01 |
| O2 | Which box runs the hub. It holds a GitHub App key and a Cloudflare token and has no public face. | A Proxmox container at home, as the factory has. `ngf-mon-syd1` is a shared staging box. | P1-08 |
| O3 | Confirm D8, the language. | Rust and TypeScript. | P0-02 |
| O4 | Who approves a production deploy. | Keep GitHub's environment approval and link to it from the panel. | P2-04 |
| O5 | Whether the hub may create release tags. The owner's tags are SSH-signed and made locally; the REST API cannot sign. | Keep tagging local: the panel shows the command and continues when the tag appears. | P3-03 |
| O6 | Who opens the version-bump pull request for repositories the factory does not manage. | A `release-prep.yml` workflow in each repository, dispatched by the panel, using a GitHub App token so that CI runs on the pull request. | P3-05 |

## Architecture

```mermaid
flowchart TD
    UI["Panel UI in the browser"] -->|"one SSE stream, POST for actions"| HUB["Hub"]
    HUB --> GH["GitHub API"]
    HUB --> CF["Cloudflare Analytics API"]
    HUB --> ING["ninja-ingest"]
    HUB -->|"admin contract, over Tailscale"| SVC["Services that implement the contract"]
    HUB -->|"admin contract, over Tailscale"| ADP["Adapters for software that cannot be changed"]
    GH -->|"deploy.yml on the Proxmox runner"| ND["ninja-deploy on each host"]
```

### Parts

| Part | Job |
|---|---|
| Hub | One process. Runs the collectors, keeps the last known state and rollups in SQLite, serves the UI, the JSON API and the SSE stream, checks sign-in, writes the audit log. |
| GitHub collector | Repositories, default-branch CI, open pull requests, releases, deployments, commit statuses and workflow runs. Dispatches `deploy.yml` from P2. |
| Contract poller | Calls `/admin/v1/status` and `/metrics` on each registered service and follows `/events` where a service offers it. |
| Ingest reader | Reads per-host and per-service CPU, RAM and disk from `ninja-ingest`. Its routes today are `/hosts`, `/hosts/{host}/stats`, `/hosts/{host}/history`, `/hosts/{host}/alerts` and `/stats`. |
| Cloudflare collector | R2 storage, operations and bandwidth per bucket, and request summaries per zone (P4). |
| Adapters | Small shims that speak the contract for software that cannot be changed, for example the Minecraft server over RCON. Not scheduled yet. |

### What the hub stores

One SQLite file. Proposed tables:

- `snapshots`: the last value from each source, with when it was fetched.
- `rollups`: hourly and daily summaries, kept because Cloudflare keeps analytics
  for a limited time.
- `audit`: one row for every action, refused or allowed.
- `sessions` and `passkeys`.
- `notifications`: an outbox for Discord lines, with a unique event key so that
  a retry never sends twice.

### What the hub never holds

- A deploy SSH key. Hosts are changed only by `ninja-deploy`, called by the
  runner.
- An R2 or B2 key that can read or list objects.
- A token that can write code. The GitHub App has no `Contents: write` unless O5
  is answered yes.

### Collection intervals (proposed)

| Source | Interval |
|---|---|
| Service status over the contract | 5 to 10 seconds |
| GitHub runs in progress | 5 seconds while a run the panel started is live |
| GitHub releases, deployments, statuses, pull requests | 60 seconds |
| `ninja-ingest` | 30 seconds |
| Cloudflare analytics | 1 to 5 minutes, several datasets in one GraphQL request |

## The admin contract, version 1 (draft)

Base path `/admin/v1`, on the tailnet listener. Every request carries
`Authorization: Bearer <token>`. A token has `read`, or `read` and `act`.
Only `manifest` and `status` are required. Everything else is declared in
`capabilities`.

| Route | Scope | Purpose |
|---|---|---|
| `GET /manifest` | read | What the service is and what it offers. |
| `GET /status` | read | Health, version and dependency checks. |
| `GET /metrics` | read | Current values of the metrics the manifest declares. |
| `GET /events` | read | SSE stream of changes. Optional. |
| `POST /actions/{id}` | act | Run a declared action. Optional. |
| `GET /actions/runs/{run_id}` | read | Result of an action that did not finish at once. |
| `GET /config`, `PATCH /config` | read, act | Runtime settings. Optional. |

`GET /manifest`:

```json
{
  "contract": "1",
  "service": "riot-proxy",
  "version": "v2.12.0",
  "commit": "<sha>",
  "built_at": "2026-12-01T00:00:00Z",
  "capabilities": ["status", "metrics", "events", "actions"],
  "metrics": [
    { "id": "cache_entries", "label": "Cache entries", "kind": "gauge", "unit": "count" }
  ],
  "actions": [
    { "id": "cache.flush", "label": "Flush the cache", "danger": "confirm", "params": { "type": "object", "properties": {} } }
  ]
}
```

`GET /status`:

```json
{
  "state": "ok",
  "version": "v2.12.0",
  "started_at": "2026-12-01T00:00:00Z",
  "checks": [ { "id": "database", "state": "ok", "detail": "" } ]
}
```

`state` is `ok`, `degraded` or `down`.

Rules:

- **The manifest drives the UI.** The panel draws metric tiles, action buttons
  and forms from it. A new service needs no change to the panel.
- **Actions are safe to repeat.** The body is
  `{ "params": {}, "request_id": "<uuid>" }`. A repeat of one `request_id`
  returns the first result. An action answers `200` with its result or `202`
  with a `run_id`.
- **`danger`** is `none`, `confirm` or `step_up`. The hub asks for a fresh
  passkey check before it calls a `step_up` action.
- **Events.** Each SSE event has an `id` that only grows. A client resumes with
  `Last-Event-ID`. The server sends a comment line every 15 seconds so that an
  idle connection is not dropped.
- **Compatibility.** Within version 1, changes only add fields. A client ignores
  a field it does not know. A server refuses a request field it does not know.
- **Errors** are JSON: `{ "error": { "code": "...", "message": "..." } }`.

Services already have routes that overlap. `riot-proxy` serves `/healthz`,
`/readyz`, `/status`, `/v1/admin/info`, `/v1/admin/recent` and
`/v1/admin/metrics`. Its contract task maps these and does not duplicate them.

## The hub's API for the UI

Under `/api`, described by an OpenAPI document that the hub generates (as
`riot-proxy` does with `utoipa`). The UI's TypeScript types are generated from
it and a gate step fails when they are out of date.

- `GET /api/stream` is the one SSE stream. It sends a full snapshot on connect,
  then changes, each tagged with a topic (`repos`, `services`, `deploys`,
  `hosts`, `storage`).
- Read routes: `/api/repos`, `/api/services`, `/api/services/{name}`,
  `/api/deploys`, `/api/hosts`, `/api/audit`.
- Write routes arrive in P2 and P3 and each writes an audit row.

## Security

- **Network.** The hub and all admin listeners are on the tailnet only.
  Tailscale ACLs let the owner's devices reach the hub and only the hub reach
  the admin ports.
- **Sign-in.** Passkey, then a server-side session in an `HttpOnly`, `Secure`,
  `SameSite=Strict` cookie. Thirty days of sliding expiry and an absolute cap.
  The SSE stream uses the same cookie. When the session ends the stream answers
  `401` and the UI goes to sign-in and does not retry in a loop.
- **Step-up.** Deploying to production, any `step_up` action and any change to
  the hub's own settings ask for a passkey check made in the last ten minutes.
- **Service tokens.** One per service, hashed where the service stores it,
  rotated by hand.
- **Secrets.** Read from a root-owned environment file into memory. Never in the
  repository, the config file, a log line or the audit log, not even partly.
  Examples use obvious placeholders such as `<ACCOUNT_ID>`.
- **Audit.** Every write route records who, what, the request, and whether it
  was refused.

## Deploys and releases through the existing pipeline

The panel adds no second way to change a host.

1. **Reading.** Latest version from GitHub releases. Whether it passed staging
   from the `staging/smoke` commit status. What is live per environment from
   GitHub deployments and `prod/deployed`. What a service really runs from the
   `version` in its contract `status`. `ninja-deploy` also writes
   `/srv/<service>/live.json` on the host; `ninja-monitor` does not report that
   file today, and having it do so is a proposal for that repository.
2. **Deploying.** The hub applies the same checks as `tools/ngf-deploy` in
   `ninja-actions` (nothing to do if the version is live or a run is in
   progress; refuse production unless the version passed staging or was live in
   production before). It then dispatches `deploy.yml` with `env` and `version`
   and follows the run. A rollback is a deploy of an older version.
3. **Releasing.** A release page shows the commits since the last stable tag,
   the state of CI and the version file. It refuses before a tag exists if the
   tag would not match the version file. The tag itself follows O5.

## Repository layout and conventions (proposed)

```text
crates/contract/     contract types, and an optional axum router for Rust services
crates/hub/          the hub binary
web/                 Svelte 5, Vite, Tailwind 4, ninja-design tokens; built to web/dist
fixtures/            recorded GitHub, Cloudflare, ingest and contract responses
config/              services.example.toml
docs/                CONTRACT.md, ARCHITECTURE.md, DECISIONS.md, IMPLEMENTATION_PLAN.md
.github/workflows/   ci.yml, release.yml, deploy.yml
justfile  CLAUDE.md  README.md  rust-toolchain.toml
```

- **The gate is `just check`.** `just setup` installs what it needs, with
  network. `just check` then runs with no network. Model both on
  `kage-recorder`'s `justfile`, which runs lint, type checks, Vitest, screenshot
  tests, a contract check, Rust tests and clippy. CI calls `just check`.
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

`config/services.example.toml`:

```toml
[[service]]
name = "riot-proxy"
repo = "NinjaGoldfinch/riot-proxy"
ingest_host = "ngf-prod-syd1"
admin_url = "http://<tailnet-name>:<port>/admin/v1"   # omitted until the service implements the contract
deploy = { workflow = "deploy.yml", environments = ["staging", "prod"] }
```

---

# Implementation plan

## How to use this plan

- **A task is one heading with boxes under it.** One task per branch and per
  pull request. Tick its boxes in the same change that completes them.
- **A box is done when it is true on `main`**, behind the gate.
- Tasks are in the order they should be done. **After** names the tasks that
  must be merged first.
- **Checked by** says what proves the task:
  - **the gate**: `just check`, on any machine, including the factory's.
  - **CI**: something only a workflow run shows.
  - **the owner**: a real token, host, passkey or deploy. These end a milestone
    and are where an unattended run stops.
- If a task cannot be done as written, or the code disagrees with it, say so in
  the plan you propose. Do not quietly pick one.

The task text is the same for every task:

```text
Implement task <ID>, <title>, of docs/IMPLEMENTATION_PLAN.md.

Read CLAUDE.md, "How to use this plan" in that document, and task <ID> first.
Do task <ID> only. Its boxes are what the tests must prove: one test or more
per box. Tick each box you meet in the same change. If the code differs from
what the task says, say so in your plan and propose the change; do not work
around it silently.
```

## Not for an agent

These need the owner, an account, a host or a decision.

- Creating the repository and choosing its name and visibility (O1).
- Answering O2 to O6 and moving a Proposed decision to Agreed.
- Creating the hub's GitHub App and installing it. Proposed permissions:
  Metadata, Contents, Pull requests, Checks, Commit statuses and Deployments
  read; Actions read and write.
- Creating the Cloudflare API token with analytics read only.
- Joining hosts to the tailnet and writing the ACLs.
- Registering the hub on its host with `infra/deploy-host-setup.sh` and
  `infra/deploy-host-add.sh` from `ninja-actions`, and creating the `staging`
  and `prod` environments with their variables and secrets.
- Enrolling the first passkey.
- A tag ruleset on each repository that limits who may create a `v*` tag.
- Adding the repository to the factory as a project, with
  `ideas.docs: [docs/IMPLEMENTATION_PLAN.md]` and the plan gate required.

## Not scheduled

No boxes, so the factory does not offer them.

- **Contract adoption in each service.** `riot-proxy`, `ninja-monitor`,
  `ninja-docs` and the factory each gain `/admin/v1/manifest` and `/status` in
  their own repository, using `crates/contract`. Each is a task in that
  repository's plan.
- **Adapters**, starting with the Minecraft server.
- **The Proxmox module** (D13), from the plan in `ninja-proxmox`.
- **The Discord status bot** as a hub module (D14).
- **Deploys without GitHub.** The hub as a second client of `ninja-deploy`, with
  its own forced-command key, sending only a service name and a version.
- **Backblaze B2** as a second storage provider, if `kage-api` uses it.
- **An interactive console** over WebSockets.

---

# P0: the repository and its gate

Run attended, with the plan gate on.

## P0-01 The documents

Read: this document. After: nothing. Checked by: the owner.

Turn this document into the repository's own documents. Write no application
code. Keep Agreed, Proposed and Open apart exactly as they are here.

- [ ] `CLAUDE.md` holds the commands, the conventions from "Repository layout
      and conventions", and the security rules that are part of the design.
- [ ] `docs/CONTRACT.md` holds the contract draft, marked as a draft.
- [ ] `docs/ARCHITECTURE.md` holds the parts, what the hub stores, what it never
      holds, the hub's API and the security section, with the diagram as a
      Mermaid block.
- [ ] `docs/DECISIONS.md` holds D1 to D14 and O1 to O6, one short record each,
      with status.
- [ ] `docs/IMPLEMENTATION_PLAN.md` holds this plan from "How to use this plan"
      onward, with this task's boxes ticked.
- [ ] `README.md` says in a few lines what the panel is and that it is not
      built yet.

## P0-02 The workspace and the gate

Read: `kage-recorder`'s `justfile` and `CLAUDE.md`; `riot-proxy`'s
`rust-toolchain.toml`. After: P0-01, O3. Checked by: the gate.

- [ ] A Cargo workspace with `crates/contract` and `crates/hub`, and a `web/`
      package, each with one trivial passing test.
- [ ] `rust-toolchain.toml` pins an exact version.
- [ ] `just setup`, `just check` and `just dev` exist. `just check` runs
      formatting checks, lint, type checks, the frontend tests, the Rust tests
      and clippy with warnings as errors.
- [ ] `just check` needs no network once `just setup` has run.
- [ ] `CLAUDE.md` names `just check` as the gate.

## P0-03 CI

Read: `ninja-actions/README.md` ("Report contract"); `riot-proxy`'s `ci.yml`.
After: P0-02. Checked by: CI.

- [ ] `ci.yml` runs `just check` on pull requests and on `main`.
- [ ] Test results are reported through `ninja-actions`' `test-report` action,
      as `ninja-monitor`'s `ci.yml` does.
- [ ] Actions are pinned as the other repositories pin them.

## P0-04 The contract crate

Read: `docs/CONTRACT.md`. After: P0-02. Checked by: the gate.

- [ ] Types for the manifest, status, metrics, an action call, an action result,
      an event and the error body, with serde.
- [ ] One fixture file per type under `fixtures/contract/`, and a test that
      reads each and writes it back unchanged.
- [ ] A client ignores an unknown response field; a server type refuses an
      unknown request field. Both are tested.
- [ ] An optional `server` feature gives an axum router that serves `manifest`
      and `status` from a value the service supplies, and checks the bearer
      token and its scope.
- [ ] `docs/CONTRACT.md` is corrected wherever the types had to differ.

## P0-05 The hub skeleton

Read: `docs/ARCHITECTURE.md`; `ninja-monitor/ingest/src` for a small axum and
rusqlite service in the same style. After: P0-04. Checked by: the gate.

- [ ] The hub starts from a config file; an unknown key is an error that names
      the key.
- [ ] It opens one SQLite file and applies numbered migrations in order.
- [ ] `/healthz` and `/readyz` answer, and `/readyz` reports the version.
- [ ] `--version` prints the version, and the release build embeds the commit.
- [ ] The hub serves its own `/admin/v1/manifest` and `/status` through
      `crates/contract`.
- [ ] Secrets come from the environment file only and are never logged. A test
      proves a secret value does not appear in the log output.

## P0-06 The web skeleton

Read: `ninja-design`'s `README.md` and `tokens/`; `ninja-docs` for how it embeds
assets with `include_dir`. After: P0-05. Checked by: the gate.

- [ ] `web/` is Svelte 5 with Vite and Tailwind 4, and takes its colours, type
      and spacing from `ninja-design`'s tokens.
- [ ] `just check` builds it to static files and the hub binary embeds and
      serves them. No Node runtime is needed to run the hub.
- [ ] One empty shell page with the navigation: Repositories, Services,
      Deploys, Hosts, Storage, Audit.
- [ ] A screenshot test covers the shell, in the way `kage-recorder`'s gate
      does.

## P0-07 Fixtures and fakes

Read: `docs/ARCHITECTURE.md` ("Parts"). After: P0-05. Checked by: the gate.

- [ ] A trait for each outside system: GitHub, a contract service,
      `ninja-ingest`, Cloudflare. The hub depends on the traits only.
- [ ] A fake for each that answers from files under `fixtures/`.
- [ ] `fixtures/README.md` says how a fixture is recorded and that it must hold
      no token, account id or private address.
- [ ] A test fails if anything in the test suite opens a network connection.

## P0-08 Release and deploy workflows

Read: `ninja-monitor`'s `release.yml` and `deploy.yml`; `ninja-actions/README.md`
("Deploys"). After: P0-06. Checked by: CI.

- [ ] `release.yml` refuses a tag that does not match the workspace version.
- [ ] It builds a static musl binary and publishes
      `<name>-x86_64-linux.tar.gz` with one top-level directory holding the
      binary and `version.json`, and a checksums file.
- [ ] `deploy.yml` deploys through `NinjaGoldfinch/ninja-actions/deploy@v1`
      with `env` and `version` inputs, as the other repositories do.
- [ ] A pull request that touches `release.yml` runs the build and publishes
      nothing.

---

# P1: read-only

The first unattended run. Nothing here can change anything outside the hub.

## P1-01 The GitHub collector

Read: `crates/hub` fakes; `ninja-actions/tools/ngf-deploy` for which GitHub
routes describe a deploy. After: P0-07. Checked by: the gate.

- [ ] It lists the repositories the App can see, with visibility, archived
      state, default branch and last push.
- [ ] For each it reads default-branch CI state, open pull requests and the
      latest release.
- [ ] For each configured service it reads deployments per environment and the
      `staging/smoke` and `prod/deployed` statuses of the latest releases.
- [ ] It stores each answer as a snapshot with its fetch time and keeps the old
      one when a fetch fails.
- [ ] It backs off when GitHub answers with a rate-limit status.

## P1-02 The stream

Read: `docs/ARCHITECTURE.md` (the hub's API). After: P1-01. Checked by: the
gate.

- [ ] `GET /api/stream` sends a full snapshot, then one event per change, each
      with a topic and an id that only grows.
- [ ] A client that reconnects with `Last-Event-ID` receives what it missed, or
      a fresh snapshot if that is too old.
- [ ] A comment line is sent every 15 seconds.
- [ ] A snapshot older than its source's interval times three is marked stale.

## P1-03 The repositories screen

Read: `web/` shell. After: P1-02. Checked by: the gate.

- [ ] One row per repository: name, visibility, archived, CI on the default
      branch, open pull requests, latest release, last push.
- [ ] Archived repositories are hidden until a filter shows them.
- [ ] The screen fills from the stream and updates without a reload.
- [ ] A screenshot test covers a mix of public, private and archived
      repositories.

## P1-04 The service registry and the contract poller

Read: `config/services.example.toml`; `crates/contract`. After: P1-02. Checked
by: the gate.

- [ ] Services are read from the config file; a service with no `admin_url` is
      listed and shown as "no contract yet".
- [ ] The poller calls `manifest` once and on a version change, and `status` on
      its interval.
- [ ] A service that stops answering becomes stale, then `down`, and keeps its
      last known status.
- [ ] The Services screen lists each service with state, version and when it
      was last seen.

## P1-05 The deploy board

Read: `ninja-actions/tools/ngf-deploy`. After: P1-01, P1-04. Checked by: the
gate.

- [ ] `GET /api/deploys` gives one row per service: latest release, staging
      version and smoke result, production version, any run in progress.
- [ ] A service whose production version is older than its latest release that
      passed staging is marked "behind".
- [ ] A service whose contract `status` reports a version that differs from
      GitHub's deployment history is marked "mismatch". A service with no
      contract yet is never marked.
- [ ] The Deploys screen shows the board and has no buttons yet.

## P1-06 Hosts

Read: `ninja-monitor/ingest/README.md` and `ingest/src/api.rs`. After: P1-02.
Checked by: the gate.

- [ ] The ingest reader lists hosts and reads each host's current stats and
      alerts.
- [ ] The Hosts screen shows CPU, RAM and disk per host and per service.
- [ ] A host that has gone silent is shown as silent, with when it was last
      heard.

## P1-07 Sign-in

Read: `docs/ARCHITECTURE.md` (Security). After: P1-02, D6 agreed. Checked by:
the gate, then the owner with a real passkey.

- [ ] Every `/api` route and the stream refuse a request with no valid session.
- [ ] Passkey registration is open only while no passkey exists, or from a
      signed-in session.
- [ ] Sessions are server-side, slide for 30 days, have an absolute cap and can
      be revoked.
- [ ] The cookie is `HttpOnly`, `Secure` and `SameSite=Strict`.
- [ ] When a session ends the stream answers `401` and the UI goes to sign-in.

## P1-08 First deploy of the hub

Read: `ninja-actions/README.md` ("Setting up a host"). After: P1-07, O2.
Checked by: the owner.

- [ ] The hub runs on its host from a release, deployed by `deploy.yml`.
- [ ] It is reachable over the tailnet only.
- [ ] The repositories, services, deploys and hosts screens show real data.

---

# P2: deploys

## P2-01 The audit log and step-up

Read: `docs/ARCHITECTURE.md` (Security). After: P1-07. Checked by: the gate.

- [ ] Every write route records who, what, the request and the outcome, allowed
      or refused.
- [ ] A route marked step-up refuses a session whose last passkey check is
      older than ten minutes.
- [ ] The Audit screen lists the rows, newest first.
- [ ] No secret value can reach an audit row; a test proves it.

## P2-02 Deploy checks

Read: `ninja-actions/tools/ngf-deploy` and its test. After: P1-05. Checked by:
the gate.

- [ ] A deploy is refused when that version is already live in that
      environment, or a run for that environment is in progress.
- [ ] A production deploy is refused unless the version has `staging/smoke` or
      `prod/deployed` at success.
- [ ] Each refusal names its reason, and the reasons match `ngf-deploy`'s.
- [ ] A break-glass deploy needs a written reason and a step-up check.

## P2-03 Dispatch and follow

Read: GitHub's workflow dispatch route (see Sources). After: P2-01, P2-02.
Checked by: the gate.

- [ ] `POST /api/deploys` dispatches the service's `deploy.yml` with `env` and
      `version`, asking for the run's details in the response.
- [ ] The hub follows the run and publishes each state on the stream: queued,
      waiting for approval, deploying, live, failed, rolled back.
- [ ] A repeat of one `request_id` starts nothing new.
- [ ] A dispatch that GitHub refuses is reported and audited, not retried.

## P2-04 The deploy button

Read: P2-03's routes. After: P2-03, O4. Checked by: the gate.

- [ ] Each row offers Deploy to staging and Deploy to production where the
      checks allow, and says why where they do not.
- [ ] A run waiting for approval shows a link to it on GitHub.
- [ ] A rollback offers the versions still on the host.
- [ ] Screenshot tests cover a row in each state.

## P2-05 Discord lines

Read: the factory's `src/factory/notify.py` for the outbox pattern. After:
P2-03. Checked by: the gate.

- [ ] A deploy that goes live, fails or rolls back queues one line in the
      outbox, keyed so that it is sent once.
- [ ] The sender retries with a pause and never blocks a deploy.
- [ ] The webhook address is a secret and never appears in a log or audit row.

## P2-06 A real deploy

After: P2-04. Checked by: the owner.

- [ ] `ninja-monitor` is deployed to staging from the panel.
- [ ] One service is deployed to production from the panel, approved on GitHub.
- [ ] A rollback from the panel restores the previous version.

---

# P3: releases

## P3-01 Release rules

Read: the factory's `src/factory/release.py`, its tests, and "Tagged releases"
in the factory's `docs/ARCHITECTURE.md`. After: P2-01. Checked by: the gate.

- [ ] A release names a commit on the default branch whose checks are all
      green.
- [ ] The version must match the project's tag pattern and be higher than the
      latest stable tag.
- [ ] An existing tag is never moved or deleted.
- [ ] Only stable tags are listed, so pre-release tags do not count toward any
      limit.

## P3-02 The version-file check

Read: `riot-proxy`'s `release.yml` and `kage-recorder`'s `ci.yml` (it has no
`release.yml`; its tag build is in `ci.yml`) for the check each makes after the
tag. After: P3-01. Checked by: the gate.

- [ ] Each service names its version file and how to read it (`Cargo.toml`,
      `package.json`).
- [ ] A release is refused before any tag exists when the tag would not match
      the version file at that commit.

## P3-03 The release page

After: P3-02, O5. Checked by: the gate.

- [ ] It shows the commits since the last stable tag, the state of CI and the
      version file's value.
- [ ] If O5 is "local", it shows the exact tag command and moves on when the
      tag appears on GitHub.
- [ ] Release notes typed here are kept and added to the GitHub release once CI
      has created it.

## P3-04 Following a release

After: P3-03. Checked by: the gate.

- [ ] The page follows the release workflow to the published assets, then the
      staging deploy and its smoke result.
- [ ] "Deploy to production" is offered only after staging passed.
- [ ] A failed build or smoke test is shown with a link to the run.

## P3-05 The bump pull request

After: P3-03, O6. Checked by: the owner. The workflow itself lands in each
service's repository.

- [ ] The panel can start the version-bump pull request for a service and shows
      its state.
- [ ] The release page waits for that pull request to be merged and green.

## P3-06 The factory hands releases over

After: P3-04. Checked by: the owner. The change lands in `agent-factory`.

- [ ] One release of `kage-recorder` and one of another service are made from
      the panel.
- [ ] `release.enabled` is false in the factory's project files.

---

# P4: Cloudflare and storage

## P4-01 The storage shape and the Cloudflare client

Read: Cloudflare's R2 metrics page (see Sources). After: P0-07. Checked by: the
gate.

- [ ] One storage record shape: provider, bucket, bytes, objects, operations,
      egress, period.
- [ ] A Cloudflare client behind its trait that sends one GraphQL request for
      several datasets, with recorded fixtures.
- [ ] It stays inside the query limit and backs off when refused.

## P4-02 R2 summaries

After: P4-01. Checked by: the gate.

- [ ] The collector reads storage, operations and bandwidth per bucket.
- [ ] It writes hourly and daily rollups and never lists a bucket's objects.
- [ ] A fetch that fails keeps the last values and marks them stale.

## P4-03 Request summaries

After: P4-01. Checked by: the gate.

- [ ] The collector reads requests, bytes and status classes per zone.
- [ ] It writes hourly and daily rollups.

## P4-04 The storage and traffic screens

After: P4-02, P4-03. Checked by: the gate, then the owner with the real token.

- [ ] Storage shows each bucket's size, object count and operations, with a
      trend from the rollups.
- [ ] Traffic shows each zone's requests and bytes, with a trend.
- [ ] Screenshot tests cover both from fixtures.

---

## Sources

External facts used above, with the date each was checked. Re-check before
relying on one.

| Fact | Source | Checked |
|---|---|---|
| The workflow dispatch route can return the new run's details with `return_run_details`. | https://github.blog/changelog/2026-02-19-workflow-dispatch-api-now-returns-run-ids | 2026-12-09 |
| The "create a tag object" route takes a name, message, object, type and tagger, and no key or signature. | https://docs.github.com/en/rest/git/tags | 2026-12-09 |
| Only a required reviewer can approve a pending deployment through the API. | GitHub REST, "Review pending deployments for a workflow run". Unverified against the primary page. | 2026-12-09 |
| R2 analytics datasets: `r2StorageAdaptiveGroups`, `r2OperationsAdaptiveGroups`, `r2BandwidthUsageAdaptiveGroups`. | https://developers.cloudflare.com/r2/platform/metrics-analytics/ | 2026-12-08 |
| The GraphQL Analytics API allows 300 queries in five minutes by default. | https://developers.cloudflare.com/analytics/graphql-api/limits/ | 2026-12-08 |
| Tailscale node keys expire after 180 days by default; tagged devices do not expire. | https://tailscale.com/docs/features/access-control/key-expiry | 2026-12-08 |
| Cloudflare Access sessions can last up to one month; the default is 24 hours. | https://developers.cloudflare.com/cloudflare-one/identity/users/session-management | 2026-12-08 |

## The prompt for the first session

```text
Implement task P0-01, The documents, from the attached plan.

The repository is new and empty. Read the whole plan first. Do P0-01 only:
write CLAUDE.md, README.md and the four files under docs/ from the plan, and
write no application code. Keep the Agreed, Proposed and Open statuses exactly
as the plan has them, and do not decide an Open question. Use British
spelling. Add no AI attribution of any kind to a commit, pull request or
document. If the plan is unclear or contradicts itself, list the points in
your reply and do not guess.
```
