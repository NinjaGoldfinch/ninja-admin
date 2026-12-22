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
- Creating the hub's GitHub App and installing it. The hub's everyday token asks
  for exactly seven permissions, all read-only: Metadata, Contents, Pull
  requests, Checks, Commit statuses, Deployments and Actions
  (`crates/hub/src/sources/github_app.rs`), and it refuses a token that grants
  more. The App itself gets Actions read and write (the other six stay
  read-only), so that the hub can ask for a separate token for one dispatch,
  narrowed to one repository and `actions: write`. The owner adds Actions write
  after P2-03 merges and accepts it on the installation.
- Creating the Cloudflare API token with analytics read only.
- Joining hosts to the tailnet and writing the ACLs.
- Registering the hub on its host with `infra/deploy-host-setup.sh` and
  `infra/deploy-host-add.sh` from `ninja-actions`, and creating the `prod`
  environment with its variables and secrets (the hub has no staging; see
  `docs/DEPLOY.md`).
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

- [x] `CLAUDE.md` holds the commands, the conventions from "Repository layout
      and conventions", and the security rules that are part of the design.
- [x] `docs/CONTRACT.md` holds the contract draft, marked as a draft.
- [x] `docs/ARCHITECTURE.md` holds the parts, what the hub stores, what it never
      holds, the hub's API and the security section, with the diagram as a
      Mermaid block.
- [x] `docs/DECISIONS.md` holds D1 to D14 and O1 to O6, one short record each,
      with status.
- [x] `docs/IMPLEMENTATION_PLAN.md` holds this plan from "How to use this plan"
      onward, with this task's boxes ticked.
- [x] `README.md` says in a few lines what the panel is and that it is not
      built yet.

## P0-02 The workspace and the gate

Read: `kage-recorder`'s `justfile` and `CLAUDE.md`; `riot-proxy`'s
`rust-toolchain.toml`. After: P0-01, O3. Checked by: the gate.

- [x] A Cargo workspace with `crates/contract` and `crates/hub`, and a `web/`
      package, each with one trivial passing test.
- [x] `rust-toolchain.toml` pins an exact version.
- [x] `just setup`, `just check` and `just dev` exist. `just check` runs
      formatting checks, lint, type checks, the frontend tests, the Rust tests
      and clippy with warnings as errors.
- [x] `just check` needs no network once `just setup` has run.
- [x] `CLAUDE.md` names `just check` as the gate.

## P0-03 CI

Read: `ninja-actions/README.md` ("Report contract"); `riot-proxy`'s `ci.yml`.
After: P0-02. Checked by: CI.

- [x] `ci.yml` runs `just check-ci` on pull requests and on `main`: the steps
      of `just check`, with the Rust tests run once, for the report.
- [x] Test results are reported through `ninja-actions`' `test-report` action,
      as `ninja-monitor`'s `ci.yml` does.
      The report holds the Rust tests only. The Vitest results are not in it
      yet, because that needs a dependency the owner has not agreed.
- [x] Actions are pinned as the other repositories pin them.

## P0-04 The contract crate

Read: `docs/CONTRACT.md`. After: P0-02. Checked by: the gate.

- [x] Types for the manifest, status, metrics, an action call, an action result,
      an event and the error body, with serde.
- [x] One fixture file per type under `fixtures/contract/`, and a test that
      reads each and writes it back unchanged.
- [x] A client ignores an unknown response field; a server type refuses an
      unknown request field. Both are tested.
- [x] An optional `server` feature gives an axum router that serves `manifest`
      and `status` from a value the service supplies, and checks the bearer
      token and its scope.
- [x] `docs/CONTRACT.md` is corrected wherever the types had to differ.

## P0-05 The hub skeleton

Read: `docs/ARCHITECTURE.md`; `ninja-monitor/ingest/src` for a small axum and
rusqlite service in the same style. After: P0-04. Checked by: the gate.

- [x] The hub starts from a config file; an unknown key is an error that names
      the key.
- [x] It opens one SQLite file and applies numbered migrations in order.
- [x] `/healthz` and `/readyz` answer, and `/readyz` reports the version.
- [x] `--version` prints the version, and the release build embeds the commit.
      The commit comes from `NINJA_ADMIN_HUB_COMMIT` at compile time and is
      `unknown` when unset.
- [x] The hub serves its own `/admin/v1/manifest` and `/status` through
      `crates/contract`.
- [x] Secrets come from the environment file only and are never logged. A test
      proves a secret value does not appear in the log output.

