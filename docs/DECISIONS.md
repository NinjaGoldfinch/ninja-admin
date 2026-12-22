# Decisions

Each decision has one of four statuses:

- **Agreed**: the owner said yes.
- **Proposed**: recommended, not yet confirmed. Do not treat a Proposed line as
  decided.
- **Open**: the owner must choose.
- **Answered**: the owner has answered an open question, and the answer is
  recorded in the decision it settles.

If a task depends on an Open or Proposed line, say so in the plan you propose
and stop at the plan gate. When the code disagrees with a document, the code is
right and the document is corrected.

## Decisions

### D1

The universal part is a small HTTP and JSON admin contract that any language can implement. The panel speaks only that contract and a few collectors.

Status: Agreed.

### D2

Live data reaches the browser over one multiplexed SSE stream from the hub. Commands are ordinary POSTs. WebSockets are used only if an interactive console is ever added.

Status: Agreed.

### D3

The browser talks only to the hub. The hub keeps the last known state of every source, so a restarting service shows as stale and not blank.

Status: Agreed.

### D4

The hub and every service's admin listener are reachable only over Tailscale. Admin routes are served on a separate listener bound to the tailnet interface, never on the public port.

Status: Agreed.

### D5

Hub to service calls carry a static bearer token per service, with separate `read` and `act` scopes, on top of the tailnet.

Status: Agreed.

### D6

The owner signs in to the hub with a passkey. Sessions are server-side with a 30-day sliding expiry. Destructive actions ask for a fresh passkey check.

Status: Agreed (by the owner on 2026-12-15).

### D7

Cloudflare and R2 summaries come from one collector in the hub that reads Cloudflare's GraphQL Analytics API with an analytics-read token. The hub never holds a key that can read objects. Each service keeps its own R2 keys.

Status: Agreed.

### D8

The hub is Rust (axum, tokio, rusqlite) and ships as one static binary. The UI is Svelte 5 with Vite, Tailwind 4 and TypeScript, built to static files and embedded in the binary.

Status: Agreed.

### D9

The panel is a new repository. It reads host metrics from `ninja-ingest` and does not collect them again.

Status: Proposed.

### D10

Deploys stay in `ninja-actions`. The panel dispatches each repository's `deploy.yml` and follows the run. The hub holds no deploy SSH key.

Status: Agreed (by the owner on 2026-12-15).

2026-12-15: a service whose configured environments have no staging (today only ninja-admin itself) is not held to the passed-staging rule; a production deploy of it needs a fresh step-up check instead, and no written reason. Every other service keeps the rule (P2-02).

2026-12-15: the GitHub App gets Actions read and write, but the hub's everyday installation token stays read-only (seven read permissions, refusing more). For each dispatch the hub asks for a separate short-lived installation token narrowed to the one repository and `actions: write`, refuses an answer that grants anything else or another repository, uses it for that dispatch only, never stores, logs or caches it, and drops it. Until the owner adds Actions write to the App, the token request is refused and the hub says "the GitHub App cannot start workflows yet" and audits it (P2-03). A fresh passkey check is the approval for every production deploy started from the panel (O4).

### D11

`ninja-monitor` stays read-only. Every privileged change on a host goes through `ninja-deploy`.

Status: Proposed.

### D12

Tagged releases move from the factory to the panel once the read-only views work. The factory keeps its own self-deploy.

Status: Agreed (by the owner on 2026-12-16).

### D13

The plan for `ninja-proxmox` becomes a module of the hub instead of a separate control plane.

Status: Proposed.

### D14

The Discord status bot and the test-results view are hub modules, not repositories.

Status: Proposed.

## Open questions

### O1

Repository name and visibility.

Recommendation: None given.

Blocks: P0-01.

Status: Open. The owner has answered the name: `ninja-admin`. The visibility is still Open.

### O2

Which box runs the hub. It holds a GitHub App key and a Cloudflare token and has no public face.

Recommendation: A Proxmox container at home, as the factory has. `ngf-mon-syd1` is a shared staging box.

Blocks: P1-08.

Status: Answered. The hub runs in its own container on the owner's Proxmox box at home, reachable over the tailnet only, and not on `ngf-mon-syd1` or any other shared or production host. It is deployed there at P1-08. One container, prod only, no staging host; tags publish a release and the owner deploys it by hand with deploy.yml (owner, 2026-12-15).

2026-12-15: the repository is to be made private, where GitHub Pro does not enforce an environment's reviewers, so tags publish only and the owner starts each prod deploy by hand with `deploy.yml`.

2026-12-22: the owner thinks keeping the repository public for now is okay and moving to GitHub runners is fine, so `check` and the release `build` run on GitHub-hosted runners; the owner will probably make it private eventually and move back to their own runner.

2026-12-15: the hub may use the owner's own name on its tailnet address (nginx and Let's Encrypt via Cloudflare DNS) instead of Tailscale Serve; it stays tailnet only.

### O3

Confirm D8, the language.

Recommendation: Rust and TypeScript.

Blocks: P0-02.

Status: Answered. The owner confirmed D8, so D8 is Agreed and P0-02 is no longer blocked.

### O4

Who approves a production deploy.

Recommendation: Keep GitHub's environment approval and link to it from the panel.

Blocks: P2-04.

Status: Answered.

2026-12-15: the panel's fresh passkey check (step-up, ten minutes) is the approval for every production deploy started from the panel. Where a GitHub environment still has required reviewers, the panel shows the run as waiting for approval, with a link to it (P2-04).

### O5

Whether the hub may create release tags. The owner's tags are SSH-signed and made locally; the REST API cannot sign.

Recommendation: Keep tagging local: the panel shows the command and continues when the tag appears.

Blocks: P3-03.

Status: Answered.

2026-12-16: releases are made from the panel with no terminal. The hub creates the release tag itself, signed with its own signing-only SSH key, which the owner registers on his GitHub account as a signing key so that tags show Verified. The key is held root-only on the hub's host like the other secrets. The write access to push a tag is a short-lived token for one repository at that moment, as for deploys (P3-03 builds this).

### O6

Who opens the version-bump pull request for repositories the factory does not manage.

Recommendation: A `release-prep.yml` workflow in each repository, dispatched by the panel, using a GitHub App token so that CI runs on the pull request.

Blocks: P3-05.

Status: Answered.

2026-12-16: the panel starts a release-prep.yml workflow in each service's repository that opens the version-bump pull request, so that CI runs on it (P3-05 builds this; the exact token arrangement is decided in P3-05's plan).

2026-12-17: Sam's update to the earlier answer. The hub opens the version-bump pull request itself through its GitHub App (contents and pull requests write, for the one repository, with a token made for each request). There is no `release-prep.yml` in the service repositories. A pull request opened with a workflow's own `GITHUB_TOKEN` starts no CI without approval, while one opened with an App installation token runs the repository's `pull_request` workflows.

