# Architecture

The hub binary is `ninja-admin-hub`. The owner chose the name `ninja-admin`
(O1, see `DECISIONS.md`). Every other name for something
that does not exist yet (a crate, a route, a table) is a proposal until the code
exists. When the code disagrees with this document, the code is right and the
document is corrected.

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

## Parts

| Part | Job |
|---|---|
| Hub | One process. Runs the collectors, keeps the last known state and rollups in SQLite, serves the UI, the JSON API and the SSE stream, checks sign-in, writes the audit log. |
| GitHub collector | Repositories, default-branch CI, open pull requests, releases, deployments, commit statuses and workflow runs. Dispatches `deploy.yml` from P2. |
| Contract poller | Calls `/admin/v1/status` on each registered service every pass, and `/manifest` once and again when the status reports a new version (P1-04). `/metrics` and `/events` are later tasks. |
| Ingest reader | Reads per-host and per-service CPU, RAM and disk from `ninja-ingest`. Its routes today are `/hosts`, `/hosts/{host}/stats`, `/hosts/{host}/history`, `/hosts/{host}/alerts` and `/stats`. |
| Cloudflare collector | R2 storage, operations and bandwidth per bucket, and request summaries per zone (P4). |
| Adapters | Small shims that speak the contract for software that cannot be changed, for example the Minecraft server over RCON. Not scheduled yet. |

## What the hub stores

One SQLite file. `meta` (a key and value table, migration 1) and `snapshots`
(migration 2) exist so far. `meta` holds the stream's event counter under the
key `stream.last_event_id`. `snapshots` holds the last value from each source:
`source`, `key` (together the primary key), `body` (JSON text), `fetched_at_ms`
(milliseconds since the epoch), `error` and `error_at_ms`. A source that has
never answered has a row with an error and no body, and a failed fetch changes
only the error, so the old body and its fetch time stay. The sources so far are
`github`, `contract`, `ingest` and `board`.

The `contract` source (P1-04) has one key for each configured service,
`service/{name}`. Its body is always written from the parsed contract types,
never from the bytes a service sent, and holds no time that changes on every
poll:

```json
{"name": "riot-proxy", "repo": "owner/name", "ingest_host": "ngf-prod-syd1",
 "environments": ["staging", "prod"], "contract": true, "state": "fresh",
 "version": "v2.12.0", "commit": "<as the manifest gave it>",
 "status": { }, "manifest": { }}
```

`state` is `no_contract` (no `admin_url`), `unknown` (no answer yet since the
hub started), `fresh`, `stale` or `down`. `version` comes from the status, else
from the manifest. `status` and `manifest` are the contract's own types, or
`null` while none has been read. The row's `fetched_at_ms` is the time of the
last good status, on success and on a failure alike (the hub's start time until
the first good status), so the stream's `stale` flag agrees with `state`. A
failed poll keeps the last known status and manifest, and records its error
text in the row, which is never streamed. After a restart the last status,
manifest and last-seen time come back from the row (a row with no `status` gives
no last-seen time), and rows of services no longer in the config are removed.
The `ingest` source (P1-06) has one key for each host, `host/{name}`. Its body is
written from the parsed types, never from the bytes `ninja-ingest` sent, holds
no time from the hub's clock, and so does not change while a host stays silent:

```json
{"name": "ngf-prod-syd1", "status": "reporting", "last_seen_ms": 1765700000000,
 "silent_since_ms": null, "agent": "<as ingest gave it>",
 "stats_state": "ok", "fresh": true,
 "sample": {"timestamp_ms": 1765700000000, "cpu_percent": 12.5, "cores": 4,
  "mem_total": 8589934592, "mem_used": 0, "mem_available": 0,
  "disks": [{"mount": "/", "total_bytes": 0, "used_bytes": 0, "avail_bytes": 0,
             "used_percent": 35.0}],
  "services": [{"name": "s", "unit": "s.service", "running": true,
                "cpu_percent": 1.5, "mem_current_bytes": 0, "disk_bytes": 0}]},
 "firing": [{"rule": "disk-high", "scope": "host", "metric": "disk_used_percent"}],
 "services": ["riot-proxy"]}
```