## P0-06 The web skeleton

Read: `ninja-design`'s `README.md` and `tokens/`; `ninja-docs` for how it embeds
assets with `include_dir`. After: P0-05. Checked by: the gate.

- [x] `web/` is Svelte 5 with Vite and Tailwind 4, and takes its colours and
      type from `ninja-design`'s tokens and its spacing from Tailwind's 4px
      `--spacing` unit, as `ninja-design`'s DESIGN.md sets out (ninja-design
      0.2.0 has no spacing token).
- [x] `just check` builds it to static files and the hub binary embeds and
      serves them. No Node runtime is needed to run the hub.
- [x] One empty shell page with the navigation: Repositories, Services,
      Deploys, Hosts, Storage, Audit.
- [x] A screenshot test covers the shell, in the way `kage-recorder`'s gate
      does.

## P0-07 Fixtures and fakes

Read: `docs/ARCHITECTURE.md` ("Parts"). After: P0-05. Checked by: the gate.

- [x] A trait for each outside system: GitHub, a contract service,
      `ninja-ingest`, Cloudflare. The hub depends on the traits only.
- [x] A fake for each that answers from files under `fixtures/`.
- [x] `fixtures/README.md` says how a fixture is recorded and that it must hold
      no token, account id or private address.
- [x] A test fails if any Rust source, build script or test in the workspace
      opens an outgoing connection, looks up a name, names an HTTP client or
      binds anything but loopback (the binary's own listeners excepted). It is
      a source check, not a sandbox: it does not see what a dependency or a
      spawned process does, and it does not cover the `web/` suites, which talk
      only to a local browser over loopback.

## P0-08 Release and deploy workflows

Read: `ninja-monitor`'s `release.yml` and `deploy.yml`; `ninja-actions/README.md`
("Deploys"). After: P0-06. Checked by: CI.

- [x] `release.yml` refuses a tag that does not match the workspace version.
- [x] It builds a static musl binary and publishes
      `<name>-x86_64-linux.tar.gz` with one top-level directory holding the
      binary and `version.json`, and a checksums file.
- [x] `deploy.yml` deploys through `NinjaGoldfinch/ninja-actions/deploy@v1`
      with `env` and `version` inputs, as the other repositories do.
- [x] A pull request that touches `release.yml` runs the build and publishes
      nothing.
- [x] `release.yml` sets `NINJA_ADMIN_HUB_COMMIT` and
      `NINJA_ADMIN_HUB_BUILT_AT`, and the job fails unless the built binary's
      `--version` shows the tagged commit.

---

# P1: read-only

The first unattended run. Nothing here can change anything outside the hub.

## P1-01 The GitHub collector

Read: `crates/hub` fakes; `ninja-actions/tools/ngf-deploy` for which GitHub
routes describe a deploy. After: P0-07. Checked by: the gate.

- [x] It lists the repositories the App can see, with visibility, archived
      state, default branch and last push.
- [x] For each it reads default-branch CI state, open pull requests and the
      latest release.
- [x] For each configured service it reads deployments per environment and the
      `staging/smoke` and `prod/deployed` statuses of the latest releases.
- [x] It stores each answer as a snapshot with its fetch time and keeps the old
      one when a fetch fails.
- [x] It backs off when GitHub answers with a rate-limit status.
- [x] The hub runs the collector against GitHub: an HTTPS transport with GitHub
      App sign-in behind `Transport`, started from `startup`.

## P1-02 The stream

Read: `docs/ARCHITECTURE.md` (the hub's API). After: P1-01. Checked by: the
gate.

- [x] `GET /api/stream` sends a full snapshot, then one event per change, each
      with a topic and an id that only grows.
- [x] A client that reconnects with `Last-Event-ID` receives what it missed, or
      a fresh snapshot if that is too old.
- [x] A comment line is sent every 15 seconds.
- [x] A snapshot older than its source's interval times three is marked stale.

## P1-03 The repositories screen

Read: `web/` shell. After: P1-02. Checked by: the gate.

- [x] One row per repository: name, visibility, archived, CI on the default
      branch, open pull requests, latest release, last push.
- [x] Archived repositories are hidden until a filter shows them.
- [x] The screen fills from the stream and updates without a reload.
- [x] A screenshot test covers a mix of public, private and archived
      repositories.

## P1-04 The service registry and the contract poller

Read: `config/services.example.toml`; `crates/contract`. After: P1-02. Checked
by: the gate.

- [x] Services are read from the config file; a service with no `admin_url` is
      listed and shown as "no contract yet".
- [x] The poller calls `manifest` once and on a version change, and `status` on
      its interval.
- [x] A service that stops answering becomes stale, then `down`, and keeps its
      last known status.
- [x] The Services screen lists each service with state, version and when it
      was last seen.

## P1-05 The deploy board

Read: `ninja-actions/tools/ngf-deploy`. After: P1-01, P1-04. Checked by: the
gate.

- [x] `GET /api/deploys` gives one row per service: latest release, staging
      version and smoke result, production version, any run in progress.
- [x] A service whose production version is older than its latest release that
      passed staging is marked "behind".
- [x] A service whose contract `status` reports a version that differs from
      GitHub's deployment history against any configured environment is marked
      "mismatch". A service with no contract yet is never marked.
- [x] The Deploys screen (now the Release and deploy page) shows the board and has no buttons yet.

## P1-06 Hosts

Read: `ninja-monitor/ingest/README.md` and `ingest/src/api.rs`. After: P1-02.
Checked by: the gate.

- [x] The ingest reader lists hosts and reads each host's current stats and
      alerts.
- [x] The Hosts screen shows CPU, RAM and disk per host and per service.
- [x] A host that has gone silent is shown as silent, with when it was last
      heard.

## P1-07 Sign-in

Read: `docs/ARCHITECTURE.md` (Security). After: P1-02, D6 agreed. Checked by:
the gate, then the owner with a real passkey.

- [x] Every `/api` route and the stream refuse a request with no valid session.
- [x] Passkey registration is open only while no passkey exists, or from a
      signed-in session.
- [x] Sessions are server-side, slide for 30 days, have an absolute cap and can
      be revoked.
- [x] The cookie is `HttpOnly`, `Secure` and `SameSite=Strict`.
- [x] When a session ends the stream answers `401` and the UI goes to sign-in.
      (Both halves are done and tested: the hub ends the stream and the
      reconnect gets `401`; the UI checks the session on a stream error and
      shows sign-in. The owner's check with a real passkey on the tailnet comes
      after P1-08, and the gate cannot prove it.)

## P1-08 First deploy of the hub

Read: `ninja-actions/README.md` ("Setting up a host"). After: P1-07, O2.
Checked by: the owner.

- [x] The hub runs on its host from a release, deployed by `deploy.yml`.
      (2026-12-15: the owner deployed v0.1.0 to the hub's container.)
- [x] It is reachable over the tailnet only. (2026-12-15: checked by the
      owner; it is now under the owner's own domain and still tailnet only.)
- [ ] The repositories, services, deploys and hosts screens show real data.

---

# P2: deploys

## P2-01 The audit log and step-up

Read: `docs/ARCHITECTURE.md` (Security). After: P1-07. Checked by: the gate.

- [x] Every write route records who, what, the request and the outcome, allowed
      or refused.
- [x] A route marked step-up refuses a session whose last passkey check is
      older than ten minutes.
- [x] The Audit screen lists the rows, newest first. The hub's `GET /api/audit`
      is done; the Audit screen is a follow-up task in `web/`.
- [x] No secret value can reach an audit row; a test proves it.

## P2-02 Deploy checks

Read: `ninja-actions/tools/ngf-deploy` and its test. After: P1-05. Checked by:
the gate.

- [x] A deploy is refused when that version is already live in that
      environment, or a run for that environment is in progress.
- [x] A production deploy is refused unless the version has `staging/smoke` or
      `prod/deployed` at success.
- [x] Each refusal names its reason, and the reasons match `ngf-deploy`'s.
- [x] A break-glass deploy needs a written reason and a step-up check.

Notes: "in progress" means a run of any version in that environment, which is
wider than `ngf-deploy`. A service with no staging environment skips the staging
rule. Every production deploy needs a fresh step-up (O4).

## P2-03 Dispatch and follow

Read: GitHub's workflow dispatch route (see Sources). After: P2-01, P2-02.
Checked by: the gate.

- [x] `POST /api/deploys` dispatches the service's `deploy.yml` with `env` and
      `version`, asking for the run's details in the response.
- [x] The hub follows the run and publishes each state on the stream: queued,
      waiting for approval, deploying, live, failed, rolled back.
- [x] A repeat of one `request_id` starts nothing new.
- [x] A dispatch that GitHub refuses is reported and audited, not retried.

A rollback shows as `rolled back` only once the deploy action marks it; until
then it shows as `failed`.

## P2-04 The deploy button

Read: P2-03's routes. After: P2-03; O4 was answered on 2026-12-15 (the panel's
step-up is the approval). Checked by: the gate.

- [x] Each row offers Deploy to staging and Deploy to production where the
      checks allow, and says why where they do not.
- [x] A run waiting for approval shows a link to it on GitHub.
- [x] A rollback offers the versions still on the host.
- [x] Screenshot tests cover a row in each state.

## P2-05 Discord lines

Read: the factory's `src/factory/notify.py` for the outbox pattern. After:
P2-03. Checked by: the gate.

- [x] A deploy that goes live, fails or rolls back queues one line in the
      outbox, keyed so that it is sent once.
- [x] The sender retries with a pause and never blocks a deploy.
- [x] The webhook address is a secret and never appears in a log or audit row.

## P2-06 A real deploy

After: P2-04. Checked by: the owner.

- [ ] A service with a staging environment (for example `riot-proxy`) is
      deployed to staging from the panel.
- [ ] One service is deployed to production from the panel, approved on GitHub.
- [ ] A rollback from the panel restores the previous version.

---

# P3: releases

## P3-01 Release rules

Read: the factory's `src/factory/release.py`, its tests, and "Tagged releases"
in the factory's `docs/ARCHITECTURE.md`. After: P2-01. Checked by: the gate.

- [x] A release names a commit on the default branch whose checks are all
      green.
- [x] The version must match the project's tag pattern and be higher than the
      latest stable tag.
- [x] An existing tag is never moved or deleted.
- [x] Only stable tags are listed, so pre-release tags do not count toward any
      limit.

The `release` table turns a service on, and only stable versions are released.
See ARCHITECTURE "Release rules (P3-01)".

## P3-02 The version-file check

Read: `riot-proxy`'s `release.yml` and `kage-recorder`'s `ci.yml` (it has no
`release.yml`; its tag build is in `ci.yml`) for the check each makes after the
tag. After: P3-01. Checked by: the gate.

- [x] Each service names its version file and how to read it (`Cargo.toml`,
      `package.json`).
- [x] A release is refused before any tag exists when the tag would not match
      the version file at that commit.

The `release` table's `version_file` defaults to `Cargo.toml` and `cargo`. See
ARCHITECTURE "Release rules (P3-01)", "Version file (P3-02)".

## P3-03 The release page

After: P3-02, O5. Checked by: the gate.

- [x] It shows the commits since the last stable tag, the state of CI and the
      version file's value.
- [x] The panel creates the release tag, signed with the hub's own signing key,
      and moves on when it appears on GitHub.
- [x] Release notes typed here are kept and added to the GitHub release once CI
      has created it.
      Proved by `crates/hub/tests/release_flow.rs` (the hub keeps the notes and
      its follower adds them) and by the notes tests of the page in
      `web/src/lib/releases.test.ts` and `web/src/lib/Releases.screenshot.test.ts`.

## P3-04 Following a release

After: P3-03. Checked by: the gate.

- [x] The page follows the release workflow to the published assets, then the
      staging deploy and its smoke result.
      Proved by the follow tests of `crates/hub/tests/release_flow.rs` (each
      build state from the recorded run lists, the runs not taken, a draft and a
      release with no files, staging and smoke from board rows, the stop-reading
      rule), `crates/hub/tests/github_rest.rs` and `crates/hub/tests/sources.rs`
      (the run-list read and the release assets), and by the follow tests and
      pictures of `web/src/lib/releases.test.ts` and
      `web/src/lib/ReleaseDeploy.screenshot.test.ts` (the re-read at the alpha
      pace, its stop at 45, build running, staging and smoke passed).
- [x] "Deploy to production" is offered only after staging passed.
      Proved by `prod_offer_waits_for_a_staging_smoke_success_of_that_version`
      in `crates/hub/tests/deploy_checks.rs` (this already held: `not_passed_staging`),
      with `prod_refused_unless_success` there, the board's offer test in
      `crates/hub/tests/board.rs` and the 409 of the dispatch route in
      `crates/hub/tests/dispatch.rs`. The page's production line only reports
      that offer, and its focus link moves to the Deploy button.
- [x] A failed build or smoke test is shown with a link to the run.
      Proved by the failure tests of `crates/hub/tests/release_flow.rs` (build
      failed, smoke failed and staging failed, each with the run's link, and a
      smoke failure never read as a build failure) and by the build-failed
      picture and the link tests of `web/src/lib/ReleaseDeploy.screenshot.test.ts`.

The preview's `follow` object and the page's list are in ARCHITECTURE
"Following a release (P3-04)". The `release` table's `workflow` key names the
workflow a stable tag push runs.

## P3-05 The bump pull request

After: P3-03, O6. Checked by: the owner. Sam chose on 2026-12-17 (O6) that the
hub opens the bump pull request itself through its GitHub App, with no
`release-prep.yml` in the service repositories. Part 1 (the text edits, the
`release.bump_files` key and the bump token's request and check) is in
`crates/hub/src/bump_edit.rs`. Part 2 (the route `POST /api/releases/bump`, the
Git Data writes, migration 11, the preview's `bump` object and the follower) is
in `crates/hub/src/bump.rs`. Part 3 (the "Prepare next version" button and the
bump section of the release panel) is on the Release and deploy page, in
`web/src/lib/ReleasePanel.svelte`.

- [x] The panel can start the version-bump pull request for a service and shows
      its state.
- [x] The release page waits for that pull request to be merged and green.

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

- [x] One storage record shape: provider, bucket, bytes, objects, operations,
      egress, period.
- [x] A Cloudflare client behind its trait that sends one GraphQL request for
      several datasets, with recorded fixtures.
- [x] It stays inside the query limit and backs off when refused.

## P4-02 R2 summaries

After: P4-01. Checked by: the gate.

- [x] The collector reads storage, operations and bandwidth per bucket.
- [x] It writes hourly and daily rollups and never lists a bucket's objects.
- [x] A fetch that fails keeps the last values and marks them stale.

## P4-03 Request summaries

After: P4-01. Checked by: the gate.

- [x] The collector reads requests, bytes and status classes per zone.
- [x] It writes hourly and daily rollups.

## P4-04 The storage and traffic screens

After: P4-02, P4-03. Checked by: the gate, then the owner with the real token.

- [x] Storage shows each bucket's size, object count and operations, with a
      trend from the rollups.
- [x] Traffic shows each zone's requests and bytes, with a trend.
- [x] Screenshot tests cover both from fixtures.

---

## Sources

External facts used above, with the date each was checked. Re-check before
relying on one.

| Fact | Source | Checked |
|---|---|---|
| The workflow dispatch route takes `ref`, `inputs` and `return_run_details`; it answers 200 with `workflow_run_id`, `run_url` and `html_url` when `return_run_details` is true, else 204, and needs Actions write. | https://docs.github.com/en/rest/actions/workflows#create-a-workflow-dispatch-event | 2026-12-15 |
| The "create a tag object" route takes a name, message, object, type and tagger, and no key or signature. | https://docs.github.com/en/rest/git/tags | 2026-12-09 |
| Only a required reviewer can approve a pending deployment through the API. | GitHub REST, "Review pending deployments for a workflow run". Unverified against the primary page. | 2026-12-09 |
| R2 analytics datasets: `r2StorageAdaptiveGroups`, `r2OperationsAdaptiveGroups`, `r2BandwidthUsageAdaptiveGroups`. | https://developers.cloudflare.com/r2/platform/metrics-analytics/ | 2026-12-15 |
| The GraphQL Analytics API allows 300 queries in five minutes by default for each user, counted as scopes times dataset nodes. | https://developers.cloudflare.com/analytics/graphql-api/limits/ | 2026-12-15 |
| A bucket in a jurisdiction is named with the jurisdiction and an underscore before it (`eu_bucket-name`), also in the bandwidth dataset's `bucketName`; metrics can be queried for a maximum range of 31 days. | https://developers.cloudflare.com/r2/platform/metrics-analytics/ | 2026-12-16 |
| An analytics token is made with Account API tokens, Create Token, Custom token, with the permission Account, Account Analytics, Read. | https://developers.cloudflare.com/analytics/graphql-api/getting-started/authentication/api-token-auth/ | 2026-12-16 |
| Zone request analytics: `httpRequests1hGroups` with `sum { requests bytes responseStatusMap { edgeResponseStatus requests } }`, under `zones(filter: {zoneTag_in: ...})` (up to 10 zones), the zone filter taking a list. Not seen in a real answer. | https://developers.cloudflare.com/analytics/graphql-api/migration-guides/zone-analytics/ , https://developers.cloudflare.com/analytics/graphql-api/features/filtering/ and Cloudflare's GraphQL launch post | 2026-12-16 |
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