`status` is what the host list says: `reporting`, `silent`, `unknown`, or
`not_listed` for a host the registry names (`ingest_host`) that ingest does not
list. `stats_state` is `ok`, `no_samples` (ingest answered 503 "no samples
received yet" for a configured host that has never reported), `unknown_host`
(404) or `failed` (the call failed or timed out; the last `sample` is kept and
`fresh` is false). `firing` holds each (rule, scope) whose newest event among
the newest 100 events is `firing` or `repeat`; an alert whose last event is
older than that window is not counted. `services` lists the registry services
with that `ingest_host`. The row's `fetched_at_ms` is the time of the last good
answer to `stats` (the hub's start before any), and a "no samples" or "unknown
host" answer counts as good. A failed `alerts` call keeps the last `firing`. A
host whose name holds anything but letters, digits, `.` and `-` is not read or
shown, and at most 64 hosts are read (the registry's first, then the list's).
After a restart the last views come back from the rows, and rows of hosts no
longer listed or named are removed.

The other tables are still proposed:

- `rollups`: hourly and daily summaries, kept because Cloudflare keeps analytics
  for a limited time.
- `audit`: one row for every action, refused or allowed.
- `sessions` and `passkeys`.
- `notifications`: an outbox for Discord lines, with a unique event key so that
  a retry never sends twice.

## What the hub never holds

- A deploy SSH key. Hosts are changed only by `ninja-deploy`, called by the
  runner.
- An R2 or B2 key that can read or list objects.
- A token that can write code. The GitHub App has no `Contents: write` unless O5
  is answered yes.
- A service token that is more than a `read` token. The variable of each service
  holds that service's `read` token, in memory only: never in the config file,
  the database, a log line, an error or a `Debug` output. An `act` token is
  never put there; it will have its own variable.
- A GitHub token that can start a workflow, until P2 asks for one. The hub
  exchanges its App's signed token for an installation token that is narrowed to
  `read` on `metadata`, `contents`, `pull_requests`, `checks`, `statuses`,
  `deployments` and `actions`, and refuses an answer that grants more. The
  installation token is held in memory only, is never logged, stored or put in
  an error, and is made again after 50 minutes.

## Collection intervals (proposed)

| Source | Interval |
|---|---|
| Service status over the contract | 5 to 10 seconds. The poller uses 10 seconds, stale after 30 seconds (three intervals, the stream's rule) and `down` after 60 seconds with no good status. The owner agreed all three on 2026-12-14. |
| GitHub runs in progress | 5 seconds while a run the panel started is live |
| GitHub releases, deployments, statuses, pull requests | 60 seconds (agreed by the owner on 2026-12-14) |
| `ninja-ingest` | 30 seconds, and stale after 90 seconds (three intervals, the stream's rule): agreed by the owner on 2026-12-14. The hosts collector uses it, one pass after the last ended. The 20 seconds for each host's calls is **proposed**, not agreed. |
| Cloudflare analytics | 1 to 5 minutes, several datasets in one GraphQL request |

## The hub's API for the UI

Under `/api`, described by an OpenAPI document that the hub generates (as
`riot-proxy` does with `utoipa`). The UI's TypeScript types are generated from
it and a gate step fails when they are out of date.

- `GET /api/stream` is the one SSE stream. It sends a full snapshot on connect,
  then changes, each tagged with a topic (`repos`, `services`, `deploys`,
  `hosts`, `storage`). Only `repos`, `services`, `deploys` and `hosts` are sent so far.
  - **Snapshot.** `event: snapshot`, `id:` the last event id, and
    `data: {"items":[...]}`. A `snapshot` event replaces everything the client
    holds. It can also arrive in the middle of a stream, for a client that fell
    behind.
  - **Change.** `event:` the topic, `id:` a number, and `data:` one item with
    exactly `topic`, `source`, `key`, `body`, `fetched_at_ms`, `stale` and
    `removed`. A removed item has `removed: true` and a `null` body. There is
    one event per real change: a new body, a changed `stale` flag, or a key that
    went away. A body that is stored again unchanged sends nothing, and two
    writes to one key between two passes of the hub's pump give one event with
    the latest body. An event's `fetched_at_ms` is the time at that change and is
    not refreshed while the body stays the same, so a screen shows freshness from
    `stale`. A source that has never answered has no item (a service that has not
    answered yet does have one, with the state `unknown`), and no error text is
    ever sent.
  - **Topics so far.** For `github`, the keys `repos`, `ci/`, `pulls/` and
    `release/` are `repos`, and `deployments/` and `statuses/` are `deploys`.
    For `contract`, the keys that begin with `service/` are `services`. Any
    other `contract` key has no topic. For `ingest`, the keys that begin with
    `host/` are `hosts`, and any other `ingest` key has no topic.
  - **Ids.** They come from the counter `stream.last_event_id` in `meta`, are
    stored before they are sent, and every start of the hub takes a new one, so
    an id is never used twice and always grows.
  - **Reconnecting.** A `Last-Event-ID` of ASCII digits (at most 20) that is
    inside the replay buffer gets the events it missed. The buffer holds the
    last 1024 events and is empty after a start. Any other value (too old,
    unknown, from before a restart, above the last id, not a number) gets a
    fresh snapshot.
  - **Comment line.** `: keep-alive` is sent every 15 seconds, and the same
    pass checks staleness, so the flag can lag by up to 15 seconds.
  - **Stale.** An item is stale when its snapshot is older than its source's
    interval times three. GitHub is 60 seconds, so 180 seconds. A service's status
    is 10 seconds, so 30 seconds. The owner agreed both on 2026-12-14. A host's
    figures are 30 seconds, so 90 seconds, agreed by the owner on 2026-12-14.
  - **Limits.** At most 64 streams at once; one more gets `503`, as does any
    request after the hub began to stop. A client that falls 1024 frames behind
    gets a snapshot and holds nobody else back. The response is
    `text/event-stream` with `Cache-Control: no-cache` and no CORS header.
  - `/api/stream` is on `listen` and has no sign-in until P1-07.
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
  (Sign-in rests on D6, which is Proposed.)
- **Step-up.** Deploying to production, any `step_up` action and any change to
  the hub's own settings ask for a passkey check made in the last ten minutes.
  (Step-up rests on D6, which is Proposed.)
- **Service tokens.** One per service, hashed where the service stores it,
  rotated by hand.
- **Secrets.** Read from a root-owned environment file into memory. Never in the
  repository, the config file, a log line or the audit log, not even partly.
  Examples use obvious placeholders such as `<ACCOUNT_ID>`.
- **Audit.** Every write route records who, what, the request, and whether it
  was refused.
- **ninja-ingest.** Its read routes take no token (only `POST /v1/ingest`
  does). The hub sends it no credential, so who may read ingest rests on the
  tailnet and on where ingest listens. The owner agreed on 2026-12-14 that the
  hub reads ingest over the tailnet with no token.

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

### The deploy board (P1-05)

The hub works out the board from snapshots it already stores and makes no
GitHub call of its own.

- **Where it is stored.** One row per configured service: source `board`, key
  `deploys/{service name}`, topic `deploys`. The `github` keys `deployments/`
  and `statuses/` are in the same topic.
- **A row's fields.** `service`, `repo`, `latest_release` (`tag`,
  `staging_smoke`), `staging` (`version`, `sha`, `smoke`), `production`
  (`version`, `sha`), `in_progress` (`environment`, `version`, `state`),
  `contract_version`, `behind` and `mismatch`. Every unknown field is `null` (a
  list is empty) and both marks are `false`. A `sha` is copied as given, 40 or
  64 characters. No URL, error text, header or token is in a row.
- **Inputs.** `release/{repo}`, `statuses/{repo}` and
  `deployments/{repo}/{env}` of `github`, for the service's configured
  environments, and `service/{name}` of `contract`. A body that does not parse
  counts as missing, and the log names its key only. Staging is the environment
  `staging` and production is `prod`, as in `ngf-deploy` and `deploy.yml`. What
  is live is decided by the same rule as the collector's (`live_entry`).
- **Behind.** True only when the service deploys to `prod`, the latest release
  has `staging/smoke` at success, production's live version is known and it is
  not exactly the latest release's tag. Tags are compared as text, never as
  semver, as `ngf-deploy` does.
- **Mismatch (agreed by the owner on 2026-12-14: compared against any configured environment).**
  True only when the service has a contract, its state is `fresh` (not
  `stale`), its status reports a version, it has at least one configured
  environment, every configured environment has a known live version, and the
  reported version equals none of those live versions and none of the
  in-progress versions. A service with no contract yet is never marked. A
  reported version is compared with a tag after removing at most one leading
  `v` from each side, as `healthy` in `infra/deploy.sh` of `ninja-actions` does:
  the hub reports `0.1.0` for the tag `v0.1.0`. `contract_version` is the
  version exactly as reported.
- **In progress.** Any deployment of a configured environment whose newest
  status is `queued`, `waiting`, `pending` or `in_progress`, as `ngf-deploy`
  counts a run in progress. Environments come in the order of the service's
  `deploy.environments`, then newest first.
- **Staleness.** A row's fetch time is the oldest fetch time among that
  service's own GitHub inputs (the current time when it has none), so a row
  goes stale after three GitHub intervals with its oldest input.
- **Re-derive.** A row's body is a pure function of the registry entry and the
  input bodies, and holds no time, so unchanged inputs give the same body. The
  deriver runs at start, on every change to any stored snapshot and every 15
  seconds (an internal re-derive time, not a collection interval, so a row's
  fetch time follows quiet re-fetches). A row counts as changed only if its
  body changes, so the stream sends one `deploys` event per real change. Its own
  write wakes it once more, which changes nothing. A service that leaves the
  config gets a `removed` event.
- **Route.** `GET /api/deploys` on the main listener returns
  `{"rows":[...]}`: the stored bodies, sorted by service name, each equal to the
  body of that service's stream item. It has no sign-in until P1-07.
- **Limits.** "Behind" is judged against the latest release only: when it has
  not passed staging there is no mark, even if an older release did, and a
  production tag newer than `releases/latest` (a prerelease) shows as behind. A
  deploy that starts and ends between two GitHub sweeps (60 seconds) can show a
  mismatch until the next sweep, so anything that later alerts on mismatch must
  wait for it to hold. A run that has not yet created its deployment is not
  seen.

## Dependencies

The owner has agreed the languages and frameworks below (D8). Anything else is
asked for first.

- The hub: Rust, axum, tokio and rusqlite (Agreed, D8).
- The UI: Svelte 5, Vite, Tailwind 4 and TypeScript (Agreed, D8).
- serde, for the contract types (named by P0-04).
- For the contract crate, agreed by the owner for P0-04: `serde_json`, and
  `sha2` for the token digests; `axum` as its optional `server` feature.
- Development only, for the contract crate's tests: `tokio` and `tower`.
- For the hub, agreed by the owner for P0-05: `toml` (the config file),
  `tracing` and `tracing-subscriber` (logging). rusqlite is used with its
  `bundled` feature, so SQLite is compiled into the one static binary. The
  hub uses the contract crate's `server` feature.
- For the hub, `serde_json` is a normal dependency since P0-07: it parses the
  answers of outside systems. `tower` stays development only, for the hub's
  tests.
- For the hub, agreed by the owner for P0-06: `include_dir` 0.7.4, which embeds
  `web/dist` in the binary.
- For the hub, agreed by the owner for P1-02: `futures-core` 0.3 (the `Stream`
  trait for the SSE body) and tokio's `time` feature.
- For the hub, agreed by the owner for P1-01 (2026-12-14), the GitHub transport:
  `hyper-util` 0.1 (features `client-legacy`, `http1`, `tokio`), `hyper-rustls`
  0.27 (features `http1`, `ring`, `webpki-roots`, `tls12`; it brings `rustls`,
  `tokio-rustls` and the compiled-in `webpki-roots`), `http-body-util` 0.1 and
  `ring` 0.17 (RS256 sign-in as a GitHub App). Requests are built with
  `axum::http`. There is no JWT, base64 or date crate: the base64 functions are
  written by hand. `aws-lc-rs`, `aws-lc-sys`, `openssl` and `native-tls` are
  excluded, and `crates/hub/tests/no_network.rs` fails if `Cargo.lock` holds them.
- For the hub, P1-04 adds no crate and changes no feature. The contract client
  uses the agreed `hyper-util` and `hyper-rustls` for a second peer, through
  `https_or_http()`, which is a builder method and not a feature.
- For `web/`, agreed by the owner for P0-06, at exact versions: `svelte` 5.60.2,
  `@sveltejs/vite-plugin-svelte` 7.3.3, `vite` 8.4.2, `tailwindcss` 4.3.5,
  `@tailwindcss/vite` 4.3.5, `svelte-check` 4.7.9, `@vitest/browser-playwright`
  5.1.2, `playwright` 1.65.2 (the browser on the build box is its headless
  shell), `@fontsource/ibm-plex-sans` 5.3.1 and `ninja-design` 0.2.0 (not on
  npm; installed from git by its 64-character SHA-256 commit ref).

Development only: Biome, Vitest and TypeScript for `web/`, and rustfmt and
clippy from the Rust toolchain.

The OpenAPI document is generated as `riot-proxy` does it, and the UI is
embedded in the binary as `ninja-docs` does it: `include_dir` embeds
`web/dist`, and `crates/hub/build.rs` points the embed at an empty directory,
with a cargo warning, when `web/dist/index.html` is missing, so a fresh clone
still compiles. The OpenAPI crate is not chosen.

## The hub process

- **Config file.** `--config <path>`, default `/etc/ninja-admin/hub.toml`.
  Keys: `server.listen`, `server.admin_listen` and `storage.database`, and the
  `[[service]]` tables of the registry (see below), which live in this file.
  Unknown keys are errors. No key holds a secret, and an error names the key and the
  line but never prints the file's text. Examples: `config/hub.example.toml`
  and `config/hub.dev.toml`.
- **Two listeners.** `listen` serves `/healthz` and `/readyz` and nothing under
  `/admin/v1`. It also serves the embedded UI at `/` and `/assets/…`. The UI
  uses hash routes and there is no `index.html` fallback, so any other path is
  404. The admin listener never serves the UI. `admin_listen` serves the hub's
  own `/admin/v1/manifest` and `/admin/v1/status` through the contract crate
  (D4). The two must differ, and neither may be `0.0.0.0` or `::`: at deploy
  the admin listener binds the tailnet address, so the unit must start after
  Tailscale.
- **Stream.** `listen` also serves `GET /api/stream`, with no sign-in until
  P1-07. The hub starts its pump and a one-second ticker at start, and ends the
  streams when it is told to stop, so open clients do not hold shutdown. The
  GitHub collector is started too when the GitHub App is set: one sweep at once
  and then every 60 seconds, or later when a rate-limit pause says so, stopping
  on the shutdown signal. It is given the registry's services: one entry for each
  distinct `repo`, with the environments of every service of that repository.
  When the config has at least one service the contract poller is started
  too, with one task for each service, so a slow or hung service never delays
  another.
- **GitHub transport.** `sources/https.rs` is the one real transport. The base
  URL is the constant `https://api.github.com`: no config key, no environment
  variable, HTTPS only, the compiled-in roots, no proxy and no redirect
  followed. A path must begin with exactly one `/` and hold printable ASCII, and
  is joined to the base as plain text. A `next` link whose path begins with `//`
  is malformed. It sends `Authorization: Bearer <installation token>`,
  `Accept: application/vnd.github+json`, `X-GitHub-Api-Version: 2026-03-10` and
  `User-Agent: ninja-admin-hub/<version>`. A connect timeout of 10 seconds, a
  total timeout of 30 seconds and a 4 MiB cap on the body turn a failure into
  `Unavailable` with fixed text. Each path's `ETag` and body are remembered
  (dropped after 75 minutes unasked, and capped), `If-None-Match` is sent, and a
  304, which does not count against the rate limit, is handed back as the
  remembered 200. After a sign-in fails for any reason but a rate limit, no new
  sign-in is tried for 60 seconds.
- **Service transport.** The poller reaches a service through `ServiceWire` in
  `sources/https.rs`, a second client with its own pool, so `HyperWire` (GitHub,
  `https_only()`) is unchanged. The base URL comes from the config file only,
  never from an answer. No redirect is followed (a 3xx is a refusal and nothing
  more is sent), and nothing from an answer ever becomes part of a URL. The
  connect timeout is 3 seconds, the total timeout 8 seconds, the pool's idle
  timeout 30 seconds, there is no proxy support, and the body is capped at
  128 KiB, because a body is stored and sent to every browser. Each request is a
  `GET` with `Authorization: Bearer <read token>` (marked sensitive),
  `Accept: application/json` and the hub's `User-Agent`. A target with no token
  sends nothing. 200 is parsed. Another 4xx is `Refused("HTTP n")`; a 5xx or any
  other code is `Unavailable("HTTP n")`. No error, log line or `Debug` output
  holds a token, a header value, a URL or text from an answer.
- **Ingest transport.** The hosts collector reaches `ninja-ingest` through
  `sources/ingest_http.rs`, over `ServiceWire` (the same rules: no redirect, a
  128 KiB cap, a 3 second connect timeout and an 8 second total timeout). The
  base URL is `[ingest] url` in the config file, kept as scheme, host and port;
  it has the rules of `admin_url` (same characters, numeric-host refusal and
  plain `http` only to the tailnet or this machine) but takes no path, or one
  `/`. Without `[ingest]` the collector does not run. Only three requests are
  made: `GET /hosts`, `GET /hosts/{host}/stats` and
  `GET /hosts/{host}/alerts?limit=100`, with `Accept` and `User-Agent` and no
  other header. The one value from an answer that reaches a path is a host name
  from the list, and only after it passed the check above. A `stats` 404 is an
  unknown host and a 503 "no samples received yet" is a host with no sample; any
  other 503 or 5xx is `Unavailable("HTTP n")`, and another 4xx is
  `Refused("HTTP n")`. The `error` text of an answer is only compared, never
  kept. ninja-ingest listens on loopback by default: for the hub to read it, it
  must listen on its tailnet address (`allow_non_loopback = true`) and the
  Tailscale ACLs must let only the hub reach that port.
- **Probes.** `/healthz` answers `ok`. `/readyz` asks the database and reports
  `ready`, `version`, `commit` and the schema version, with 503 if the
  database does not answer.
- **Build information.** `NINJA_ADMIN_HUB_COMMIT` and `NINJA_ADMIN_HUB_BUILT_AT`
  are read at compile time and checked then. A release build sets the commit to
  the full 64-character SHA-256 commit id (this repository uses SHA-256
  objects). A development build leaves them unset, giving `unknown` and
  `1970-01-01T00:00:00Z`; the check also accepts a short id of 7 or more
  lowercase hex characters. The release workflow (P0-08) sets them.
  `--version` prints `ninja-admin-hub <version> (<commit>)`.
- **Release and deploy.** `release.yml` runs the gate, checks the tag against
  the workspace version, builds a static musl binary, checks its `--version`
  and that it serves the UI, and packages `ninja-admin-hub-x86_64-linux.tar.gz`
  (one top-level directory with the binary and `version.json`) with
  `SHA256SUMS`. A `v*` tag publishes both and then calls `deploy.yml` for
  `staging`. `deploy.yml` deploys through `NinjaGoldfinch/ninja-actions/deploy@v1`.
  `/readyz` is the health URL because it reports the version, so the host waits
  until the new release answers. A healthy staging deploy sets `staging/smoke`,
  which `prod` requires. A pull request that touches the release files, the
  toolchain pin, the Cargo files, `crates/` or `web/` builds and checks the
  release but publishes nothing.
- **Secrets.** systemd reads the root-owned environment file; the hub reads its
  own process environment and never opens that file. The first variable is
  `NINJA_ADMIN_HUB_READ_TOKEN_SHA256`, the SHA-256 digest of the hub's own
  `read` token as 64 hex characters, in either case. Unset means every admin
  request is refused. The GitHub App takes three more, all or none:
  `NINJA_ADMIN_HUB_GITHUB_CLIENT_ID` (the App's client ID),
  `NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID` (digits) and
  `NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64` (the App's PEM file, PKCS#1 or PKCS#8, as
  one base64 line, because a systemd environment file holds single lines; for
  example `base64 -w0` of the file). All three unset: the hub starts without the
  collector and logs one warning. Some but not all set, or a value that does not
  parse: the hub refuses to start and names the variable, never its value. No
  value is printed or logged. `--check` loads the config and secrets and exits,
  and says only whether the read token and the GitHub App are set or unset, and
  how many services there are and how many have a contract. It does not open the
  database, so a bad `storage.database` path is found only when the hub starts.
- **Service tokens.** Each service with an `admin_url` has its own variable,
  `NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_<NAME>`: the name in upper case with `-`
  as `_`, for example `NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_RIOT_PROXY`. It holds
  that service's `read` token (the service keeps the SHA-256 of it), trimmed at
  the ends, 1 to 4096 visible ASCII characters. A service with an `admin_url`
  and no variable stops the hub at start with an error that names the variable
  only. A variable for a service with no `admin_url` is ignored. A target is
  built once at start from one service's URL and that service's token, so a
  token goes only to its own service.

## Service registry example

The `[[service]]` tables go in the hub's config file (`/etc/ninja-admin/hub.toml`),
after `[server]` and `[storage]`. `config/services.example.toml` shows the keys.
Unknown keys are errors, so a `token` key is refused, and no error echoes a
value. A service whose name is not valid is named by its position (`service 2`).

```toml
[[service]]
name = "riot-proxy"
repo = "NinjaGoldfinch/riot-proxy"
ingest_host = "ngf-prod-syd1"
admin_url = "http://<tailnet-name>:<port>/admin/v1"   # omitted until the service implements the contract
deploy = { workflow = "deploy.yml", environments = ["staging", "prod"] }
```

- `name`: `^[a-z][a-z0-9-]{0,62}$`, and unique.
- `repo`: `owner/name`, the same rule as the GitHub client (exactly one `/`,
  letters, digits, `.`, `_` and `-`, no empty, `.` or `..` part). The code
  shares the function.
- `ingest_host`: 1 to 253 characters of letters, digits, `.` and `-`, and not `.`
  or `..`.
- `deploy.workflow`: a bare `.yml` or `.yaml` file name. `deploy.environments`:
  a non-empty list of unique names (the GitHub client's rule for an environment).
- `admin_url`: checked on the text itself and kept as its parts. It is exactly
  `http://` or `https://` in lower case; then a DNS name in lower case, an IPv4
  address or an IPv6 address in brackets; then an optional `:port` from 1 to
  65535; then exactly `/admin/v1`, with one trailing `/` allowed and dropped.
  Nothing else: no userinfo, `?`, `#`, `%`, `\`, space or other path. Each
  request URL is built from the scheme, host, port, `/admin/v1` and the route.
  Plain `http` is accepted only for an IPv4 address in `100.64.0.0/10` or
  `127.0.0.0/8`, an IPv6 address in `fd7a:115c:a1e0::/48` or `::1`, a name that
  ends in `.ts.net`, or a name with no dot (a tailnet machine name or
  `localhost`). This guards against a mistake in the file, because the token
  would cross the internet in clear text. It is not a check of where the name
  resolves. A name with no dot must begin with a letter, and no label may be
  `0x` and hex digits, because the system resolver reads some numeric-looking
  names, such as `0x08080808`, as IP addresses. `https` may name any host.
- `[ingest] url` (optional): as `admin_url`, with no path in place of
  `/admin/v1`. Any other key in the table is an error.
- A service with no `admin_url` is listed as `no_contract` and shown as "no
  contract yet".
