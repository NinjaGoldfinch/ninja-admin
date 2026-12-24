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

The `github` source (P1-01, P2-04) has `repos`, `ci/{repo}`, `pulls/{repo}`,
`release/{repo}`, `deployments/{repo}/{env}` and `statuses/{repo}`, and one more
for each configured service and environment, `history/{repo}/{env}` (P2-04): a
list of deployments (the same shape as `deployments/`), newest first, that
starts with the live one, then holds the older entries of the same page of
GitHub's deployments list, read down to five distinct release-tag versions that
reached live (the live one counts) or the end of the page, and `[]` when
nothing is live. It is read after every `deployments/` and `statuses/` row of
the sweep has been tried, with no second list call, and is written only when all
its reads succeeded. Any other failure while reading it is recorded on this key
alone (the old body and time stay) and ends the reading of older entries for
that sweep, so it never fails or delays a `deployments/` or `statuses/` row; a
rate limit stops the sweep as everywhere. It is not on the stream, and is
pruned with its service. The board reads it without counting its fetch time.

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

Migration 3 (P1-07) adds `passkeys` (credential id, the 65-byte public key, the
signature counter and two times) and `sessions` (the SHA-256 of the session id
as the key, the passkey, and the created, last-seen and step-up times). The
user handle is in `meta` under `auth.user_handle`. Migration 4 (P2-01) adds
`audit` (see "Audit" under Security): `id` (autoincrement, so never reused),
`at_ms`, `who`, `route`, `action`, `outcome`, `reason`, `status` and `summary`,
with checks on the outcome, the reason and the sizes, and an index on `(action,
outcome, who IS NULL, id)` for the retention rule. `who` is the passkey's row id
and has no foreign key, so rows outlive `--forget-passkeys`. Migration 6 (P2-05)
adds `discord_outbox` (see "Discord lines (P2-05)"): `id` (autoincrement),
`request_id`, `state` (`live`, `failed` or `rolled_back`), `body` (the rendered
line, never the webhook URL), `queued_at_ms`, `attempts`, `next_at_ms`,
`outcome` (`pending`, `sent` or `given_up`) and `done_at_ms`, with checks on all
of them, a unique key on `(request_id, state)` and an index on `(outcome, id)`.
Migrations only go forward: once a version with a new migration has run, an older binary refuses to
start, so going back past it needs a copy of the database made before the deploy.
Migration 7 (P4-02) adds `storage_rollups`, the stored form of a bucket's
`StorageRecord`, kept because Cloudflare keeps analytics for a limited time. One
row for each provider (`r2`), bucket, grain (`hour` or `day`) and start (the
key), with `start_ms` and `end_ms`, `hours` (1 for an hour row, the count for a
day row), `bytes` and `objects`, `download_bytes` and `upload_bytes`,
`operations` (a JSON object of action type to count, at most 128 action types:
the most requested stay, ties by name, the rest are dropped and counted in one
warning) and `updated_at_ms`. Times are milliseconds and days are UTC days. The
bucket name is 3 to 80 characters of `a-z`, `0-9`, `_` and `-`, because
Cloudflare puts a jurisdiction prefix and an underscore before the name of a
bucket in a jurisdiction (`eu_my-bucket`); the prefix is part of the name
everywhere. `bytes` and `objects` are NULL, both or neither, when Cloudflare
sent no storage row for that bucket in that hour: not known, which is not zero.
A day row's `bytes` and `objects` are the largest of the hours that know them
(NULL when none does), and its operations and egress are sums, saturating; a
value above SQLite's integer range is stored as its largest. One write is one
transaction: the hour's rows are replaced, that UTC day's rows are made again
from the day's hour rows, the marker `cloudflare.r2.next_hour_ms` in `meta`
moves, and rows past their keep time are deleted. **Proposed**, not agreed:
hour rows are kept 14 days and day rows 400 days, counted from each row's start.
The snapshot `cloudflare`/`r2` holds the newest whole hour that was read:
`{"provider":"r2","start_ms","end_ms","buckets":[{"bucket","bytes","objects",
"operations","operations_total","download_bytes","upload_bytes"}]}`, buckets
sorted by name, `bytes` and `objects` null when not known. It holds no time from
the hub's clock, so it changes only when the data does.

Migration 8 (P4-03) adds `traffic_rollups`, the stored form of a zone's
`TrafficRecord`. One row for each zone (32 lower-case hex characters), grain
(`hour` or `day`) and start (the key), with `start_ms` and `end_ms`, `hours`
(1 for an hour row, the count for a day row), `requests`, `bytes`, the requests
by the class of the HTTP status the edge returned (`status_1xx` to
`status_5xx`, and `status_other`) and `updated_at_ms`. Times are milliseconds
and days are UTC days. A status from 100 to 599 counts by hundreds; any other
(0, below 100, 600 and over) counts as `other`. A day row's columns are sums of
its hour rows, saturating; a value above SQLite's integer range is stored as its
largest. One write is one transaction: the hour's rows of the zones in the
answer are replaced (a zone that was asked but is not in the answer gets no row
for that hour, and is not stored as zeros), that UTC day's rows are made again
from the day's hour rows, the marker `cloudflare.zones.next_hour_ms` in `meta`
moves (it is independent of the R2 marker), and rows past their keep time are
deleted. **Proposed**, not agreed: hour rows are kept 14 days and day rows 400
days, as for storage. The snapshot `cloudflare`/`zones` holds the newest whole
hour that was read: `{"start_ms","end_ms","zones":[{"zone","name","requests",
"bytes","statuses":{"1xx","2xx","3xx","4xx","5xx","other"}}]}`, zones sorted by
id, `name` being the zone's configured name or null, and holds no time from the
hub's clock. No other table is proposed.

## What the hub never holds

- A deploy SSH key. Hosts are changed only by `ninja-deploy`, called by the
  runner.
- An R2 or B2 key that can read or list objects.
- A long-lived token that can write code. For releases (P3-03) the hub holds one
  signing-only SSH key and, at release time only, asks for a short-lived
  installation token narrowed to the one repository and `contents: write`
  (GitHub adds `metadata: read`). It uses that token for the tag object, the tag
  ref and the release notes, and drops it. See "Releases from the panel
  (P3-03)".
- For a version bump (P3-05) the hub asks for a short-lived token with
  `contents: write` and `pull_requests: write` on the one repository, uses it
  for the commit, the branch and the pull request, and drops it. It never
  merges. The bump token has its own allow-list of five writes and one read.
- More than a signing key for releases. The ed25519 key is read from
  `NINJA_ADMIN_HUB_RELEASE_SIGNING_KEY_B64` into memory only. It is never in the
  config file, the database, a log line, an error, a `Debug` output, an audit
  row or a snapshot. `--check` prints only its fingerprint (the public
  `SHA256:` value that GitHub's Signing keys page shows).

What changes, said plainly. Someone who takes over the hub process could now ask
GitHub for a contents-write token for any repository the App is installed on,
and could sign a tag or a commit that GitHub shows as Verified for the owner.
The hub's own code sends only three requests with such a token (a tag object, a
tag ref and a release body), and one function inside the transport refuses
anything else. A ruleset on the default branches and on `v*` tags is the owner's
way to narrow this; it is not set up by P3-03.
- A service token that is more than a `read` token. The variable of each service
  holds that service's `read` token, in memory only: never in the config file,
  the database, a log line, an error or a `Debug` output. An `act` token is
  never put there; it will have its own variable.
- A GitHub token that can start a workflow, held. (An alpha dispatch, below
  "Alpha builds from the panel", uses the same token made for one dispatch: one
  repository, `actions: write`, one POST, dropped, with a fixed input from the
  config. Its requests count in the release window of 5 a minute.) The everyday installation
  token is narrowed to `read` on `metadata`, `contents`, `pull_requests`,
  `checks`, `statuses`, `deployments` and `actions`, refuses an answer that
  grants more, and is held in memory only and made again after 50 minutes. It is
  unchanged by P2-03. For each dispatch the hub asks for a separate installation
  token narrowed to the one repository and `actions: write` (GitHub adds
  `metadata: read`), refuses an answer that grants anything else or another
  repository, uses it for that one POST and drops it. It is never stored,
  cached, logged, put in an error, a row or a snapshot, and it never goes on a
  GET. Until the owner gives the App Actions write, the token request is
  refused, and the hub says so with one fixed text ("the GitHub App cannot
  start workflows yet"), audits it and does not retry.
- A Discord webhook URL outside memory (P2-05). Its token is in the URL path, so
  anyone who has the URL can post to the channel. The hub reads it from
  `NINJA_ADMIN_HUB_DISCORD_WEBHOOK_URL` and holds only its id and token, in
  memory: never in the config file, the database (the outbox holds the line's
  text only), a log line, an error, an audit row, a snapshot, `--check` output
  or a `Debug` output.
- The Cloudflare analytics token outside memory (P4-02). It is read from
  `NINJA_ADMIN_HUB_CLOUDFLARE_TOKEN` (**Proposed** name) into an
  `AnalyticsToken` and reaches one place, the `Authorization` header: never the
  config file, the database, a log line, an error, a snapshot, `--check` output
  (which says only `set` or `unset`) or a `Debug` output. The collector reads
  Cloudflare's analytics datasets only and never lists a bucket's objects: the
  hub holds no R2 or S3 key (D7), and the one query names no object dimension.
  The account id is not a secret but is used in one place, the request's
  `accountTag` variable, and is in no log line, error, row or snapshot.
- A zone id in a log line, an error, `--check` output, `meta` or a `Debug`
  output (P4-03). A zone id is not a secret either, but it is the key of
  `traffic_rollups` and is in the `zones` snapshot body, because a row and a
  screen must be told apart by zone, so zone ids do reach the database and the
  UI. Beyond those two, and the request's `zoneTags` variable, they go nowhere:
  `Debug` of the config prints `<set>` for each, and `--check` prints only the
  count. A zone's configured name is treated the same way: it is in the `zones`
  snapshot body and on the screen, and never in a log line, an error, `--check`
  output, `meta`, a `Debug` output, the rollups or the request.

## Collection intervals

| Source | Interval |
|---|---|
| Service status over the contract | 5 to 10 seconds. The poller uses 10 seconds, stale after 30 seconds (three intervals, the stream's rule) and `down` after 60 seconds with no good status. The owner agreed all three on 2026-12-14. |
| GitHub runs in progress | 5 seconds while a run the panel started is live. **Proposed**, not agreed. The P2-03 follower uses 5 seconds. |
| GitHub releases, deployments, statuses, pull requests | 60 seconds, agreed by the owner on 2026-12-14. The `history/` rows (P2-04) are read in the same sweep and add no interval. At start, each older entry read costs one status call and, when it has a job, one job call: at most 28 for each environment (14 entries, two calls each), once. Later, an entry whose status is `inactive`, `failure` or `error` with a finished job is settled and costs nothing; each older entry that never settles costs one conditional status call a sweep, and a 304 does not count against GitHub's limit. |
| `ninja-ingest` | 30 seconds, and stale after 90 seconds (three intervals, the stream's rule): agreed by the owner on 2026-12-14. The hosts collector uses it, one pass after the last ended. The limit of 20 seconds for each host's calls (`HOST_DEADLINE` in `collectors/hosts.rs`) is the hub's current value and is still **proposed**, not agreed. |
| Cloudflare analytics | 5 minutes (P4-02, P4-03), two GraphQL requests in each pass: one of cost 3 for the three R2 datasets and, when zones are set, one of cost 2 for each zone (the hub counts the selected `zoneTag` as a node, so 2 for one zone and 20 for ten), stale after 15 minutes (three intervals) for both. **Proposed**, not agreed: ARCHITECTURE's earlier "1 to 5 minutes" stays proposed until the owner agrees. A read is of the newest whole UTC hour, so a value is one to two hours old, and data that Cloudflare adds more than about 55 minutes after an hour ends is missed (the hour is read again each pass until it turns). Zone values are one to two hours old like R2's. At 5 minutes the hub spends 6 of the client's 100 queries in a window of 300 seconds with no zones, and with zones at most 2 passes of 3 + 2N in a window, so at most 6 + 4N: 46 for 10 zones. |

## The hub's API for the UI

Under `/api`, described by an OpenAPI document that the hub generates (as
`riot-proxy` does with `utoipa`). The UI's TypeScript types are generated from
it and a gate step fails when they are out of date.

- `GET /api/stream` is the one SSE stream. It sends a full snapshot on connect,
  then changes, each tagged with a topic (`repos`, `services`, `deploys`,
  `hosts`, `storage`, `traffic`).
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
    `release/` are `repos`, and `deployments/` and `statuses/` are `deploys`
    (`history/` has no topic). For `contract`, the keys that begin with
    `service/` are `services`. Any other `contract` key has no topic. For
    `ingest`, the keys that begin with `host/` are `hosts`, and any other
    `ingest` key has no topic. For `board`, the keys that begin with `deploys/`
    are `deploys`, and any other `board` key has no topic. For `runs` (P2-03),
    the keys that begin with `run/` are `deploys`; the key is
    `run/{service}/{env}`. For `cloudflare` (P4-02, P4-03), the key `r2` is
    `storage`, the key `zones` is `traffic`, and any other `cloudflare` key has
    no topic. `web/src/lib/stream.ts` lists `traffic` among its topics (P4-04).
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
  - `/api/stream` is on `listen` and needs a session (P1-07). It ends when its
    session is revoked or has expired, and the reconnect gets `401`. An open
    stream does not slide its session.
- Read routes: `/api/repos`, `/api/services`, `/api/services/{name}`,
  `/api/deploys`, `/api/hosts`, `/api/audit` (P2-01: newest first, `limit` 1 to
  200 with a default of 50, `before` an id to page, `next_before` in the answer;
  see "Audit" under Security), and two trend routes for the Storage and Traffic
  screens (P4-04, **Proposed**): `/api/storage/trend` and `/api/traffic/trend`
  (see "The screens (P4-04)"). A read route changes nothing.
- Write routes (P2-01 on): each is declared with an action name where its route
  is built (`audit::Routes::write`), and each request on it gets one audit row,
  allowed or refused. Today they are the `/auth` ceremony routes, the two step-up
  routes, `/api/sign-out`, `/api/sign-out-everywhere` and `POST /api/deploys`
  (action `deploy`, P2-03). The board's `GET /api/deploys` shares that path:
  axum joins the two methods, and the guard looks a route up in the writes only
  for methods other than GET and HEAD, so a GET is never audited.

## Security

- **Network.** The hub and all admin listeners are on the tailnet only.
  Tailscale ACLs let the owner's devices reach the hub and only the hub reach
  the admin ports.
- **Sign-in.** Passkey, then a server-side session in an `HttpOnly`, `Secure`,
  `SameSite=Strict` cookie. Thirty days of sliding expiry and an absolute cap.
  The SSE stream uses the same cookie. When the session ends the stream answers
  `401` and the UI goes to sign-in and does not retry in a loop. (D6, Agreed on
  2026-12-15. See "Sign-in (P1-07)" below.)
- **Step-up.** Deploying to production, any `step_up` action and any change to
  the hub's own settings ask for a passkey check made in the last ten minutes.
  (D6, Agreed on 2026-12-15.) A signed-in session renews it with
  `POST /auth/step-up/start` and `/finish`, which run a passkey assertion exactly
  as sign-in does and then set `step_up_at_ms` on that session only: no new
  session, no cookie. A write route is declared with a step-up rule: `No`,
  `Required` (a stale or missing session is refused) or `WhenSignedIn` (a stale
  session is refused, a request with no session goes on; the two registration
  routes use it, because first-run registration has no session). A refused
  request gets `403`, `Content-Type: application/json`, `Cache-Control:
  no-store` and the body `{"error":"step_up_required"}`. That is the one refusal
  with a body, so the UI can tell it from a `401` and from a plain `403`. A
  handler that needs step-up for some requests only (a production deploy) refuses
  from inside with the same function, `auth::step_up_required()`.
  Sign-out-everywhere has no step-up on purpose: it only takes access away.
- **Service tokens.** One per service, hashed where the service stores it,
  rotated by hand.
- **Secrets.** Read from a root-owned environment file into memory. Never in the
  repository, the config file, a log line or the audit log, not even partly.
  Examples use obvious placeholders such as `<ACCOUNT_ID>`. The Discord webhook
  URL (`NINJA_ADMIN_HUB_DISCORD_WEBHOOK_URL`, P2-05) is one of these secrets: it
  is checked at start, held in a type with no `Display` and a redacted `Debug`,
  and `--check` says only whether it is set.
- **Audit.** Every write route records who, what, the request, and whether it
  was refused (P2-01, table `audit`, migration 4). One row for each request on a
  declared write route, whatever happens, refusals by the guard (`421`, `401`,
  `403`, `429`) included. A row has: `id` (never reused), `at_ms`, `who` (the
  internal row id of the passkey behind the session, or of the passkey that just
  signed in, or none), `route` and `action` (both fixed by the route's
  declaration), `outcome`, `reason`, `status` and `summary`.
  - **Outcome.** `allowed`, `refused`, or `unfinished`, which means the hub
    reserved the row and may have acted: the hub stopped, or the database failed,
    before the row could be finished. It is never rewritten later, and `GET
    /api/audit` returns it as it is.
  - **Reason.** Set for a refusal only, from a fixed list: `wrong_host`,
    `no_session`, `csrf`, `rate_limited`, `locked_out`, `step_up_required`,
    `not_allowed`, `check_failed`, `bad_request`, `method_not_allowed`,
    `unavailable`, `github_refused`, `other`.
  - **Summary.** A JSON object of at most 512 bytes built only from fixed keys
    and values that are static text, integers or booleans (the type has no way to
    take text made at run time), with one exception: `Checked` text, whose type
    has a private field and three constructors only: the registry's service name
    (at most 64 bytes), a version that passes `is_release_tag`, and a validated
    break-glass reason, cut on a character boundary so that its JSON-escaped form
    is at most 200 bytes (`reason_cut: true` when cut). Nothing else can become
    checked text, and its `Debug` prints none. It holds the name of the check that failed
    (`{"check":"setup code"}`), `{"authority":"first_run"|"session"}` for
    registration, `{"passkey":<row id>}` for sign-in and step-up, and
    `{"sessions":<n>}` for sign-out-everywhere. Never a body, a header, a cookie,
    a challenge, a setup code, a credential id, a public key, a session id or a
    digest, and never the request path or query.
  - **Retention.** A row's kind is its action, its outcome and whether `who` is
    empty. Each kind keeps its newest 2,000 rows (`AUDIT_KEEP_PER_KIND`), pruned
    in the same transaction that inserts a row or sets its outcome. A row is
    therefore pushed out only by 2,000 newer rows of the same action, outcome and
    signed-in state, so a flood of requests with no session cannot remove
    signed-in history, and the table stays small. The owner agreed the 2,000 for
    each kind (card, 2026-12-15). A known limit: a reservation still in flight
    could be pruned by 2,000 newer reservations of the same kind, and its finish
    then fails closed with an empty `503`; with one owner this cannot happen in
    practice.
  - **Fail closed.** The guard reserves the row (as `unfinished`) before the
    handler runs. If it cannot, the answer is an empty `503` and the handler does
    not run. After the handler it sets the outcome; if it cannot, the answer is a
    new empty `503` that carries nothing from the handler's answer (no cookie, no
    body) and one fixed error line is logged. A refusal by the guard needs its row
    too, or the answer is `503`, with one exception: past 30 refused rows with no
    session in a minute (`ANON_REFUSED_PER_MINUTE`, the hub's own value, on the
    injected clock) a further such refusal is answered as before without a row,
    and one fixed log line a minute counts the dropped rows. A row with a session,
    a reserved row and a finish are never dropped.
  - **Read-only.** `GET /api/audit` needs a session and no step-up. No route
    edits or deletes a row. Rows keep their `who` after `--forget-passkeys`
    (there is no foreign key), and passkey ids start again after it.
- **ninja-ingest.** Its read routes take no token (only `POST /v1/ingest`
  does). The hub sends it no credential, so who may read ingest rests on the
  tailnet and on where ingest listens. The owner agreed on 2026-12-14 that the
  hub reads ingest over the tailnet with no token.

### Sign-in (P1-07)

The hub speaks plain HTTP and needs a proxy that ends TLS in front of it (for
example `tailscale serve`, or nginx on the tailnet address with the owner's own
name), because WebAuthn works only in a secure context. The hub never reads
`X-Forwarded-*`, `Forwarded` or `Tailscale-*` headers, for any purpose. No real
authenticator has been tried: the owner's check with a real passkey on the
tailnet comes after P1-08.

**Config.** `[auth]` is optional. `rp_id` is a lower-case DNS name that is not
an IP address, or `localhost`. `origin` is exactly `https://` and `rp_id`, with
an optional port that is not 443, or `http://localhost` with an optional port
that is not 80 when `rp_id` is `localhost`. `hosts` lists the `Host` values to
answer on (lower-case DNS names, and IPv4 literals too, each with an optional
port) and defaults to the origin's host and port. Without `[auth]` the hub
starts and warns, every `/api` request is `401` and every `/auth` request is
`404`.

**The guard.** One layer over the whole main router acts on `/api`, `/api/…` and
`/auth/…`, and on nothing else (`/healthz`, `/readyz` and the UI are open, so
the deploy's health check works on a loopback `Host`). The order on `/api` is:
`Host` (`421`), the session (`401`), CSRF (`403`), then a method that is neither
`GET` nor `HEAD` on a path that is not a declared write route gets an empty
`405` and no handler runs (so no write handler can be reached without an audit
row), then the step-up rule, the reservation of the audit row, the handler and the
finish of the row. On `/auth` it is: `Host` (`421`), CSRF (`403`), a path no route
declared (`404`), the same `405` rule, the rate limit (`429`), the session lookup,
the step-up rule, the reservation, the handler and the finish. A request is a
write when its method is not `GET` or `HEAD` and its exact path is a declared
write route; only such requests get audit rows (see "Audit" under Security),
and a refusal by the guard on one records its row with its reason. A request on
any other path records nothing. Without `[auth]` there are no write routes: the
guard answers as before and nothing is recorded. The `Host` header must be
one header, equal to one of `hosts` ignoring ASCII case, and the request target
must not be in absolute form; this stops a rebound DNS name reading `/api`. CSRF:
on every request a `Sec-Fetch-Site` header, when present, must be `same-origin`
(or `none` on `GET` and `HEAD`), because another machine of the tailnet is the
same site and `SameSite=Strict` alone does not stop it; every method but `GET`
and `HEAD` needs an `Origin` equal to `origin` and `Content-Type:
application/json`. No CORS header is ever sent. A refusal has an empty body,
except the step-up refusal (`403 {"error":"step_up_required"}`, see Step-up).
Every `/auth` answer and every `/api` answer but the stream has `Cache-Control:
no-store`. The admin listener (`/admin/v1`) has no sessions and none of these
routes.

**Cookie.** `__Host-ninja-admin-session=<43 characters>; Path=/; Secure;
HttpOnly; SameSite=Strict; Max-Age=<seconds to the absolute cap>`, with no
`Domain`. `Secure` is always there. Only a successful sign-in sets it, and
sign-out clears it (`Max-Age=0`). The value is 32 random bytes in base64url.

**Sessions.** A session is made in one place only: a sign-in whose signature
verified. The table keeps `SHA-256(id)`, never the id. A session is valid while
less than 30 days have passed since it was last used and less than 90 days since
it was made. `last_seen` is written at most once a minute, and the database alone
decides the idle limit (the cookie is not re-sent). At most 32 sessions are
kept; the oldest goes. A clock that goes back does not end a session, and a
step-up in the future is not fresh (a new step-up sets the time to now even
then). A sweep every 60 seconds deletes expired
rows. Revoking, signing out and the sweep wake each open stream, which re-checks
its session and ends if it is gone; the browser then reconnects and gets `401`.
A sign-in that sends a session cookie ends that session (no fixation). A new
sign-in is also the step-up: `step_up_at_ms` is set to now, and
`auth::require_step_up(&Session, now_ms)` refuses with `403` when it is ten
minutes old or more. A step-up from a session (`/auth/step-up/*`, below) sets
the time to now on that session only; it does not change `created_at_ms`, so the
90-day cap does not move.

**Routes** (bytes are base64url with no padding; every body is JSON; every POST
needs `Origin`, `Content-Type: application/json` and the right `Host`; bodies
are at most 32 KiB):

| Route | Request | Answer |
| --- | --- | --- |
| `GET /auth/state` | none | `200 {"first_run": bool, "setup_code_set": bool}`. `first_run` is true while no passkey exists. Read from the database each time. |
| `POST /auth/register/start` | `{"setup_code"?: string}` | `200` `PublicKeyCredentialCreationOptions` as JSON: `rp {id, name}`, `user {id, name, displayName}`, `challenge`, `pubKeyCredParams [{type:"public-key", alg:-7}]`, `authenticatorSelection {residentKey:"required", requireResidentKey:true, userVerification:"required"}`, `attestation:"none"`, `excludeCredentials [{type, id}]`, `timeout`. `403` when registration is not allowed. |
| `POST /auth/register/finish` | `{"setup_code"?: string, "response": {"clientDataJSON", "attestationObject"}}`. The hub ignores `id`, `rawId` and `type` (the credential id comes from the attestation). | `200 {"ok": true}` and no session; the owner then signs in. `403` for any failure. |
| `POST /auth/login/start` | `{}` or empty | `200 {"challenge", "rpId", "userVerification":"required", "allowCredentials":[], "timeout"}` (discoverable credentials, so no id is published). |
| `POST /auth/login/finish` | `{"rawId", "response": {"clientDataJSON", "authenticatorData", "signature"}}`. The hub ignores `id`, `type` and `userHandle`. | `200 {"ok": true}` with `Set-Cookie`. `403` for any failure. |
| `POST /auth/step-up/start` | `{}` or empty, with a session | `200`, the options of `login/start`; the challenge is bound to this session. `401` with no session. |
| `POST /auth/step-up/finish` | as `login/finish`, with the same session | `200 {"ok": true}`, no `Set-Cookie`; sets `step_up_at_ms` on this session. `403` for any failure, `401` when the session is gone. |
| `GET /api/audit` | `?limit=1..200` (default 50), `?before=<id>` | `200 {"items": [{id, at_ms, who, route, action, outcome, reason, status, summary}], "next_before": id or null}`, newest first. `before` is 1 to 19 digits; anything else, an unknown or repeated key, or a `limit` outside 1 to 200 is an empty `400`. |
| `GET /api/storage/trend` | none: any query string, an empty one included, is an empty `400` | `200 {"days":30,"hours":48,"truncated":bool,"buckets":[{"bucket","day":[P],"hour":[P]}]}`, P being `{start_ms, hours, bytes (or null), objects (or null), operations_total, download_bytes, upload_bytes}`, points ascending by `start_ms`. At most 30 day rows (the clock's UTC day and the 29 before) and 48 hour rows for each bucket, at most 64 buckets (the first by name; `truncated` is true when more existed), and a hard `LIMIT` of 20,000 rows read. Not audited. `503` with fixed text when the database fails. **Proposed**. |
| `GET /api/traffic/trend` | as above | `200 {"days":30,"hours":48,"zones":[{"zone","day":[Q],"hour":[Q]}]}`, Q being `{start_ms, hours, requests, bytes, "1xx", "2xx", "3xx", "4xx", "5xx", "other"}`, ascending. The same windows, and only the zones in `[cloudflare].zones` (at most 10); an empty list without `[cloudflare]`. Not audited. **Proposed**. |
| `GET /api/session` | none | `200 {"signed_in": true}`; `401` when there is no valid session. The UI calls it after a stream error, because `EventSource` cannot see the status. |
| `POST /api/deploys` | `{service, env, version, request_id, break_glass_reason?}`, at most 4 KiB, unknown fields refused | `202 {request_id, service, env, version, run_id, run_url}`; every other answer is in "Dispatch and follow (P2-03)". |
| `POST /api/sign-out` | `{}` | `200`, deletes this session, clears the cookie. |
| `POST /api/sign-out-everywhere` | `{}` | `200`, deletes every session, clears the cookie. |

Every request on a write route above (all but the `GET`s) records one audit row.
Any route can also answer `421` (wrong `Host`), `403` (CSRF), `429` with
`Retry-After` (rate limit) or `503` (the database or the random source failed, or
the audit row could not be written; never a weaker id). A write route can answer
`403 {"error":"step_up_required"}`. The UI treats `401` on `/api/*` as "signed out".

**Registration.** Algorithm: ES256 only (COSE -7). A later small task adds
EdDSA or RS256 if a device of the owner's needs it. It is open (1) while no
passkey exists and the request carries the setup code, or (2) from a valid
session whose step-up is under ten minutes old at start and at finish, and the
finish must come with the same session that started it. At most 8 passkeys. A
refusal is the same answer whatever the reason. First run: the owner makes a
code (for example `head -c 20 /dev/urandom | base32`), puts its SHA-256 as 64
hex characters in `NINJA_ADMIN_HUB_SETUP_CODE_SHA256` in the root-owned
environment file, restarts, types the code on the sign-in screen (trimmed of
ASCII white space, at most 256 bytes, compared as digests over all 32 bytes),
registers, signs in, then removes the variable. The code is checked at start and
at finish, is never logged or stored (only its digest is held), and is ignored
once any passkey exists. The passkey is stored with `INSERT … WHERE (SELECT
count(*) …) < max` in one statement, so two racing first-run finishes make one
passkey.

**The UI.** It calls `GET /api/session` before it opens the stream: `401` shows
the sign-in screen, and any other failure shows "Cannot reach the hub." with a
retry button. On a stream error it runs one session check at a time; `401`
closes the stream and shows sign-in for good. While the browser is still
retrying (`readyState` 0) the UI does nothing. If the browser has given up
(`readyState` 2, for example after a 502 or 503 from a proxy while the hub
restarts) and the check does not say `401`, the UI opens a new stream after 2,
4, 8, 16, then 30 seconds, reset by a good open, with a fresh session check on
each failure. At most one timer is pending and closing the stream cancels it.
While the UI waits and retries, the screens keep their last rows and the status
is "connecting". The header has a "Sign out" button: on success the stream is
closed and sign-in shows; on failure it shows a fixed text and checks the
session again. There is no "sign out everywhere" button yet. A sign-in opens a
new stream. A first-run registration is followed at once by a sign-in, because
registering does not sign in. The setup code goes only in POST bodies. The
Release and deploy page shows, under each service, one block for each of the
hub's `offers`: a "Deploy to staging" or "Deploy to production" button, the version it
would deploy, and the reason in fixed text when it is off (see "The deploy
button (P2-04)"). The Audit screen reads `GET /api/audit` over HTTP when it
opens and on Refresh (it is not on the stream), lists the rows newest first with
"Load older" for the next page, shows an `unfinished` row as a warning, and
shows sign-in on a `401`. The Storage and Traffic screens (P4-04) show the
`cloudflare` snapshots from the stream and read their trend from the two trend
routes when they open and again when the snapshot's hour changes. A bucket with
no size shows "no size yet", never 0, unless an earlier hour or day had one, and
then it shows "(last known <UTC date and hour>)". A stale snapshot adds
"(stale)" to the hour's caption, in the warning tone. A zone shows by its
configured name, or, without one, as the first 8 characters of its id and an
ellipsis; the whole id is in its `title`. Zones are sorted by what is shown,
then by id, and a note under the table says how to name a zone only when one has
no name. The tables group their columns under "Newest hour" (the hour of the
caption), "Stored" and "Trend", with number columns aligned right. Traffic has
a column for each of 2xx, 3xx, 4xx and 5xx (a 5xx count above 0 in the loss
tone), and shows 1xx and other in the row when they are above 0. Storage shows
the operations total with the top three action types under it, and Downloaded
and Uploaded, both "at least". The trend lines are small SVGs drawn by hand with
attributes and classes only: the page's Content-Security-Policy refuses inline
styles, so there is no `style` attribute and no `style:` directive. Points are
placed by time, so a missing hour or day is a gap, and fewer than two known
points show "no trend yet". A line of a flow (requests, operations) starts its
scale at 0; the size line runs from its own lowest to its highest value, and is
flat in the middle when both read the same. The lowest and highest value are
written under each line, in the column's format, and in its `aria-label`.

**Checks.** The challenge is 32 bytes from the injected random source, kept in
memory only, used once (removed when a finish handler reads it, whether the
check passes or fails; a refusal by the guard before the handler leaves it),
valid for 5 minutes, at most 16 at a time (a new one drops the oldest).
`clientDataJSON` is at most 4 KiB, is verified as received and never
re-serialised: `type` is `webauthn.create` or `webauthn.get`, the challenge is
compared over every byte, `origin` equals `origin`, `crossOrigin` is absent or
false, and `topOrigin` is refused; unknown fields are ignored, but an object
with a repeated key, at any depth, is refused. `authenticatorData`: `rpIdHash`
equals `SHA-256(rp_id)`; UP and UV are required; BE, BS and the reserved bits
are ignored; a registration needs AT and a sign-in refuses it; ED is allowed,
and then exactly one well-formed CBOR map must follow and reach the end,
otherwise nothing may follow. The credential id is 1 to 1023 bytes. The COSE key
must hold 1 = 2, 3 = -7, -1 = 1 and 32-byte x and y. The attestation object is
one CBOR map with exactly `fmt` (`none` or `packed`), `attStmt` (a well-formed
map, never read) and `authData`. The signature is checked by `ring` over
`authenticatorData` and `SHA-256(clientDataJSON)` (`ECDSA_P256_SHA256_ASN1`)
against the stored 65-byte key. Signature counter: if the stored or the new
counter is not zero, the new one must be greater, otherwise the sign-in is
refused and logged as possible cloning; two zeros are allowed, because synced
passkeys report 0. The CBOR reader (`auth/cbor.rs`) reads definite lengths only,
refuses tags, floats, a repeated map key, nesting over 8 and input over 8 KiB,
and checks each length against the bytes left before it allocates. Hand-written
parsing is acceptable here because only two formats and one algorithm are
accepted, the attestation statement is never trusted (trust comes from the setup
code or a session, not from the maker), and the vectors of the W3C specification
and byte-flipping tests pin it.

**Limits.** One limiter for the whole hub, on the injected clock, never keyed on
an address or a header (behind a proxy every request has one peer): 30 `/auth`
write requests (any method but GET and HEAD on a declared write path) per 10
minutes, and after 5 failed finishes or setup codes, finishes and setup codes
are refused for 15 minutes. A refusal is `429` with `Retry-After`. Any device
that can reach the hub can therefore hold sign-in closed for 15 minutes; on a
tailnet of the owner's devices that is acceptable. Step-up requests count in the
same budget and the lockout applies to `step-up/finish`, so any device that can
reach the hub can hold step-up closed in the same way. The owner can still
deploy by hand with `deploy.yml`.

**Step-up.** `step-up/start` needs a valid session (else `401`) and issues a
challenge of its own kind, bound to the digest of that session. `step-up/finish`
runs the same code as `login/finish` (body, challenge, credential, signature, user
presence and verification, the counter rule, the lockout count), refuses a login
or registration challenge, and requires the request's session to be the session
that started it, compared over every byte. A step-up challenge is in turn refused
by `login/finish` and `register/finish`. Any registered passkey may step up (there
is one owner, and each passkey was added with the setup code or a fresh step-up);
the row's `who` is the session's passkey and its summary names the passkey that
stepped up. One transaction stores the counter and last-used time and sets
`step_up_at_ms` to now on that one session; it must change exactly one row, or the
whole transaction is rolled back and the answer is an empty `401` (the session
ended meanwhile).

**Logging.** A fixed event name and an enum reason only. Never logged, returned
or put in `Debug` output: a credential id, public key, challenge,
`clientDataJSON`, cookie value, session id or its digest, setup code, or any
header value.

**Lost passkey.** On the box: `ninja-admin-hub --config <path>
--forget-passkeys` deletes every session and every passkey in one transaction,
prints `removed N passkeys and M sessions` and exits 0, with no listener and no
logged value. Registration is then open again, with a setup code only. A running
hub reads the passkey count from the database each time, so it sees this at
once.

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
- **Offers (P2-04).** Each stored body also has `offers`: one entry for each
  configured environment among `staging` and `prod`, in that order, with
  `environment`, `version` (the latest release's tag, or `null` when there is
  none) and `refusal` (`null` when a deploy of that version would be allowed, or
  a refusal name of `deploy_checks`). It is `deploy_checks::check` over the same
  stored inputs, with the step-up treated as fresh (the button asks for it at
  the click, so `step_up_required` never appears here) and no break-glass text,
  so it makes no GitHub call and holds no time. A service with no `deploy` table
  has an empty list. It is a preview: `POST /api/deploys` stays the real check
  and reads the tag's statuses live. The structure is `BoardRow`, which
  flattens `DeployRow` and adds `offers` and `rollback`, so a reader of
  `DeployRow` ignores them.
- **Rollback (P2-04).** Each stored body also has `rollback`, after `offers`: one
  entry for each configured environment among `staging` and `prod`, in that
  order (none for a service with no `deploy` table), with `environment` and
  `versions`, newest first. A version is listed when its entry in
  `history/{repo}/{env}` reached live (the rule of `live_entry`, shared as
  `reached_live`), its job version has the shape of a release tag, it is not the
  environment's live version and it was not listed before. At most four are
  kept (the collector reads for five including the live one). A main build's
  label (`v<semver>-main.<hex>`, from kage-api's Staging main workflow) is never
  listed and does not count towards the five versions read (agreed by the owner
  on 2026-12-16). When the live
  version is not known, `versions` is empty. Each has `version` and `refusal`:
  the refusal of `deploy_checks::check` for it, step-up treated as fresh and no
  break-glass text, except that `statuses_unknown` is shown as `null`, because
  `statuses/{repo}` holds only the latest release and the live versions, and the
  POST reads that tag's statuses itself (a version once live in production has
  `prod/deployed`). `under_way` and the other refusals are kept. The history is
  read without counting its fetch time and its views never reach `in_progress`,
  `staging`, `production`, `behind`, `mismatch` or `offers`: an old, failed or
  missing `history/` row changes nothing else. The list is the hub's best
  knowledge of what is still on the host and no limit.
- **Inputs.** `release/{repo}`, `statuses/{repo}` and
  `deployments/{repo}/{env}` of `github`, for the service's configured
  environments, `history/{repo}/{env}` of `github` (for `rollback` only, and not
  counted toward the row's time), and `service/{name}` of `contract`. A body that does not parse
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
  body of that service's stream item. It needs a session (P1-07).
- **Limits.** "Behind" is judged against the latest release only: when it has
  not passed staging there is no mark, even if an older release did, and a
  production tag newer than `releases/latest` (a prerelease) shows as behind. A
  deploy that starts and ends between two GitHub sweeps (60 seconds) can show a
  mismatch until the next sweep, so anything that later alerts on mismatch must
  wait for it to hold. A run that has not yet created its deployment is not
  seen.

### Deploy checks (P2-02)

`crates/hub/src/deploy_checks.rs` answers "may this version be deployed to this
environment now?". It is pure: no route, no GitHub call, no clock, no I/O and no
logging. P2-03 calls it. It is the hub's early answer: for a service with
staging, the deploy action inside the run (`require-status`) still enforces the
staging rule; for a service with no staging nothing in the run does, so the
step-up is the approval.

- **Inputs.** The registry entry, the board row (`DeployRow`), the
  `statuses/{repo}` list, and a request: environment, version, whether the
  session's step-up is fresh (the caller passes a bool) and an optional
  break-glass reason.
- **Order.** The first refusal wins: `no_deploy`, `environment`, `version`,
  `no_gate` or `break_glass_reason`, `already_live`, `under_way`; then staging
  is allowed with no step-up; for production the gate is picked (no staging
  configured, passed, break-glass, or `not_passed_staging` /
  `statuses_unknown`), and last `step_up_required`. A version that has not
  passed staging is told so first, with no passkey prompt.
- **Reasons, next to `ngf-deploy`'s.**

  | name | `ngf-deploy` |
  |---|---|
  | `no_deploy` | "has no deploy.yml yet" (the hub knows the config, not the file) |
  | `environment` | "-e takes prod or staging" |
  | `version` | "-v needs a version", and in part "has no tag" |
  | `already_live` | "already live on <env>; nothing to do" (no `-f`) |
  | `under_way` | "a deploy of <v> to <env> is already under way" |
  | `not_passed_staging` | "has passed neither staging (staging/smoke) nor prod before (prod/deployed)" |
  | `statuses_unknown` | none (hub only: `ngf-deploy` reads any tag) |
  | `no_gate` | "-b is for prod; staging has no gate" |
  | `break_glass_reason` | "-b needs a reason" (empty only) |
  | `step_up_required` | none (hub only); the name the audit log and the 403 body already use |

  `ngf-deploy` reasons the hub cannot know or does not need: "has no
  releases" and "has no tag" (the hub does not hold every tag), "unknown
  service" (the route resolves it first), "gh is not logged in" and "needs gh",
  and the option errors.
- **In progress.** A run of any version in that environment blocks, which is
  wider than `ngf-deploy` (same version only). Each `deploy.yml` puts runs of
  one environment in one concurrency group anyway.
- **No staging (2026-12-15).** A service whose `deploy.environments` has no
  `staging` (today only ninja-admin) is not held to the staging rule: a
  production deploy of it needs a fresh step-up and no written reason. It is
  read from the registry entry alone.
- **Step-up (O4, 2026-12-15).** Every production deploy needs a fresh step-up;
  a staging deploy does not.
- **Version.** `v`, three runs of ASCII digits separated by dots, then
  optionally `-` and ASCII letters, digits and dots; at most 64 bytes; not
  trimmed. This is the rule of this repository's `deploy.yml`.
- **Break-glass.** It skips only the staging rule, never `already_live` or
  `under_way`. It needs a fresh step-up and a reason: trimmed, 10 to 300
  characters (the hub's own range), one printable line (no control character,
  no whitespace but the plain space, no invisible or bidi character). It is
  refused with `no_gate` for staging and for a service with no staging. A
  reason given for a version that has passed is not used: the result is
  `Gate::Passed` and the reason is dropped. The text is never logged;
  `BreakGlassReason` prints as redacted, and `as_str` is for P2-03's audit row.
- **For P2-03 (done, see below).** Pass `break_glass` to the workflow only for
  `Gate::BreakGlass` (a no-staging service's `deploy.yml` has no such input);
  answer `step_up_required` with the existing 403 body; read the requested
  tag's statuses before calling the check, so that a rollback to a version
  that is live nowhere is not refused `statuses_unknown`.
- **Limits.** The check believes the row it is given and cannot tell a row that
  was never read, or is stale, from a true "nothing live, nothing running"
  (P2-03 decides what a stale row means). There is no force. A host changed by
  hand with `ngf-host` is not seen.

### Release rules (P3-01)

`crates/hub/src/release_rules.rs` answers "may this version be released at this
commit now?". It is pure: no route, no GitHub call, no clock, no I/O, no
logging, and nothing in it creates, moves or deletes a tag. Nothing calls it
until P3-03, which reads the inputs at the moment of the release, calls the
check, then the version-file check (P3-02), and only then signs a tag, holding
the `Allowed` and the `Matched` that come back. `Allowed` has private fields and
no public constructor, so only `check` makes one. The rules
follow the factory's `src/factory/release.py` (read at `570d02f`), with the
differences listed below.

- **Inputs.** The service's registry entry; a `Candidate` (the full commit id,
  whether it is on the default branch, its check runs and its commit
  statuses); the repository's tags, read whole; and the requested version, which
  is the whole tag name as typed (nothing is trimmed or folded).
- **The `release` table.** A service can be released only when it has one:
  `release = {}` turns it on with the defaults, and a service without it is
  refused `no_release`. `release.tag_pattern` defaults to `v<semver>`.
  `release.required_checks` (default none) names checks that must be on the
  commit. Unknown keys are errors.
- **The pattern's grammar.** A prefix and then exactly one `<semver>`, with no
  other `<` or `>`. The prefix is 0 to 32 ASCII letters, digits, `-` and `_`; it
  does not begin with `-` and does not end in a digit, so every tag it makes is
  a valid ref name. It is checked when the config is read, and the error names
  `release.tag_pattern` and never holds the value. `required_checks` has at
  most 32 entries, each 1 to 100 characters, with no control character, no
  white space at either end and no repeat.
- **A stable tag** is the prefix, exactly, and then `MAJOR.MINOR.PATCH`: three
  runs of ASCII digits joined by single dots, each `0` or without a leading
  zero and fitting `u64`, at most 64 bytes in all. A pre-release (`-rc.1`),
  build text, another prefix, a leading zero and a number too big for `u64`
  are not stable. Versions are ordered by number, so `v2.9.0` is below
  `v2.13.0`. Only stable tags are listed and compared; no pre-release tag counts
  as the latest or toward any limit, and the list has no cap.
- **What counts as green.** A check run is green when its status is
  `completed` and its conclusion is `success`, `neutral` or `skipped`. A commit
  status is green at `success`. A run with any other conclusion (`failure`,
  `timed_out`, `cancelled`, `action_required`, `stale`, `startup_failure`, none,
  or a value the hub does not know) and a status at `failure`, `error` or an
  unknown state are failed. A run that is not `completed` and a status at
  `pending` are pending. A required name must equal, exactly and with case, a
  run's name or a status's context; with no required name there must be at
  least one check run (a status alone, such as `prod/deployed` left by an
  earlier deploy, is no proof of CI). Failed is told before pending, and pending
  before missing. Every run of the commit counts.
- **Order.** The first refusal wins: `no_release`, `version`, `tag_exists`,
  `not_higher`, `commit`, `not_on_default_branch`, `checks_failed`,
  `checks_pending`, `checks_missing`. A request equal to an existing stable tag
  is `tag_exists`, because that rule runs first.
- **Reasons, next to the factory's kinds.**

  | name | meaning | the factory |
  |---|---|---|
  | `no_release` | the service has no `release` table | `not_enabled` |
  | `version` | not the pattern's prefix and `MAJOR.MINOR.PATCH` | `bad_tag` |
  | `tag_exists` | a tag of that exact name exists, at any commit and of any kind | `exists` (its `released`, `tag_moved` and `tag_gone` are about the factory's own rows) |
  | `not_higher` | not strictly above the latest stable tag | `not_higher` |
  | `commit` | not a full id (40 or 64 characters of `0-9a-f`), or the statuses are of another commit | `commit` |
  | `not_on_default_branch` | the caller says the commit is not on the default branch | none: the factory tags only the head (`no_head`, `head_moved`) |
  | `checks_failed` | a check run or status failed | `checks` |
  | `checks_pending` | a check run or status has not finished | `checks` |
  | `checks_missing` | a required check is absent, or there is no check run | `checks` |

  Factory kinds with no hub name here: `unknown_project` (the route resolves
  the service), `no_app`, `token`, `tags`, `fetch` and `not_fetched` (errors of
  a read, which P3-03 maps), `in_progress`, `lost`, `released`, `tag_moved` and
  `tag_gone` (the factory's own rows), `not_confirmed`, `way_in`, `notes` and
  `decided_by` (P3-03's request).
- **The reads** are on their own trait, `ReleaseReads`, in
  `sources/github.rs`, with a real client and a fake. All are GETs within the
  App's existing read permissions: `tags` (`GET /repos/{o}/{r}/tags`, 100 a
  page, up to 2,000 tags; reaching the page cap is an error and never a short
  list), `compare` (`GET /repos/{o}/{r}/compare/{base}...{commit}`, where the
  commit is on the branch only when the answer is `behind` or `identical` with
  nothing ahead; any other or unknown status is false and a 404 is an error)
  and `check_runs` (`GET /repos/{o}/{r}/commits/{commit}/check-runs`). The
  commit statuses reuse `ref_statuses`. Commits are named by a full id only,
  never a branch name or a short id, which GitHub also answers for but which
  can move. No collector or route uses these reads until P3-03. A fourth read,
  `file_at`, is described under the version file below.
- **Version file (P3-02).** `crates/hub/src/version_file.rs`, pure like the
  rules and likewise unused until P3-03. The `release` table gains
  `version_file = { path = "...", kind = "..." }`: both keys are required inside
  it, unknown keys are errors, and when the key is absent the value is
  `Cargo.toml` and `cargo`. The default keeps `release = {}` working for a Rust
  service, and a wrong default refuses the release (`version_file_missing`)
  instead of skipping the check, so there is no "none". A Node service writes
  `{ path = "package.json", kind = "npm" }`; kage-recorder must. A Python
  service writes `{ path = "pyproject.toml", kind = "pyproject" }`, which reads
  `version` of the top-level `[project]` table; a version listed in
  `project.dynamic` is `version_file_no_version`. `kind` is exactly `cargo`,
  `npm` or `pyproject`. `path` is 1 to 200 bytes in parts joined by `/`,
  each of ASCII letters, digits, `.`, `_` and `-`, with no empty part, no `.` or
  `..` part and no `..` anywhere, so no leading `/`. Both are checked when the
  config is read, and the errors name the key and never hold the value. One file
  is named for each service.
  - **The read.** `ReleaseReads::file_at(repo, path, commit)` is one GET of
    `/repos/{o}/{r}/contents/{path}?ref={commit}`, with the full commit id
    always sent (the route also answers for a branch name, a short id and no
    `ref`, so those are refused before any request). The body is read as JSON
    and decided by its kind: an array (a directory) and any `type` other than
    `file` are missing; a `size` over 64 KiB, or `encoding` `none`, is too
    large, decided before the content is looked at; the content has its line
    feeds and carriage returns removed (GitHub wraps it every 60 characters),
    is decoded as base64 and must be as long as `size`. A 404 is missing. Any
    other status keeps the usual mapping: a 403 is an error, never missing. The
    fake reads `fixtures/github/repos/{repo}/contents/{commit}/{path}.json`.
  - **How a version is read.** `cargo`: the file is TOML. W is `version` under
    `[workspace.package]` and P is `version` under `[package]`. If W is there it
    must be a non-empty string, else `version_file_no_version` (P is not tried).
    If W and P are both strings and differ, the answer is
    `version_file_ambiguous`: the hub would take W, riot-proxy's workflow takes
    whichever line comes first, and the hub cannot know which a service's
    workflow uses. Otherwise the version is W, or else a non-empty string P.
    `version.workspace = true` is a table, so it resolves only through W.
    `npm`: the file is JSON, a top-level object, and `version` must be a
    non-empty string. `pyproject`: the file is TOML, the top-level `project`
    must be a table, a `dynamic` that is present must be an array of strings
    without `version` (also when a static version is there), and `version` must
    be a non-empty string; each failure is `version_file_no_version`. A version
    is returned exactly as written, never trimmed. No refusal holds the parser's
    text or any text from the file.
  - **The refusals,** in order: `version_file_missing`, `version_file_too_large`
    (over 64 KiB decoded), `version_file_not_utf8`, `version_file_unparseable`,
    `version_file_no_version`, `version_file_ambiguous` and `version_mismatch`.
    `FileRefusal` holds no data, and `meaning()` is fixed text.
  - **The comparison.** The services' workflows compare the tag with `v` and the
    file's version (riot-proxy, scripts/release-version.sh) or with the tag after
    `refs/tags/v` (kage-recorder): one exact text comparison with no trimming.
    `matches(pattern, tag, file_version)` is true only when the tag is the
    pattern's prefix followed by `file_version`, byte for byte; it is for a
    preview where there may be no `Allowed` yet. `check(&Allowed, file_version)`
    is `Ok` only when the file's version equals `MAJOR.MINOR.PATCH` of the
    `Allowed` in plain decimal, which is the same comparison because the
    `Allowed`'s tag is the prefix and that text; it takes no pattern, so a caller
    cannot pass the wrong one. It returns a `Matched`, with private fields and no
    public constructor, that P3-03's signing code takes as proof that the release
    rules and the version-file check both passed. It does not prove where the
    file was read: P3-03 must read it at `allowed.commit()`.
- **Differences from the factory.** Stable versions only, and pre-release tags
  never count (the factory allows and orders `-rc.N`). Any commit on the
  default branch (the factory: only its head). Checks are always judged, and
  commit statuses count too (the factory: check runs only, and only when
  `ci.required` names checks). Three names for the factory's one `checks`. The
  tag list is read whole, up to 2,000 tags, and a longer list is an error (the
  factory: 300). A service is switched on by its `release` table (the factory:
  `release.enabled`).
- **Limits.** The check believes what it is given, so P3-03 must read at the
  moment of the release; the real guard against a tag that appeared meanwhile
  is GitHub refusing to create a ref that exists, with no force anywhere. Every
  check run of the commit counts, so a failed or cancelled deploy that was
  started on the default branch while the commit was its head blocks a release
  of that commit until the job is run again and passes, or a newer commit is
  released instead; two runs of one name from different events are both judged
  (GitHub's `filter=latest` keeps only the latest attempt within one check
  suite). With no `required_checks`, one green run of any kind is enough, so
  each service should name its CI check. There is no read of branch
  protection (the App has no Administration permission). A prefix other than `v`
  makes tags that `deploy_checks::is_release_tag` refuses, so such a service
  could be released but not deployed from the panel. An old tag with a leading
  zero is not counted as stable. The cap of 2,000 counts every tag, and
  reaching it is an error, not a shorter list. A tag of stable shape over 64
  bytes is not counted as stable, so it never counts as the latest.
  For the version file: the hub reads TOML and JSON by their grammar, while
  riot-proxy's workflow takes the first line that is exactly `version = "..."`,
  so a file the two read differently can pass here and still fail in CI after
  the tag. For `pyproject` the same holds against kage-api's build, which takes
  the first `version =` line under a line that is exactly `[project]`: a dotted
  key, an inline table, single quotes, an indent or a comment on the header
  passes here and fails in CI after the tag. A version in a PEP 440 form other
  than MAJOR.MINOR.PATCH never matches, and `uv.lock` is not read. One file is
  checked for each service, so a service whose workflow checks more than one
  (ninja-monitor's release.yml checks `Cargo.toml` and `ingest/Cargo.toml`) is
  checked here on the one it names. The check believes
  the text it is given: P3-03 must read the file at the commit of the `Allowed`,
  at the moment of the release. A 404 means the file, the commit or the
  repository was not found, and all three are `version_file_missing`. A
  package.json that begins with a byte order mark is `version_file_unparseable`
  here although Node reads it. A version file that holds a pre-release version
  never matches, because the panel releases stable versions only. The answer for
  a file over 1 MB follows GitHub's documentation and has not been seen.

### Releases from the panel (P3-03)

`crates/hub/src/release.rs` (the routes, the table and the follower) and
`crates/hub/src/signing.rs` (the key and the tag signature). The page that uses
the routes is the Release and deploy page (see "Release and deploy page"
below), and no
real tag has been made by the hub yet. All names, limits and states below are
the hub's own and **Proposed**.

**Routes.** The first two are on the main listener behind the session guard.
`POST /api/releases/prerelease` is the third (see "Alpha builds from the
panel").

- `GET /api/releases?service=<name>[&version=<tag>][&fresh=1]`. The preview.
  Read-only, never audited, `Cache-Control: no-store`, 30 a minute. It reads in
  two rounds, each with its reads at the same time: first the default branch
  with its head, and the tags; then the compare of the branch with the head,
  the head's check runs and statuses, the version file at the head and (with a
  stable tag) the commits since it. If reads fail, the error kept is the one a
  read one after another would have met first. All are GETs and none asks for a
  contents token. It answers `service`, `repo`, `signing_set`,
  `default_branch`, `commit`, `latest_stable` (null with none), `commits` (up to
  100 `{sha, title}`, null with no stable tag), `commits_total`, `commits_cut`,
  `checks.not_green` (up to 50 `{name, kind, state}`; `kind` is `check_run` or
  `status`, `state` is `failed` or `pending`), `version_file` (`path`, `kind`,
  `value` cut to 64 characters, `value_cut`, `refusal`), `proposals` (patch,
  minor and major from the latest stable tag, or from 0.0.0), `results` (for
  the asked version, or the three proposals: `version`, `outcome` that is
  `allowed` or a refusal name, the fixed `message`, and `file_matches`) and
  `latest_request`. Text from the repository (titles, check names, the file's
  value) is cut on character boundaries, has control characters replaced, and
  is sent as JSON strings only. The query is parsed by hand: `service` and
  `version` of 1 to 64 letters, digits, `.`, `_` and `-`; `fresh` only as
  `fresh=1`, once; anything else, and any other parameter, is 400. Other answers: 404 `unknown_service`, 422
  `no_release`, 503 `github_not_set`, 429 `rate_limited`, 502
  `github_unavailable`. The routes are one path with two methods because the
  guard knows a route by its exact path.
- **The preview cache** (`PREVIEW_CACHE_MS`, 10 000, **Proposed**). The last
  good answer for each (service, version asked) is reused for at most 10
  seconds by the hub's clock. A cached answer makes no GitHub read and takes no
  slot of the 30 a minute. `fresh=1` skips it (the page's Refresh sends it; the
  first load and the follow do not). A hit is used only while its
  `latest_request` still equals the table's, so a change by the follower
  empties the entries. A `POST` empties the service's entries when it starts
  and when it returns, and a preview that began before that cannot store its
  answer. An error is never kept, and expired entries go at each store.
- **The read client.** The preview's reads use the same `HttpsTransport` (the
  installation token and the ETag store) as the GitHub collector, one
  `Arc` made in `lib.rs`. The release module gets only the transport: the
  collector's pause and back-off stay in the collector. They also share the
  transport's 60 second wait after a failed sign-in. The write transport
  (`create_signed_tag`, `patch_release_body`) is a separate `HttpsTransport`:
  its tokens are made for one action and never kept with the read ones.
- **Debug lines.** At debug level (`NINJA_ADMIN_HUB_LOG=debug`) each preview
  answer logs `release preview` with the service, the total `ms`, `cached` and
  the status, and each GitHub read logs `github read` with a fixed path
  template, `ms` and `ok`. No token, ref, version, commit or query value is
  logged.
- `POST /api/releases`, action `release`, step-up always, a 64 KiB body, unknown
  fields refused: `{service, version, commit, request_id, notes?}`. `commit` is
  required, a full id, and is the commit the preview showed: the hub tags
  exactly that commit and only if the rules pass for it now. It is never
  replaced by the head.

**Order.** Body and request id; the App, the key and the tagger (503
`signing_not_set`); the service (422 `unknown_service`); its `release` table
(422 `no_release`; never `unwrap_or_default()`); the repeat lookup; the notes
rule; fresh reads (502 `github_unavailable`) including the compare of the
default branch with the commit, its check runs and its statuses (whose `sha`
must equal it); `release_rules::check`, which gives an `Allowed`; `file_at` at
`allowed.commit()` for the service's version file at that moment (a read error
is 502 `version_file_unread`); `version_file::version_of` and
`version_file::check`, which give the `Matched`; the attempt limit; the insert;
then, in a task that outlives the request, `sign_tag(&Matched, ..)` and the
GitHub calls. Only a `Matched` reaches the signing code, and `create_signed_tag`
takes only a `SignedTag`, which only `sign_tag` makes, and the repository from
the registry. No token is asked for and nothing is signed before both checks
pass and the row is in.

**Answers.** 201 `{request_id, service, tag, commit, state: "tagged", tag_url}`
(the URL is built by the hub); 422 or 409 with `{error, message}` for each of
the nine rule refusals (422 for `no_release`, `version`, `commit`; 409 for the
rest) and 422 for the seven version-file names; 400 `bad_request`; 403
`step_up_required`; 409 `request_id_reused`, `under_way`, `tag_exists`; 429
`rate_limited`; 503 `app_cannot_tag` ("the GitHub App cannot create tags
yet"); 502 `token_refused`, `tag_refused`, `tag_not_verified` (with one fixed
`reason`), `ref_refused`, `ref_unknown` (`maybe_created: true`, the row is
`unconfirmed`) and `github_unavailable`. A refusal by GitHub is audited with the
step (`token`, `token_scope`, `tag`, `verify`, `ref`), the status when there is
one, and the fixed reason. The summary holds the service, the tag and the
commit only as `Checked` values, and notes only as `notes_len`.

**The tag object.** Made as `git tag -s` with `gpg.format=ssh` makes it: the
payload is `object <commit>`, `type commit`, `tag <tag>`, `tagger <name>
<<email>> <seconds> +0000`, an empty line and the message `Release <tag>` and a
line feed. Notes never go in it. The signature is sshsig (`SSHSIG`, version 1,
the public key blob, namespace `git`, an empty reserved string, `sha512`, and
the ed25519 signature), armoured with the base64 wrapped at 70 columns. The
message sent to GitHub is the message and then the armour. The hub's output is
tested byte for byte against tag objects that real git made with a throwaway key
(SHA-1 and SHA-256 repositories). It uses GitHub's Git Data API and not the git
binary: no git or object store in the container, no push credential, and no
handling of the object format, and GitHub reports `verification` before any ref
exists. **Tagger rule (Proposed, narrow on purpose).** The name is 1 to 100
ASCII letters, digits, spaces, `.`, `_` and `-`, with a letter or a digit at
both ends and no two spaces together; the email is 3 to 254 of letters, digits,
`.`, `_`, `+`, `-` and one `@`, with a letter or a digit at both ends. Git and
GitHub strip or drop other characters, and the payload must be written exactly
as signed.

**Verification and the ref.** Only a 201 for the tag object goes on. Then all of
these must hold or no ref is asked for: the answer's `tag` is the tag; its
`object.sha` is the commit and `object.type` is `commit`; its `sha` is a full id
of the commit's length; `verification.verified` is the JSON value `true`;
`verification.reason` is `valid`; and `verification.payload` equals the hub's
payload byte for byte. The refusal carries one fixed reason: `answer_differs`,
GitHub's own reason when it is one of the twelve documented values (the answer's
text is never echoed or stored), `payload_differs`, or `other`. A tag object that
was not verified is left dangling; it is harmless. The ref is then created by its
full name `refs/tags/<tag>`, never with `force`, with exactly `ref` and `sha`. A
201 counts only when it names that ref and the tag object (type `tag`). A 422
whose message is exactly `Reference already exists` is `tag_exists`; any other
4xx is `ref_refused`, with a fixed `reason: "ruleset"` when its `message` starts
with `Repository rule violations found` (a ruleset blocks the tag; the text is
only compared, never kept); a 3xx, a 5xx, a timeout, a lost connection or a 201 that
says something else leaves the row `unconfirmed` with the tag object's id.

**The token.** One installation token for the one repository with `contents:
write` only, asked for inside the transport for each of the tag work and a notes
patch, checked field by field (the permissions are exactly `contents: write`,
with `metadata: read` allowed beside it; the selection is `selected`; the one
repository is the service's; a missing field is a refusal), and dropped. It is
never cached, never shared with the read sign-in's cache or cooldown, never on a
GET, and a 401 is not retried. A 403, 404 or 422 on the token request is
`app_cannot_tag`. One function, called before any request that carries the
token, allows only POST `/repos/{o}/{r}/git/tags`, POST `/repos/{o}/{r}/git/refs`
and PATCH `/repos/{o}/{r}/releases/{id}`, for that repository and with no query.
The words `force`, DELETE and PUT appear in no request the hub builds.

**The table (migration 9, `releases`).** One row for each request id, with the
service, the tag, the commit (`commit_id`; SQLite will not take `commit` as a
bare column name), the passkey, the state (`tagging`, `tagged`, `refused`,
`unconfirmed`, `lost`), the tag object's id, the notes (at most 8,000
characters), the notes state (`none`, `pending`, `added`, `given_up`), counters
and times. A unique index allows one `tagging` or `unconfirmed` row for a
service. A row left in `tagging` by a stop becomes `unconfirmed` at start. Final
rows older than 90 days, or past 1,000, are pruned unless their notes are
pending.

**The follower.** Every 60 seconds, and only when a row needs it. For an
`unconfirmed` row it reads the tag's ref: it is `tagged` only when the row has
a stored tag object id and the ref's `object.sha` equals it with type `tag`;
with no stored id or a ref that points elsewhere the row is `lost`; with no ref
after three passes it is `lost` ("no tag was found"). For a `tagged` row with
pending notes it reads the release by tag with the read token: none, another
tag name or a draft means not yet. If the body already begins with the notes
the row is `added` with no request. Otherwise one PATCH sets the body to the
notes, two line feeds and the body just read (over 125,000 characters is
`given_up`). A failure adds an attempt and backs off; after 5 failed PATCHes or
24 hours after the tag the notes are `given_up`. After a PATCH of unknown
outcome the next pass reads the release again first. Each token request counts
in the same window of 5 a minute as the tag attempts (and the alpha dispatches). A rate limit pauses the
pass. A service whose workflow makes no GitHub release keeps its notes pending
until they are given up. The notes' final state is logged with its length only;
the notes themselves are in the table and on GitHub and nowhere else.

**Notes rule.** At most 8,000 characters; no control character but a line feed
and a tab; white space at the end is removed; empty means none; otherwise 400.

**Not proved against GitHub.** That "Create a tag object" writes the tagger line
and the message exactly as the hub signed them; that a 422 on the token request
is what GitHub answers before the App has Contents write; that a tag made with
an App token starts the release workflow; and whether a repository with
immutable releases accepts a change to a release body. The design is safe if the
first is false: the hub compares GitHub's payload with its own and makes no ref
unless GitHub says the tag is verified, so the cost is a tag object nothing
points to. The fixtures for the create answers are hand-written.

### The release page (P3-03)

`web/src/lib/ReleasePanel.svelte` (one service's release panel, on the Release
and deploy page, see "Release and deploy page"), `ReleaseConfirm.svelte` (the
confirm), `releases.ts` (the preview parser, the fixed texts, the link rule and
the notes rule) and `releaseRequest.ts` (the two requests). It adds no route and
no dependency, and it changes nothing under `crates/`. Every name is the hub's
own and so **Proposed**, as above.

- **Which services.** The hub has no list of the services that have a `release`
  table. The page takes the services of the deploy board and asks for one
  preview each, up to 4 at once (`LOADS_AT_ONCE`, **Proposed**). A service that
  answers `no_release` shows "Not released from the panel." in place of its
  panel (see "Release and deploy page").
- **What it shows.** The commits since the last stable tag, the checks that are
  not green by name, the version file's path and value, the three proposed
  versions each with `Allowed` or a fixed text, and a notes field. The texts are
  fixed and keyed by refusal name. A name the page does not know is shown as
  itself, as text. The hub's `message` is never read. Repository text (commit
  titles, check names, the version file's value, notes) is shown only as text.
  With `signing_set` false the page says the signing key is not set up and
  offers no stable button.
- **One request id for each attempt.** The stable button, "Publish stable
  vX.Y.Z" with the chosen version, opens a confirm: "Publish stable vX.Y.Z of
  <service> at commit <full commit>?", with a button that says "Publish stable
  vX.Y.Z". When the service can also publish alphas it adds "This is a stable
  release, not an alpha." The version and commit are the attempt's, taken from
  the preview when it opened, and the page sends them back unchanged. Only one
  confirmation of a service is open at a time: opening the stable, alpha or bump
  one closes another that is still only a panel, and never an attempt that is
  being sent, has no answer or has ended. The body is built once for the attempt
  and sent through the P2-04 step-up helper. "Try again" after no answer sends
  the same text with the same `request_id`; a refusal or a step-up problem ends
  the attempt, and the next click makes a new id. The preview of the service is
  read again after every ended attempt, and never while a request is being sent.
- **Refresh and a re-read.** A card that has data keeps showing it while it is
  read again, with "Checking…" and a spinner made with classes beside Refresh.
  Refresh is off only while that card's own request is in flight. Refresh asks
  with `fresh=1`; if it is pressed while a read is under way, the next read
  keeps `fresh`. When a re-read fails, the old data stays and the card says
  when it was last read: "Last read 12:03:41. GitHub did not answer in time.
  Try Refresh." A card that never had a good read shows the text alone. A read
  that failed with 502 `github_unavailable` says "GitHub did not answer in
  time. Try Refresh." and 429 `rate_limited` says "Too many checks in the last
  minute. Try again shortly." (the POST keeps its own texts).
- **Notes.** Carriage returns are removed, any other control character but a line
  feed and a tab is refused, white space at the end is dropped, and the code
  points are counted against 8000 (the hub checks again). The text the confirm
  shows is the text that is sent, and empty is no `notes` key.
- **The follow.** While the latest request of a service is `tagging` or
  `unconfirmed`, the page reads that preview every 30 seconds, and stops at
  `tagged`, `refused` or `lost`, when the screen goes, or after 20 re-reads
  (then it asks for a Refresh). A 429 waits for the next read. `under_way` on a
  retry starts the follow.
- **The link.** `https://github.com/<repo>/releases/tag/<tag>` is built from the
  preview's repository and a tag that fits the pattern grammar. The hub's
  `tag_url` is never used.
- **Style.** Classes only, no `style` attribute and no form that can submit, as
  the page's policy needs.
- **Two rows (Proposed).** The card's head shows `Stable:` with the latest stable
  tag or "No stable tag yet", and the "Alpha build" section shows `Alpha:` with
  the newest alpha of the declared version and its short commit, or "No alpha
  yet". A preview with no `prerelease` object
  (or a malformed one, which the parser reads as none) shows "The hub sent no
  alpha details."; `configured` false shows the `no_prerelease` text. Neither
  shows a button, and neither touches the stable card.
- **The Publish alpha button (Proposed).** It sits in its own "Alpha build"
  section, under the "Stable release" one and never in a row with the stable
  button, with its reason, confirm, attempt and latest request below it. It does
  not depend on the signing key. It is off, with the reason in words,
  while the stream is not live, while a request is being sent, while an alpha
  attempt is open, while the latest alpha request is live (`dispatching`,
  `queued`, `waiting`, `running`) and when the preview's `outcome` is not
  `allowed`. `already_released` reads "Declare the next version to publish
  alphas."
- **The alpha confirm (Proposed).** "Publish an alpha of 0.1.0 from main at
  1a2b3c4d5e6f?" (12 characters of the commit the preview gave), then that CI
  names and publishes it and that a fresh passkey check is needed. When the
  newest alpha is already on that commit it adds "This commit already has
  v0.1.0-alpha.23. CI builds it again and replaces that alpha's files." There is
  no notes box. The attempt is kept apart from the stable one: one request id,
  made when the confirm is pressed, and a retry after no answer sends the same
  text.
- **The alpha follow (Proposed).** While the latest alpha request is live the
  page reads the preview again, no faster than once a minute (the hub's follower
  passes once a minute) and never with `fresh=1`, up to 45 re-reads (at least 45
  minutes; the first publish runs took 9 to 24), then asks for Refresh. A 429, a
  5xx or a lost connection waits for the next read. When a stable follow is also
  live its pace leads, and only alpha-paced reads count towards the 45. Refresh
  resets both counts.
- **The run and release links (Proposed).** `https://github.com/<repo>/actions/runs/<id>`
  only for a repository that passes the page's check and a run id that is a whole
  number above 0. The release link is built for an alpha tag by its own rule: the
  prefix, `MAJOR.MINOR.PATCH`, a dash, a label of letters, a dot and a number, at
  most 64 characters. The preview has no tag pattern, so the prefix is the stable
  grammar's (0 to 32 letters, digits, `-` and `_`). The stable link refuses alpha
  tags and the alpha link refuses stable ones. The hub's `run_url` and `tag_url`
  are never used.
- **The alpha state line (Proposed).** Fixed text keyed by state, with the run
  link while the request is live and for `failed`, `not_published` and `lost`
  when a run id exists, and the release link when `published`. `published` with
  `republished` says the run finished and the commit already had this alpha, so
  it was built again or nothing new was published. A run that built another
  commit adds "main moved before the run started; CI built <12 characters>".
  `failed` says to re-run its failed jobs on GitHub or land a commit, as until
  then the commit's checks count as failed. `lost` and `dispatch_unknown` say a
  run may have started; "No run was started." is said only for names the hub
  never sends with `maybe_started`. The hub's `message` and `workflow` are never
  read.
- **The tag ruleset texts (Proposed).** A stable `ref_refused` with `reason`
  exactly `ruleset` says "GitHub refused the tag: a ruleset blocks it. Add the
  hub's GitHub App to the ruleset's bypass list." Without it the text is
  "GitHub refused to create the tag's reference. If the repository has a tag
  ruleset, add the hub's GitHub App to its bypass list." Neither is "no answer".

- **The version bump section (Proposed).** Each card whose preview has a `bump`
  object shows a "Version bump" section with a "Prepare next version" button. A
  card without one (a hub older than part 2, or a malformed value) shows no
  section. The page never reads the object's `message`.
- **When the bump button is off (Proposed).** In this order, each with its reason
  in words: the stream is not live; a request (stable, alpha or bump) is being
  sent for this service; a bump request of the page is open; `latest.state` is
  `opening` or `open`; `can_ask` is false (the text for `refusal`, or a fixed line
  when `refusal` is null or a name the page does not know). The stable
  button is not blocked while a bump is open.
- **The offers and the confirm (Proposed).** The button shows three buttons,
  `patch: X.Y.Z`, `minor: X.Y.Z` and `major: X.Y.Z`, from `offers`, then a confirm:
  "Open a pull request that bumps <service> to X.Y.Z from <branch> at <12
  characters of the commit>?", with a note that merging stays Sam's, on GitHub,
  and that a fresh passkey check is needed. The page sends back the preview's
  full `commit`.
- **One id per attempt (Proposed).** `POST /api/releases/bump` takes exactly
  `{service, version, commit, request_id}` through the step-up helper. The id and
  the body text are made once, when the confirm is pressed. A retry after step-up
  or after "Try again" sends the same text. A new press of the button makes a new
  id.
- **The bump texts (Proposed).** Fixed text keyed by every refusal and failure
  name, state and check value. `message`, `pr_url`, `bump_commit` and `step` are
  never read. A refusal ends the attempt and reloads the preview once, never with
  `fresh`. `under_way` on a retry says the first request is being followed. A 201
  reloads at once and then follows; its `pr_number` shows a link only when it is a
  whole number above 0.
- **The pull request link (Proposed).** `https://github.com/<repo>/pull/<n>` only
  for a repository that passes the page's check and a number that is a whole
  number above 0. The branch in a `branch_exists` or branch-left line is shown as
  text, and only when it is `release-bump/vX.Y.Z`; otherwise the line says "the
  bump branch". A `bump_file` path is shown only when it is one of the preview's
  `bump.files` or its `version_file.path`.
- **The latest bump row (Proposed).** The version, the state in words, the link,
  the checks (`pending`, `passing` or `failing`; only while the state is `open`
  and the checks are not null), a line when `head_changed`, and, when
  `branch_left` is true and the state is `failed` or `lost`, a line that names the
  branch and says to delete it on GitHub, or open the pull request from it by
  hand, before trying again. A `merged` row says the version can be released from
  the card once it shows as a choice; it does not say the release is allowed.
- **The bump follow (Proposed).** While `latest.state` is `opening` or `open`, or
  a request the hub accepted is not yet in the preview, the page reads the
  preview again no faster than once a minute and never with `fresh=1`, up to 45
  re-reads, then asks for Refresh. It shares one timer with the alpha follow at
  the slower pace, each count rising only for reads at its own pace, and the
  stable pace leads. Refresh resets the count. The page has no merge or close
  button: merging stays Sam's, on GitHub.
- **The file proposal (Proposed).** `proposals.file`, when the hub sends it and
  it is a well formed tag, is a fourth release choice, "version file: <tag>", with
  its own outcome and message like the other three. This is how a merged bump
  becomes releasable. A malformed value is left out and the preview is kept. A
  `file` choice that a later read no longer offers falls back to patch.

### Following a release (P3-04)

After a tag is made the Release panel keeps going: it follows the release
workflow to the published files, then the staging deploy and its smoke test, and
says when production can be deployed. It is read only. There is no new route, no
token, no scope and no migration. All names here are the hub's own and
**Proposed**.

**The object.** `GET /api/releases?service=` gains `follow`, for the service's
newest `releases` row in state `tagged` (`Db::release_latest_tagged`), and
`null` when there is none. It is `{tag, commit, stages}`. Each stage is
`{name, state}` with, where they apply, `run_url`, `files`, `files_cut`,
`version` and `refusal`. The code is `crates/hub/src/release_follow.rs`, a
child of `release.rs`. The stages come in this order, and `staging` and `smoke`
are present only when `deploy.environments` has `staging`, `production` only
when it has `prod`:

| Stage | States | Source |
| --- | --- | --- |
| `build` | `not_found_yet`, `queued`, `running`, `success`, `failed`, `unknown` | One read of the workflow's run list (below) |
| `published` | `not_found_yet`, `draft`, `no_assets`, `published`, `unknown` | `release_by_tag`: the release exists for the tag, is not a draft and has files. `files` holds the asset names only, at most 20, each cut at 100 characters |
| `staging` | `live`, `deploying`, `waiting`, `failed`, `unknown` | The board's stored row for the service: live when `staging.version` is the tag, deploying when an `in_progress` entry for staging has the tag |
| `smoke` | `waiting`, `running`, `passed`, `failed`, `unknown` | The board's `latest_release.staging_smoke` when `latest_release.tag` is the tag, else `staging.smoke` when `staging.version` is the tag |
| `production` | `waiting`, `ready`, `live`, `refused`, `unknown` | The board's `offers` entry for `prod`, by name only: `ready` when it has no refusal, `refused` with `refusal` set to one of the known refusal names, `live` when `production.version` is the tag. `waiting` when the board has a row whose offer is still for another version (it has not caught up with the tag, so the page keeps reading). A refusal name the hub does not know, or no row, or a row that does not parse, is `unknown` |

Every stage can also be `skipped`. `unknown` is what a failed read, a missing
board row or a board body that does not parse gives: nothing is guessed, and a
failed follow read never fails or slows the preview beyond `READ_LIMIT`.

**The run.** The workflow is the release table's `workflow` (default
`release.yml`; `kage-recorder` sets `ci.yml`). The hub reads
`GET /repos/{o}/{r}/actions/workflows/{workflow}/runs?event=push&head_sha={commit}&per_page=20`
once for each preview, through the shared read transport and its ETag store,
in parallel with the preview's other reads. The query needs the full commit id
(40 or 64 hexadecimal characters). The hub then checks again on its side that a
run has `event` push, `head_sha` equal to the row's commit and `head_branch`
equal to the tag, and takes the highest id. A re-run keeps its id and shows its
latest attempt. A run for the same commit on another branch or from another
event is not taken. `status` queued, waiting, requested or pending is `queued`,
`in_progress` is `running`, `completed` with `success` is `success`, and
`completed` with anything else is `failed`. The link is built from the run id
with `dispatch::run_url` and the configured repository; GitHub's `html_url` is
not used, because the configured letter case may differ from GitHub's. The page
still passes it through `runLink`.

**Build against staging.** `kage-api` and `riot-proxy` run their staging deploy
and its smoke test as jobs of the release run itself: `release.yml` has the
gate, then `release` (the GitHub release, not a draft), then `staging`, which
calls `deploy.yml` with `workflow_call` and posts the `staging/smoke` status
with the run's own URL. `riot-proxy` then adds its macOS file in
`attach-darwin`, after staging. So for a service with a staging environment the
run is still going while staging deploys and fails when the smoke fails, and the
run's state after publication is the state of staging, not of the build. The
rule is:

- Until `published` is `published`, `build` follows the run.
- Once it is `published`, `build` is `success`, whatever the run is doing now.
- If the run then completes with a conclusion other than success, the failure
  goes on the first stage that explains it, with the run's link: `smoke` when the
  smoke failed for the tag; otherwise `staging` (`failed`) when staging is not
  live for the tag; otherwise `build` (for example `attach-darwin` failed).
  A smoke failure therefore reads "Smoke failed" and never "Build failed".
- For a service without staging (`ninja-admin`, `kage-recorder`) `build` follows
  the run exactly, including a failure after publication.

**Skipped.** The first `failed` stage keeps its state and its link. Each later
stage whose state is not final (`not_found_yet`, `queued`, `running`, `waiting`,
`deploying`, `draft`, `no_assets`, `unknown`, `ready`) becomes `skipped`. Stages
with a final answer of their own (`published`, `live`, `passed`, `refused`,
`failed`) keep it.

**Stop reading.** Once the run has completed with `success` and the release is
`published`, the hub keeps that (the tag, the commit and the asset names) in
memory, one entry for each service, replaced by a newer tag, and makes neither
the run-list read nor the release read for that tag again. A failure is never
kept: a re-run of a failed run keeps its id and must show on the next preview.
The memory is lost on a restart, which costs one more read of each. That is
the choice over a new column: the answer is cheap to read again, and it needs no
migration. The board's stages come from the stored row at each preview and need
no GitHub read.

**Production.** "Deploy to production" is offered only after staging passed, and
that was already so: `deploy_checks::check` refuses a production deploy of a
service with a staging environment with `not_passed_staging` unless the staging
smoke of that version is a success (and with `statuses_unknown` when there is no
entry for the version). The board builds each offer with that same check, and
the dispatch route repeats it (409). The follow's `production` stage only
reports the board's offer by name.

**The page.** Under the Stable row the panel shows one line for each stage
(`data-follow-stage`), with fixed texts keyed by stage and state: "Build:
running", "Published: 3 files", "Staging: v1.2.3 live", "Smoke: passed",
"Production: ready to deploy". "Production: ready to deploy" is a button that
moves focus to the Deploy button of prod in the Environments panel
(`deployButtonId`). A failed stage shows "Build failed", "Staging failed" or
"Smoke failed" and "Open the run" when the link passes `runLink`. The page reads
the preview again at the alpha pace (once a minute) while a stage is
`not_found_yet`, `queued`, `running`, `waiting`, `deploying`, `draft` or
`no_assets`, at most 45 times and never fresh, and then asks for Refresh. Right
after tagging the build is `not_found_yet` and the release does not exist yet, so
those states count as live.

**What each service builds from a tag** (read from its workflow; none is
changed here):

- `ninja-admin`: `release.yml` on push of `v*` tags. It builds and publishes.
  There is no staging: one production container.
- `kage-api`: `release.yml` on push of `v*`. The gate, then `release` (assets
  `kage-api.tar.gz`, `kage-web.tar.gz` and `SHA256SUMS`), then staging through
  `deploy.yml`.
- `kage-recorder`: `ci.yml` on push of `vX.Y.Z` tags. Its job "Release"
  publishes, not as a draft. No staging and no deploy workflow. Its release
  table sets `workflow = "ci.yml"`.
- `riot-proxy`: `release.yml` on push of `v*`, with the jobs `version`, `build`,
  `build-darwin`, `image`, `release` (not a draft; `riot-proxy-linux-amd64`,
  `riot-proxy-linux-arm64`, `riot-proxy-x86_64-linux.tar.gz` and `sha256sums`),
  `staging` (`workflow_call` into `deploy.yml` with environment staging, which
  runs `scripts/smoke.sh` and posts `staging/smoke`) and `attach-darwin` (adds
  `riot-proxy-darwin-arm64` after staging). The run ends after staging, so its
  failure can be the smoke's.

See also "Release and deploy page".

### Alpha builds from the panel

`crates/hub/src/prerelease.rs` (a child module of `release.rs`). The hub half
only; the page and its button are described in "The release page (P3-03)"
above. Every name, state, limit and
text here is the hub's own and **Proposed**. There is no `releases` stream topic
in the merged code, so the state reaches the page through the preview's
`prerelease.latest_request` and its re-read.

**Config.** `release.prerelease = { workflow, input }`, both keys required,
unknown keys refused. The workflow is a bare `.yml` or `.yaml` name checked like
the deploy workflow and must not equal the service's `deploy.workflow`; the input
is 1 to 100 ASCII letters, digits, `_` and `-`, starting with a letter or `_`. A
bad value is refused at load and never echoed. Absent: no alpha action. An older
hub refuses the key.

**Preview.** `GET /api/releases` gains `prerelease`: `configured`, `workflow`,
`branch`, `declared` (the version file's value at the head, written again from
its three numbers when it parses, else cleaned and cut to 64), `outcome`
(`allowed` or a refusal), `message`, `newest` (`{tag, commit}` of the newest
pre-release tag of the declared version, or null) and `latest_request`
(`request_id`, `commit`, `run_commit`, `version`, `state`, `run_id`, `tag`,
`republished`). It is worked out from the reads the preview already makes: no
GitHub read is added. The cache check compares both latest requests with the
tables.

**Refusals,** in order: `no_prerelease`; the version file's names
(`version_file_missing` and the like); `version` (not plain MAJOR.MINOR.PATCH);
`already_released` (the declared version is at or below the latest stable
version of the pattern); `commit` (the statuses are not for the head, or the head
is not a full id); `checks_failed`, `checks_pending`, `checks_missing` (the same
rule as a stable release, on the default branch head; the rule is the one
function `release_rules::checks`). `newest` comes only from
`release_rules::prereleases_of`: the pattern's prefix, the declared version,
`-`, a label of 1 to 20 letters, `.` and a number with no leading zero, at most
64 bytes, newest first by label then number.

**`POST /api/releases/prerelease`.** Action `prerelease`, step-up always, a 4 KiB
body with exactly `service`, `commit` and `request_id`. It needs the GitHub App
only, not the signing key. In order: 400 `bad_request` (including a commit that
is not a full id); 503 `github_not_set`; 422 `unknown_service`; 422
`no_prerelease`; the repeat of a `request_id` (the stored answer, 409
`under_way` while `dispatching`, 409 `request_id_reused` for another service or
commit); fresh reads (502 `github_unavailable`); 409 `head_moved` when the head
GitHub gave in this request is not `commit`; the refusals above (422 for the
file, `version` and `commit`, 409 for the rest); the attempt window of 5 a
minute shared with tags and notes (429 `rate_limited`); then, in a task that
outlives the request, the insert (409 `under_way` when another request of the
service is live) and the dispatch on the default branch's name as GitHub gave
it, with the input from the config set to the string "true". Answers: 202
`{request_id, service, commit, version, state: "queued", run_id, run_url}`;
dispatch failures as P2-03: 503 `app_cannot_dispatch`, 502 `token_refused`, 502
`github_unavailable`, 502 `dispatch_refused` (the row is `refused`) and 502
`dispatch_unknown` with `maybe_started: true` (the row is `lost`). The audit row
holds the service, the commit, the declared version, the step, the GitHub status
and flags, never text from GitHub.

**The table.** Migration 10, `prereleases`, and not a `kind` column on
`dispatches`: that table pins `env IN ('staging','prod')` and the deploy states
in a CHECK, has one live row for each service and environment, and feeds the
deploy follower, the Discord lines and the `run/{service}/{env}` snapshots, so
reusing it would mean rebuilding it and filtering every query. States:
`dispatching`, `queued`, `waiting`, `running`, `published`, `not_published`,
`failed`, `refused`, `lost`; one live row for each service. It holds the commit
asked for, the commit the run built (`run_commit_id`), the declared version, the
tag found and the tag the head already had (`prior_tag`). Final rows older than
90 days or past the newest 1000 are pruned. At start `dispatching` rows become
`lost`, with the answer a repeat gets.

**The follower.** Its own call in the release follower loop, every 60 seconds
and after an insert or an answer; with no live row it makes no call. It reads the
run: `queued`, `requested`, `pending` give `queued`; `waiting` gives `waiting`;
`in_progress` gives `running`; `completed` with `success` reads the tags and
looks for a pre-release tag (of the declared version) on the commit the run
built (the run's `head_sha`, else the row's commit): found is `published` and
stores the tag, with `republished` true when it equals `prior_tag`; after 3
passes with none the row is `not_published` (a run can succeed and publish
nothing, for one when it cannot see the signing key). Any other conclusion is
`failed`. `lost` is for a row recovered at start, a dispatch of unknown end,
three refused reads in a row, a row over 35 days old, and a service that no
longer has the key. A rate limit pauses the pass. Every change empties the
service's cached previews. It writes no Discord line, no snapshot and no
`dispatches` row.

**The ruleset reason.** The stable POST's `ref_refused` body carries
`reason: "ruleset"` (and the audit row too) when GitHub's 4xx `message` starts
with `Repository rule violations found`; that is how the page can say "GitHub
refused the tag: a ruleset blocks it".

**Limits.** GitHub runs the branch, not a commit: if main moves between the
read and the dispatch, CI builds the newer commit and the hub says so through
`run_commit`. A manual run adds check runs to the commit, so while an alpha run
goes the commit's checks are pending for a stable release too, and after a
failed one they are failed until the failed jobs are re-run green or main moves;
the hub cannot re-run jobs. Publishing a commit that already has its alpha
builds it again and replaces its files. CI picks the alpha's name; the hub makes
no pre-release tag.

**Not proved against GitHub.** The text and status of GitHub's answer when a
ruleset refuses `POST git/refs` (if the prefix differs the answer stays plain
`ref_refused`); that `kage-recorder`'s `release` environment accepts the App's
dispatch; that a boolean input takes the string "true" from an App token as it
does from the `gh` tool.

### The bump pull request (P3-05)

All names here are **Proposed**, as elsewhere in this document. Sam chose on
2026-12-17 that the hub opens the version-bump pull request itself through its
GitHub App (DECISIONS O6), instead of a `release-prep.yml` in each repository.
P3-05 comes in three parts. Part 1 is the pure edits, the config key and the
token's request and check. Part 2 is the write path below: the route, the
token's use, the table, the preview's `bump` object and the follower. It adds no
page and changes nothing on the page. The page is part 3; its bullets are under "The release page (P3-03)" ("The version bump section" and the ones after it).

**Config.** `release.bump_files` is an optional list of the other files a bump
changes with the version file. Each entry is `{ path = "...", kind = "..." }`
and unknown keys are refused. The kinds are `cargo-lock`, `uv-lock` and
`openapi`; an unknown kind is a fixed error that does not hold the value.
Absent means none: only the version file changes. At load, each with a fixed
error that names the key and never the value: at most 4 entries; each path
passes the rule of `version_file.path`; no path twice; no path equal to
`version_file.path`; `cargo-lock` only with a version file of kind `cargo`;
`uv-lock` only with `pyproject`; at most one `cargo-lock` and one `uv-lock`;
`openapi` goes with any kind. An older hub refuses the key. kage-api needs both
`uv.lock` and `openapi.json`, because its CI runs `python -m kage_api.openapi
--check`, which compares `openapi.json` with the rendered document, and the
document's `info.version` is the package version.

**The edits** are in `crates/hub/src/bump_edit.rs`, pure like `version_file.rs`
(no route, no GitHub read, no clock, no disk, no logging). One entry point
takes a version file's bytes and the new version (`edit_version_file`) and one
takes a bump file's bytes (`edit_bump_file`). Each gives back the new bytes and
the number of lines changed. The old version is what `read_version` gives. It
must be plain `MAJOR.MINOR.PATCH` and the new one must be higher. Every edit
changes only the text between the two double quotes of a version value, and that
text must be exactly the old version, so line ends, spacing, comments and order
stay. Then the original is parsed with the value or values set to the new
version, the result is parsed, and the two must be equal. For a version file
`read_version` must also give the new version, which catches a `Cargo.toml`
where `[workspace.package]` and `[package]` both hold the version as text. A file
that is not UTF-8, or is over 64 KiB (version file) or 1 MiB (bump file), is
refused, and no input makes an edit panic. The rules by kind:

- `cargo`: the rule of `scripts/bump-version.sh`. A header is a line that starts
  with `[`. In `[workspace.package]`, or in `[package]` when there is no
  workspace version, the first `version` line must be `version = "<old>"`, with
  spaces or tabs allowed before `version`, around `=` and at the end.
- `pyproject`: the rule of kage-api's `scripts/package.sh` (awk). The section is
  on only after a line that is exactly `[project]`; the first line there that
  starts with `version`, spaces, `=` must be exactly `version = "<old>"` from
  its first column.
- `npm` and `openapi`: a hand-written scanner that knows strings, escapes and
  nesting finds the string at the key path `version`, or `info` then `version`.
  The key must be written plainly. A nested or later `version` key is never
  touched, and a key written twice is a refusal.
- `uv-lock`: the `[[package]]` header lines must be as many as the parsed
  `package` array. Exactly one entry has `source = { editable = "." }`, and its
  name must be the version file's `[project]` name, both normalised (lower case,
  each run of `-`, `_` and `.` as one `-`). In its lines, up to the next line
  that starts with `[`, exactly one is `version = "<old>"`.
- `cargo-lock`: the same header rule. Every entry that has no `source` key and
  whose version is the old version is changed (one or more). The name of each
  must be the name of no other entry, because other entries name it as `"name
  version"` and a text edit would miss that. A path package that has its own
  version equal to the workspace's would be changed too, and the pull request's
  CI (`--locked`) would show it.

A refusal is `version` (the version file) or `bump_file` (any bump file) and
holds no text of any file. No type that holds file bytes derives `Debug`. The
test on ninja-admin's own `Cargo.toml` and `Cargo.lock` was also compared once,
byte for byte, with what `scripts/bump-version.sh` writes on a scratch copy.

**The token.** `bump_token_request_body(repo_name)` in
`sources/github_app.rs` asks for the one repository and `contents: write` and
`pull_requests: write`. `parse_bump_token_answer` passes only when the
permissions are exactly those two (and optionally `metadata: read`), the
selection is `selected`, and the one repository is the service's. A missing
field is a refusal. `BumpToken` has no `Clone`, `Debug`, `Display`, `Serialize`
or `Deref`. The everyday token still asks for `pull_requests: read` and refuses
anything above `read`.

**The route.** `POST /api/releases/bump`, body exactly `{service, version,
commit, request_id}` (4 KiB at most, no other key), a declared write: action
`bump`, `StepUp::Required`, an audit row for every answer. `version` is plain
`MAJOR.MINOR.PATCH` written the same way again, `commit` a full commit id. The
first refusal wins, in this order:

1. `400 bad_request`; `503 github_not_set`; `422 unknown_service`; `422
   no_release`.
2. A repeat of the `request_id` gives the stored answer, `409 under_way` while
   it is being opened, or `409 request_id_reused` when service, version or
   commit differ. No second token is made.
3. Fresh reads on the read client: the default branch head and the tags, then
   the version file and every bump file at the head, the head's tree and the
   branch `release-bump/vX.Y.Z` (`502 github_unavailable` for any failure).
4. `409 head_moved` when the head GitHub gave is not `commit`.
5. `422 version` or `422 bump_file` (with the configured path) when part 1's
   edits refuse. The edits are run here, in memory, before anything is written.
   A bump file that is missing or over 1 MiB is `bump_file`.
6. `409 bump_open` (with `pr_number`) when the table has a bump of this service
   that is being opened or open.
7. `422 not_offered` unless `version` is the next patch, minor or major after
   the higher of the version file's version and the latest stable tag.
8. `409 branch_exists` when the branch is there. Nothing is reused or deleted:
   delete the branch on GitHub, or open the pull request from it by hand.
9. `429 rate_limited` from the write-token window shared with tags, notes and
   alphas (`ATTEMPTS_PER_MINUTE`). The attempt is given back when the insert
   finds a repeat or a live row.
10. The row is inserted, and the writes run in a task that outlives the request,
    as the alpha POST does.

**The token and its allow-list.** One token for the whole job, made inside the
write transport (`HttpsTransport::open_bump`) with part 1's request body and
accepted only by part 1's check. It is never stored or logged, never touches the
read token cache, the sign-in cooldown or the `ETag` store, is dropped when the
job ends, and a 401 is not retried. Nothing is sent twice. A separate
allow-list, `bump_route_allowed`, lets a request that carries it go only to the
one repository, with no query: `POST git/blobs`, `git/trees`, `git/commits`,
`git/refs` and `pulls`, and `GET compare/{full id}...{full id}` (two ids of one
length). No PUT, PATCH or DELETE, and no `force` key in any body. The allow-list
for the contents token (`contents_route_allowed`) does not grow. The branch name
is made in one place from the parsed version (`bump_branch_name`); the base
branch is the name the default-head read gave; tree paths come only from the
config.

**The six steps.**

1. `POST git/blobs`, once per changed file: `{content, encoding}` (base64). A
   201 with a full id.
2. `POST git/trees`: `{base_tree, tree}` with each entry `{path, mode
   "100644", type "blob", sha}`. `base_tree` is the head's tree; without it
   GitHub makes a tree of those files only, which would delete everything else.
   The mode of a changed file becomes 100644.
3. `POST git/commits`: `{message "Bump to X.Y.Z", tree, parents [commit]}` and
   nothing else. An author, committer or signature would stop GitHub signing an
   App's commit. A 201 is accepted only when its `sha` is a full id, its
   `tree.sha` and single parent are the ones sent and `verification.verified` is
   true with `reason` `valid`. Otherwise `502 commit_not_verified` and no branch;
   the commit object is left with no ref.
4. `POST git/refs`: `{ref "refs/heads/release-bump/vX.Y.Z", sha}`. A 201 whose
   `ref` and `object.sha` are the ones sent. 422 "Reference already exists" is
   `409 branch_exists`. Another 4xx is `502 branch_refused` (with
   `reason: "ruleset"` when the body names a repository rule). A 5xx or no
   answer is `502 bump_unknown`: the branch may exist.
5. `GET compare/{commit}...{new commit}` with the same token. It must say
   `ahead`, ahead by 1, behind by 0, one commit, and its `files` must be exactly
   the files sent, each `modified`, with additions and deletions both equal to
   the lines the edit changed. Otherwise `502 bump_mismatch` (or `bump_unknown`
   when it cannot be read) and no pull request; the branch is left.
6. `POST pulls`: `{title, head, base, body}`. A 201 whose `number` is above 0,
   whose `head.sha` is the commit and whose `base.ref` is the default branch.
   The body is fixed text with no name, host or request id. A 4xx is
   `502 pr_refused`; no answer or a 5xx is `502 bump_unknown`. Both leave the
   branch.

Failures before the branch also answer `503 app_cannot_bump` (the token request
was 403, 404 or 422), `502 token_refused` (a wider token), `502 bump_refused`
(a 4xx on a blob, tree or commit) and `502 github_unavailable`. Every answer
names the `step` and `branch_left`, and the `branch` when it is left or may
exist. Nothing is ever deleted and nothing is merged. `pr_url` is built from the
checked repository name and the number.

**The table.** Migration 11, `bumps`: one row per `request_id` with service,
version, `commit_id`, branch, state (`opening`, `open`, `merged`, `closed`,
`failed`, `lost`), `pr_number`, `bump_commit_id`, the step that failed,
`branch_left`, the last `checks` judgement, `head_changed`, `misses`, who (the
passkey id), the stored answer and times. A partial unique index allows one row
per service that is `opening` or `open`. A row left `opening` by a stop becomes
`lost` at start, with a stored answer that says the branch or the pull request
may exist. Old final rows are pruned as the other tables are (90 days, 1000
rows).

**The preview.** `GET /api/releases` gains a `bump` object: the configured bump
files (`path`, `kind`), `from` (the version the offers start from), the three
`offers`, `can_ask` and, when not, `refusal` (`version`, `bump_file` or
`bump_open`, in that order, tried with the patch offer) with a fixed `message`,
and `latest`: the service's newest row (`version`, `branch`, `state`, `checks`,
`head_changed`, `pr_number`, `branch_left`). The bump files are read in the
second round, in parallel, only when the service has `bump_files`. It holds no
text of any file. `proposals.file` is the tag of the version file's own version
when it is plain, above the latest stable tag and not one of the three, so that
a merged bump can always be released from the card.

**The follower.** In the release follower loop (60 s) each `open` row has its
pull request read: merged is `merged`; closed and not merged is `closed`; a
`head.sha` that is no longer the hub's commit sets `head_changed`. While it is
open the check runs and statuses of the pull request's current head are read and
judged with no required names: any failed run or status is `failing`; else any
unfinished is `pending`; else none at all is `pending`; else `passing`. The
service's `required_checks` are not used: they name the checks of a push to
main, and some never appear on a pull request. Three refused reads in a row, or
35 days, is `lost`. A rate limit pauses the pass. With no `open` row the pass
makes no call, and a final row is never read again. Every change empties the
service's cached previews.

**Audit.** The summary holds service, version (from the parsed version), commit,
branch, step, GitHub's status code, `pr_number` and flags (`repeat`,
`branch_left`, `ruleset`). No GitHub text, no token and no file content.

**Proved and not proved against GitHub.**

- Proved from GitHub's documentation (REST "Git commits: Create a commit",
  "Git references: Create a reference", "Pulls: Create a pull request",
  "Commits: Compare two commits", and "About commit signature verification"): a
  commit made by an App with no author, committer or signature is signed by
  GitHub, and "Create a commit" answers with `verification`. A pull request
  opened with an installation token starts `pull_request` workflows (seen in
  Sam's repositories for the factory's App).
- Seen on 2026-12-17 on real answers: compare with two full ids and no query
  answers `status`, `ahead_by`, `behind_by`, `total_commits` and `files` with
  `filename`, `status`, `additions` and `deletions`; `git/ref/heads/{branch}`
  answers `ref` and `object`, and a name that is only a prefix is a 404.
- Not proved until Sam's first bump: that the commit comes back verified in a
  SHA-256 repository. If it does not, the hub stops at step 3 with
  `commit_not_verified` and leaves only a commit object with no ref.
- Not proved: the text of GitHub's answer when a ruleset refuses a branch (the
  hub compares only the start of the message, as for the tag path).

### Release and deploy page (Proposed)

The Release panel also follows a tagged release to production: see
"Following a release (P3-04)".

One page, `#/ship`, replaces the Deploys and Releases screens. For Sam, releasing
and deploying are one flow. It is a move and a re-layout: no hub route, no
button and no refusal is new, and every text keeps the name and wording it had.
Since that merge the Release panel has been split into titled sections, and the
stable button and its confirm now say "Publish stable vX.Y.Z".
Everything here is **Proposed**.

- **Route.** The section id is `ship` and its label "Release and deploy", in the
  place Deploys had (seven sections). `#/ship` opens it with the first service
  chosen. `#/ship/<service>` opens it with that service chosen, when the name
  matches the hub's rule for a service name (`valid_name` in
  `crates/hub/src/registry.rs`): a lowercase letter, then lowercase letters,
  digits and dashes, at most 63 characters. `web/src/lib/nav.ts` keeps its own
  copy, and a test reads `registry.rs` and fails if the rule there changes. The
  old `#/deploys` and `#/releases` open the same section, so bookmarks keep
  working, and the address is not rewritten. Any other hash, including a bad
  service name, is Repositories. The page title is "Release and deploy ·
  ninja-admin".
- **The list.** A narrow column on the left with one entry for each service on
  the deploy board, in the board's order. The hub has no list of services that
  have release rules, so a service with rules but no board row cannot be shown
  without a hub change; the list is the board's services. Each entry is a link
  to `#/ship/<service>`, with `aria-current` on the chosen one, inside a `nav`
  named "Services". It shows the name (with "(stale)"), the staging and
  production versions (a dash where there is none), the board's marks in their
  tone (behind, mismatch), "deploying" while a deploy run of that service is
  live, and one status line. The status line is the first that applies: "Loading…"
  until the preview is read; "Not released from the panel." for a service with
  no release rules; the fixed text of a failed read; "<version> can be released"
  for the first of patch, minor, major or file that the preview allows, when the
  signing key is set; "Bump pull request open: <version>"; "Newest alpha: <tag>";
  and "No release ready.". The texts are fixed and keyed by name, and the hub's
  `message` and URLs are never shown. Long texts wrap inside the column.
- **The detail.** On the right: the service's name and repository as text, then
  the Release panel (`ReleasePanel.svelte`), then the Environments panel
  (`EnvironmentsPanel.svelte`). The Release panel starts with its head (Refresh
  with its last-read time, the stable tag, the follow, commits, CI and version
  file), then has these sections in order, each ruled off and titled: "Stable
  release" (the next version choice, notes, the stable button and, below it, its
  confirm, attempt and latest request), "Alpha build" (the newest alpha, Publish
  alpha and, below it, its confirm, attempt and latest request) and "Version
  bump" (Prepare next version with its pull request). Every refusal and state
  text is shown. A service with no release rules says "Not released from the
  panel." in its place. The Environments panel shows, for each environment of the
  board row in the board's order, the live version and smoke result, the run
  state, the Deploy button with its offer and reason, the break-glass flow, and
  the rollback select and button. A service with no environments says "No
  environments: this service is released only." A name in the address that is not
  on the board says "No service with this name.", with the list still usable,
  once the board has rows.
- **State survives a switch.** All the state of every service lives in
  `ReleaseDeploy.svelte`, keyed by service as before, and the two panels hold none:
  they read it and call handlers of the page. App keeps the page mounted while
  the stream is open and hides it with a `hidden` class on other sections. So a
  change of service, or leaving the section and coming back, drops no attempt in
  any phase, no request id or body, no follow or timer, no typed notes or
  break-glass reason, no picked version or bump kind, and no step-up in progress.
  A send that is under way finishes into its own service. The page is unmounted
  only when App drops the stream (sign-out, a 401 or the stream's `signed_out`).
- **Reads.** No preview is read before the section is first opened. After that
  the queue reads each service on the board once, up to 4 at once, and a service
  that appears later is read in turn. Follows keep reading for every service with
  a live attempt, whichever service or section is shown. A switch of service
  makes no read. A return to the section no longer re-reads the previews, which
  the old Releases screen did on every mount: Refresh, with its last-read time, is
  how to read again.
- **Narrow windows.** Below Tailwind's `md` width the list sits above the detail.
  From `md` up it is a fixed 14rem column beside the detail.
- **Rules of the page.** Classes only, no inline style, no form element, no
  `{@html}`; the stream's closed and connecting texts appear once, at the top.
  Links are built from the repository with the existing checks. The files are
  `ReleaseDeploy.svelte` (the page, which owns the list), `ReleasePanel.svelte`,
  `EnvironmentsPanel.svelte` and `releaseDeploy.ts` (the list's entries, order and
  status lines), with the parsing and texts staying in `releases.ts` and
  `deploys.ts`.

### Dispatch and follow (P2-03)

`crates/hub/src/dispatch.rs`. The handler checks in this order, all before any
GitHub write: the body (4 KiB, no unknown field), the `request_id`, the GitHub
App, the service by exact name, a repeat of the `request_id`, the stale rule,
the live commit statuses, `deploy_checks::check`, the attempt limit, the table
insert, and then the token and the dispatch. The attempt is counted at the check
and given back when the table refuses the row; from the insert on the work runs
in its own task, so a client that goes away cannot drop it.

- **Dispatch.** `POST /repos/{owner}/{repo}/actions/workflows/{workflow}/dispatches`
  on the repository's default branch (from the stored `repos` snapshot, checked
  as a ref), body exactly `ref`, `inputs` (`env`, `version`, and `break_glass`
  only for `Gate::BreakGlass`) and `return_run_details: true`. A service with no
  staging never gets `break_glass`. Only a `200` with a whole `workflow_run_id`
  above 0 is a run. The run link is built by the hub, never taken from an answer.
  The token request and the dispatch POST each have 10 seconds.
- **Stale rule.** The board row, the `deployments/{repo}/{env}` snapshot and the
  `repos` snapshot must each exist and be under 180 seconds old, or the answer is
  `503 board_stale`. The board stores the oldest input time, or "now" when it has
  none, so the deployments snapshot is what shows a row was never read. For
  production on a service with staging the tag's commit statuses are read at that
  moment (10 seconds); a failed read is `502 statuses_unread`.
- **Answers.** Each refusal before the insert stores nothing, so the same
  `request_id` works after a step-up. Statuses and bodies are the hub's own.

  | Outcome | Status, body | Audit reason | Row |
  |---|---|---|---|
  | Run started | `202 {request_id, service, env, version, run_id, run_url}` | allowed | `queued` |
  | Bad JSON, unknown field, bad `request_id`, over 4 KiB | `400 bad_request` | `bad_request` | none |
  | No GitHub App | `503 github_not_set` | `unavailable` | none |
  | Unknown service | `422 unknown_service` | `check_failed` | none |
  | A repeat | the stored answer (or `409 under_way` while `dispatching`) | allowed or the stored one, `repeat: true` | unchanged |
  | Same id, other body | `409 request_id_reused` | `check_failed` | unchanged |
  | Stale or never read | `503 board_stale` | `check_failed` | none |
  | Statuses not read | `502 statuses_unread` | `check_failed` | none |
  | `no_deploy`, `environment`, `version`, `no_gate`, `break_glass_reason` | `422 {error, message}` | `check_failed` | none |
  | `already_live`, `under_way`, `not_passed_staging`, `statuses_unknown` | `409 {error, message}` | `check_failed` | none |
  | Step-up needed | `403 {"error":"step_up_required"}` | `step_up_required` | none |
  | Over 10 token requests a minute | `429 rate_limited` | `rate_limited` | none |
  | Another dispatch live for the service and environment | `409 under_way` | `check_failed` | none |
  | Token answer 403, 404 or 422 | `503 app_cannot_dispatch`, "the GitHub App cannot start workflows yet" | `github_refused` (step `token`) | `refused` |
  | Token answer too wide | `502 token_refused` | `github_refused` (step `token_scope`) | `refused` |
  | Token 401, 429, 5xx, timeout | `502 github_unavailable` | `unavailable` (step `token`) | `refused` |
  | Dispatch answered 4xx | `502 dispatch_refused` | `github_refused` (step `dispatch`) | `refused` |
  | Dispatch 2xx with no run id, 3xx, 5xx, timeout | `502 dispatch_unknown` | `unavailable`, `maybe_started` | `lost` |

  Nothing is retried, and no `request_id` ever gets a second POST.
- **Table `dispatches` (migration 5).** Keyed by `request_id` (16 to 64 of
  `A-Za-z0-9-`), with service, environment, version, run id, state, the stored
  answer and times. A unique index allows one live dispatch (`dispatching`,
  `queued`, `waiting`, `deploying`) for each service and environment; the insert
  is the arbiter. The break-glass reason and the token are never in it.
  Retention is the hub's own: final rows older than 90 days, or past the newest
  1,000, are pruned on insert; a live row never is. A row left in `dispatching`
  by a stop becomes `lost` at start.
- **States and what the hub read.** `dispatching` (the call is in flight),
  `queued` (run `queued`, `requested` or `pending`), `waiting` (run `waiting`,
  shown as "waiting for approval"; the pending deployments are read and decide
  nothing), `deploying` (`in_progress`), `live` (`completed` with `success`),
  `failed` (`completed` with any other conclusion), `rolled_back` (as `failed`,
  and a failed job's check-run annotation has the title `ninja-deploy rolled
  back` at level `failure`), `refused` (GitHub or a check refused the dispatch;
  nothing started) and `lost` (see below). A status the hub does not know
  changes nothing.
- **Rolled back.** GitHub shows a rollback exactly like any failure of the deploy
  step. `rolled_back` therefore needs the deploy action in `ninja-actions` to
  emit the annotation `::error title=ninja-deploy rolled back::…`; nothing emits
  it today, so every failed deploy shows `failed` until it does. The reader is
  one trait method (`Runs::annotations`), one function (`is_rollback`) and one
  fixture, so it can be removed alone.
- **Follower.** One task, one `pass(now)` function. Every 5 seconds (or on a new
  dispatch) it reads each live run once, through the read client; with no live
  row it makes no GitHub call. It uses its own `RestGitHub` over its own
  `HttpsTransport`, whose read token still comes only from the unchanged read
  sign-in. A read error changes nothing. A rate limit pauses it for the time
  GitHub gave (an hour at most, a minute when none was given). Three refusals in
  a row for one run, a live row whose service or environment left the config, or
  a live row over 35 days old make it `lost`. `failed` is final once the failed
  job's annotations were read, or after three passes that could not read them.
  At start every non-final row is followed again, which matters because
  deploying ninja-admin restarts the hub.
- **Snapshots.** Source `runs`, key `run/{service}/{env}` (the latest dispatch
  that was not refused), topic `deploys`, body exactly `service`, `env`,
  `version`, `state`, `run_id`, `run_url`, `request_id`. It is put again at least
  every 60 seconds, so the stale flag means the follower stopped.
- **Limits.** A run re-run by hand after it finished is not followed again.
  `failed` also covers a job whose deploy step succeeded and a later step
  failed (the version is live and the board shows it). A `lost` dispatch may be
  running: the board shows it within a sweep and the workflow's concurrency group
  holds a second one back.
- **The hub's own values (not agreed).** The `request_id` shape, the retention,
  the budget of 30 rows a minute, the 10 token requests a minute, the answer
  statuses and bodies, the state `lost` and the source `runs`.

### Discord lines (P2-05)

When a deploy the panel started reaches `live`, `failed` or `rolled_back`, the
hub queues one line for a Discord channel and a separate task sends it. Lines
for deploys the panel did not start are not made. Nothing here is on the stream
or in the UI.

- **The outbox.** Table `discord_outbox` (migration 6), unique on `(request_id,
  state)`. The follower queues the line in the same transaction as the state
  change (`Db::dispatch_set_final`): the guarded `UPDATE` first, and only when
  exactly one row changed, an `INSERT ... ON CONFLICT (request_id, state) DO
  NOTHING`. So a pass that repeats, a restart or a second call queues nothing
  more, and a run has at most one line for each final state. The state change
  wins: if the insert fails, the run is still final, the follower logs one fixed
  error line ("a Discord line cannot be queued") and no line exists. Nothing is
  queued by `dispatch_answered`, by the recovery of a stop, for `refused` or
  `lost`, or for a row whose update changed nothing. `dispatch_set_state` is
  unchanged and is used for every other change.
- **The line.** Plain text, built from the registry entry the run matched (its
  name and repository), the row's environment (`staging`, or `production` for
  `prod`), the row's version only if it is a release tag, a fixed word for the
  state and the run link of P2-03, in angle brackets so that Discord shows no
  preview. If any part fails its check no line is queued and the state change
  goes ahead.

  ```text
  Deploy: <service> <version> is live on <environment>. <<run link>>
  Deploy: <service> <version> failed on <environment>. <<run link>>
  Deploy: <service> <version> was rolled back on <environment>. <<run link>>
  ```

  Nothing else is in a line: no request id, user, passkey, break-glass reason,
  text from GitHub or time.
- **The request.** `POST https://discord.com/api/webhooks/{id}/{token}?wait=true`
  with `Content-Type: application/json`, the hub's `User-Agent` and no other
  header, and the body `{"content": <line>, "allowed_mentions": {"parse": []},
  "flags": 4}`. The empty `parse` list means a line can never ping anyone, and
  flag 4 (`SUPPRESS_EMBEDS`) stops the link from expanding. `wait=true` makes a
  2xx mean that Discord saved the message. The hub builds the URL itself from
  the id and token: a variable that names `discordapp.com` is accepted and still
  sent to `discord.com`. The answer body is read under the cap and dropped; only
  a 429's `retry_after` is read from it.
- **The sender.** A separate task, started by `start_background`, that the
  follower and the deploy handler never await. `Sender::step` makes one attempt
  and returns how long to wait; it takes the time from the injected clock and
  only `run_sender` sleeps. It sends the oldest pending line first, so order is
  kept. Every database call runs on `spawn_blocking`, and no log line is written
  inside one. After any answer that is not a 2xx, or a failed row update, the
  sender sends nothing before the time it has kept in memory, whatever wakes it.
  A line Discord accepted is never posted again by the same process: if marking
  its row sent fails, only the row update is tried again, with one fixed error
  line.

  | Answer | What the sender does |
  | --- | --- |
  | 2xx | The line is marked `sent`. |
  | 429 | Waits for `Retry-After` or the body's `retry_after`, in seconds. A value that is not a finite number of zero or more counts as missing. Missing is 60 seconds. The wait is kept between 1 and 300 seconds. It is not an attempt. |
  | 400 | This line is given up at once; the next may go. |
  | 401, 403 or 404 | The webhook is refused. This line is given up, one fixed error line says that no line will be sent until the hub restarts, and no further request is made in this process. Lines queued later are given up without a request. |
  | Anything else (a wire error, a timeout, 3xx, 408, 5xx, another 4xx) | An attempt. The pauses are 10 seconds, 30 seconds, 1, 2, 5 and 10 minutes, then 15 minutes each. After 12 attempts (about 94 minutes) the line is given up. |

  Giving up logs one fixed warning with the attempt count and the status only
  ("a Discord line was given up"). A pending line older than 2 hours is given
  up without a request, which also covers a line left while the variable was
  unset or the hub was stopped: a line that arrives long after its deploy reads
  as news.
- **Delivery.** A line is queued once and sent at least once. If the hub stops,
  or the connection drops, between Discord's answer and the row update, the line
  can appear twice.
- **Retention.** `sent` and `given_up` rows are pruned 30 days after they were
  done, and done rows past the newest 1,000 are pruned too. A pending row is
  never pruned.
- **The wire.** `DiscordWire` in `sources/https.rs`, a fourth client with its
  own pool (see "Discord transport" under "The hub process").
- **Unset.** With `NINJA_ADMIN_HUB_DISCORD_WEBHOOK_URL` unset or blank nothing is
  queued, no sender is built, the hub starts as before and logs one fixed info
  line. Lines for runs that end while it is unset are lost by design, and
  setting it later does not send old lines. A value that is set and is not a
  webhook URL stops the hub at start, as the other secrets do.
- **The hub's own values (not agreed).** The line texts, `flags: 4`, the 60
  second default and the 1 and 300 second limits of a 429, the pauses, the 12
  attempts, the 2 hours, the retention of 30 days and 1,000 rows, the 32 to 128
  character token rule, and the table's name and columns.

### The deploy button (P2-04)

`web/src/lib/EnvironmentsPanel.svelte` (on the Release and deploy page, see
"Release and deploy page"), `DeployConfirm.svelte`, `deployRequest.ts`,
`stepup.ts` and `deploys.ts`. The UI never works out the rules: the hub says in
`offers` (see "The deploy board") whether a deploy of the latest release is
allowed, and the POST stays the real check.

- **Where the offers are worked out.** In `board.rs`, from the stored board
  inputs through `deploy_checks::check`, with no GitHub call. The UI shows the
  refusal as fixed text from one table (`REFUSAL_TEXT` in `deploys.ts`, keyed by
  the refusal name, covering the names of `deploy_checks` and of the POST's
  answers). A name the table does not know shows as the name itself, as text. A
  test reads `deploys.ts` and fails if a name of `Refusal::ALL` has no entry.
- **When a button is on.** All of: the stream is `live`, the board item is not
  stale, the offer has no refusal, no attempt is open for that service and
  environment, and no `runs` item for them is `dispatching`, `queued`, `waiting`
  or `deploying`. A run in a final state never turns a button off. An off button
  always has its reason next to it, and the version it would deploy is shown
  before the click.
- **One attempt, one `request_id`.** Staging sends at the click. Production and
  break-glass open a panel that names the service, the version and the
  environment; the version is the one the panel showed, whatever the board says
  later. Confirming makes one `crypto.randomUUID()` and builds the body once:
  exactly `service`, `env`, `version`, `request_id`, plus `break_glass_reason`
  (the trimmed text) on a break-glass deploy only. The same id and body go again
  in two cases only: once after a passkey check that passed, and by "Try again"
  after no answer. A new click after the attempt ended makes a new id.
- **Step-up.** On `403` with the body `{"error":"step_up_required"}` (and no
  other answer) the screen runs one passkey check with `stepup.ts` (start,
  `navigator.credentials.get`, finish on `/auth/step-up/`) and sends the same
  request once more. A failed or cancelled check is not repeated, because
  failures count toward the sign-in lockout, and shows a fixed text that says the
  deploy was not started. A second `step_up_required` stops with a fixed text. A
  `401` calls `onsignedout`. The helper is shared, for later routes that need a
  fresh check.
- **Answers.** Any `202` is a start and has no retry. A refusal with an `error`
  name shows its fixed text; `message` is never read. `dispatch_unknown` and a
  run in `lost` say to check Actions before trying again and offer no retry for
  that request. An answer that is not JSON with an `error` name (a network
  failure, a proxy answer while the hub restarts) is "no answer": fixed text and
  "Try again" with the same id and body. `under_way` is shown as its text, and
  nothing is sent by a timer, a reconnect or a stream event.
- **Following.** After a `202` the block shows the version as queued, with the
  link, until a `runs` item with the attempt's `request_id` arrives; from then on
  the stream item wins. A line names its version ("v2.13.0: live") and a stale
  item is marked. `waiting` shows "Waiting for approval on GitHub" (the panel's
  step-up is the approval; a GitHub reviewer shows as waiting, O4). A link is
  built from `run_url` only when it is exactly
  `https://github.com/<repo>/actions/runs/<positive integer>` for the service's
  own repository; otherwise there is no link at all.
- **Break-glass.** Offered only for `prod` when the offer's refusal is
  `not_passed_staging` and the service has staging. The panel says what it skips,
  that a fresh passkey check is still needed, and that the reason goes to the
  audit log and to the deploy workflow, which prints it in the run's log. The
  reason is checked in the UI by `checkReason`, which is never looser than the
  hub's `validate_reason` (trimmed, 10 to 300 code points, no control character,
  no white space but a space, none of the invisible code points), and again by the
  hub. It lives only in the panel's state and is cleared when the attempt ends.
- **Policy.** Classes only: no `style` attribute or directive. No console call,
  storage, cookie or URL change. Nothing from an answer body or the run link is
  logged or kept.
- **Rollback.** Under each environment's deploy button, when the hub lists
  versions (`rollback`, see "The deploy board"), the screen shows a select of
  them (a version with a refusal is disabled and shows its fixed text from
  `REFUSAL_TEXT`), a "Deploy selected version" button and a note that the list
  is the hub's best knowledge of what is still on the host and that an older
  version is uploaded again if it is gone. The button opens the same confirm
  panel as a production deploy, for staging too, naming the service, the version
  and the environment and saying it replaces the live version. It uses the same
  attempt (`runKey`), `request_id`, step-up and answer code as the deploy
  buttons, so confirming sends exactly `service`, `env`, `version` and
  `request_id`, and there is no break-glass from the list. The button has the
  same rules as the deploy buttons (stream live, row not stale, no open attempt,
  no run under way) and the chosen version's own refusal. One function gives the
  chosen version (the stored pick if it is still listed, else the first without
  a refusal, else the first), and the select and the click both use it; the
  attempt's version is fixed when the panel opens. `deploys.ts` drops a whole
  `rollback` entry that is malformed: an environment that is not `staging` or
  `prod`, more than four versions, a version that is not a release tag or is
  repeated, or a refusal that is not `null` or a name. While a rollback panel is
  open the environment's deploy button is off, and the other way round. A
  rollback to a version that has left the host works, because the deploy action
  uploads it again.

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
- For the hub, P1-07 adds no crate and changes no feature. CBOR and the
  WebAuthn checks are written by hand on `ring` (ES256 verification, SHA-256 and
  random bytes), `serde_json` and the existing base64url functions.
  `webauthn-rs` needs `openssl`, and the RustCrypto passkey crates are outside
  this list, so none is used. `Cargo.lock` does not change.
- For the hub, P1-04 adds no crate and changes no feature. The contract client
  uses the agreed `hyper-util` and `hyper-rustls` for a second peer, through
  `https_or_http()`, which is a builder method and not a feature.
- For the hub, P2-05 adds no crate and changes no feature. The Discord client
  is a fourth wire over the same `hyper-util` and `hyper-rustls`.
- For the hub, P4-02 adds no crate and changes no feature. The Cloudflare client
  and the collector use what P4-01 used. The token reaches only the
  `Authorization` header.
- For the hub, P4-03 adds no crate and changes no feature. The request
  collector uses the same client, token and budget.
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
  The optional `[cloudflare]` table (P4-02) has the key `account_id` (**Proposed**
  name): exactly 32 lower-case hex characters, with a fixed error that never
  holds the value. P4-03 adds the optional `zones` (**Proposed** name): a list
  of 0 to 10 zones. An entry is the zone id as text, or a table
  `{ id = "<ZONE_ID>", name = "example.com" }` (**Proposed** key names), and
  both forms may be mixed. An id is exactly 32 lower-case hex characters; a name
  is a lower-case DNS name of at most 253 characters; no id and no name is
  repeated; any other key in the table is an error. The errors are fixed text
  that never holds a value. With none, the request
  collector does not run and a leftover `cloudflare`/`zones` snapshot is
  removed (`r2` stays). `Debug` of the config prints `<set>` for the account id
  and each zone id and name, and `--check` adds `Cloudflare zones N`, the count. The Cloudflare collector starts only when the table and the
  variable `NINJA_ADMIN_HUB_CLOUDFLARE_TOKEN` are both set; with one of them the
  hub logs one warning that names what is missing, and with neither it logs one
  info line, and the hub runs as before. When the collector does not run, the
  `cloudflare` snapshot is removed and the rollups stay. Unknown keys are errors. No key holds a secret, and an error names the key and the
  line but never prints the file's text. Examples: `config/hub.example.toml`
  and `config/hub.dev.toml`.
- **Sign-in.** An optional `[auth]` table: `rp_id`, `origin` and `hosts` (see
  "Sign-in (P1-07)"). With `[auth]` set the hub also keeps the audit log and serves
  `GET /api/audit` (P2-01). The environment variable `NINJA_ADMIN_HUB_SETUP_CODE_SHA256`
  holds the SHA-256 of the first-run setup code. `--check` says `sign-in
  configured` or `not configured`, and `setup code set` or `unset`, and never a
  value. `--forget-passkeys` recovers a lost passkey.
- **Two listeners.** `listen` serves `/healthz` and `/readyz` and nothing under
  `/admin/v1`. It also serves the embedded UI at `/` and `/assets/…`. The UI
  uses hash routes and there is no `index.html` fallback, so any other path is
  404. The UI's HTML and the web router's 404s carry the
  `CONTENT_SECURITY_POLICY` constant from `web.rs` (same origin only, no inline
  script or style, no framing), `X-Frame-Options: DENY` and
  `Referrer-Policy: no-referrer`. Assets carry `nosniff`, the immutable cache
  and `Referrer-Policy`. The hub sets these and the proxies pass them through.
  The admin listener never serves the UI. `admin_listen` serves the hub's
  own `/admin/v1/manifest` and `/admin/v1/status` through the contract crate
  (D4). The two must differ, and neither may be `0.0.0.0` or `::`: at deploy
  the admin listener binds the tailnet address, so the unit must start after
  Tailscale.
- **Stream.** `listen` also serves `GET /api/stream`, which needs a session
  (P1-07). The hub starts its pump and a one-second ticker at start, and ends the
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
- **Discord transport.** The sender reaches Discord through `DiscordWire` in
  `sources/https.rs`, a fourth client with its own pool: the compiled-in roots,
  `https_only()`, HTTP/1, no proxy and no redirect (a 3xx is a failed attempt).
  The connect timeout is 10 seconds, the total timeout 15 seconds and the body
  cap 64 KiB. Before it builds anything it checks the request as text and
  refuses, with fixed text that does not echo the URI, anything that is not a
  `POST` to exactly `https://discord.com/api/webhooks/` followed by 1 to 20
  digits, `/`, 32 to 128 token characters and `?wait=true`. The webhook's token
  is in that URL path, and hyper-util 0.1.21 logs no path for an absolute URI,
  so an upgrade of hyper-util needs that read again. No `Request` is ever
  formatted, and no error or log line holds a URL, an answer body or the text of
  a wire error.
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
  kept. ninja-ingest listens on loopback by default, and the hub can reach it
  in one of two ways. Either ninja-ingest listens on its tailnet address
  (`allow_non_loopback = true`), or, as the owner runs it, ninja-ingest keeps
  its loopback bind and Tailscale Serve in its container forwards
  `https://<ingest-name>.<tailnet>.ts.net` to `http://127.0.0.1:9091`. The
  hub's `[ingest] url` is then that https name, with no port and no path.
  Either way the Tailscale ACLs must let only the hub reach it.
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
  `SHA256SUMS`. A `v*` tag publishes both and deploys nothing. The owner starts
  each prod deploy by hand by running `deploy.yml` from `main`, and starting it
  is the approval. `deploy.yml` deploys through
  `NinjaGoldfinch/ninja-actions/deploy@v1`. `/readyz` is the health URL because
  it reports the version, so the host waits until the new release answers. The
  hub has one host and no staging (O2), so no status is required and a healthy
  deploy sets `prod/deployed`. A pull request that touches the release files,
  the toolchain pin, the Cargo files, `crates/` or `web/` builds and checks the
  release but publishes nothing.

  `docs/DEPLOY.md` is the owner's runbook for the host: `deploy/proxmox-setup.sh`
  makes the container and `deploy/install-hub.sh` sets up the hub's user, config
  and unit, after which releases reach the host only through `deploy.yml`.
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
  how many services there are and how many have a contract, and (P2-05) whether
  the Discord webhook is set or unset. It does not open the database, so a bad
  `storage.database` path is found only when the hub starts. The Discord webhook
  has its own optional variable, `NINJA_ADMIN_HUB_DISCORD_WEBHOOK_URL`: trimmed,
  `https`, host `discord.com` or `discordapp.com`, path
  `/api/webhooks/<ID>/<TOKEN>` with a numeric id and a token of 32 to 128
  characters of `A-Za-z0-9_-`, and no port, user, query, fragment or trailing
  slash. Unset or blank means no Discord lines. Any other value stops the hub at
  start with an error that names the variable and never holds the value.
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

## The Cloudflare client (P4-01)

The client reads Cloudflare's GraphQL Analytics API for the storage and traffic
screens. P4-02 wires it in (see "What the hub stores" and "Collection
intervals"). Every fixture it is tested with is hand-written from Cloudflare's
pages: **no real answer has been seen**, and these are still guesses: the one
hour window with no `datetime` dimension, the row limits (100, 1000 and 100),
the empty bucket name, and how often storage rows appear (a bucket with none in
an hour is stored with its size not known). A later task should record a real
answer (trimmed, with placeholders) and correct the mapping where it guessed
wrong.

**The record.** `StorageRecord` (`crates/hub/src/storage.rs`) is one bucket over
one period: provider (`R2`; B2 may follow), bucket, `bytes` (payload plus
metadata size, the largest value in the period), `objects` (the largest count),
`operations` (requests for each action type, as Cloudflare's `actionType` names
them, not split into pricing classes), `egress` and `period` (unix
milliseconds, half open). Egress holds `download_bytes`, the egress the screens
mean, and `upload_bytes` beside it. Both are a lower bound, because Cloudflare
leaves out transfers under 100 KiB. Its stored form is `storage_rollups` (see
"What the hub stores"). `r2_records` maps the three R2 datasets
(`r2StorageAdaptiveGroups`, `r2OperationsAdaptiveGroups`,
`r2BandwidthUsageAdaptiveGroups`) into records. A row whose `bucketName` is the
empty string is skipped: **this is a guess**, that such a row is an operation
on the account itself, such as listing buckets. A row with no `bucketName`, or
a bad name, is an error. A name is R2's own rule (3 to 63 lower-case letters,
digits and `-`) or, for a bucket in a jurisdiction, 2 to 16 lower-case letters,
one `_` and then such a name (`eu_my-bucket`, from Cloudflare's metrics page);
the prefix stays in the name. Requests are summed over every `actionStatus`. An
error text names the dataset and the field and never holds a value from the
answer.

**The zone dataset (P4-03).** One more request in each pass, written in the
form `query_cost` accepts: `zones(filter: {zoneTag_in: $zoneTags})` over the
configured zones (1 to 10), with `zoneTag` selected so that each answer entry
can be matched to its zone, and `httpRequests1hGroups(limit: 100, filter:
{datetime_geq: $from, datetime_lt: $to}) { sum { requests bytes
responseStatusMap { edgeResponseStatus requests } } }` over one whole UTC hour.
`requests` is every request the edge answered for the zone in the hour, cached
or not; `bytes` is the bytes the edge sent to clients; `responseStatusMap`
splits the requests by the HTTP status the edge returned. The collector sums a
zone's rows, and each status goes to its class (100 to 599 by hundreds, the
rest `other`). A zone in the answer with no row is zeros (no traffic); a zone
asked for but not in the answer gets no record. The query is one constant equal
to `fixtures/cloudflare/zones_request.json`; it selects no client address, path,
country or other dimension. `query_cost` counts `zoneTag` as a node, so the
hub's cost is 2 for each zone, above Cloudflare's likely N: the safe side.
Guesses still open, from no real answer: that the hourly dataset is on the
owner's plan (the fallback is `httpRequestsAdaptiveGroups`, a later task), that
`zoneTag` can be selected inside `zones`, that the variable type is `[string!]`,
and what Cloudflare does with a zone the token cannot read. The token needs
Zone, Analytics, Read as well.

**The wire.** One `POST` to `https://api.cloudflare.com/client/v4/graphql`,
fixed in code (no config key, no override). `CloudflareWire` in `https.rs` is
the only code that opens the socket: HTTPS only, compiled-in roots, HTTP/1, no
proxy, no redirect, a 10 second connect timeout, a 30 second total timeout and
a 2 MiB body cap. It refuses any request that is not a `POST` to exactly that
URL before it builds anything, so the token cannot be sent anywhere else. The
headers are `Authorization: Bearer <token>` (marked sensitive),
`Content-Type`, `Accept` and `User-Agent: ninja-admin-hub/<version>`. There is
no `X-Rate-Limit-Type`: the hub stays in Cloudflare's default per-user mode.

**The token.** It is an analytics-read token (D7). The client cannot check what
a token may do, so the owner must create it with Account Analytics read (and
Zone Analytics read for P4-03) and nothing else, limited to the owner's account
and zones. It is held in memory in `AnalyticsToken`, which has no `Display`, no
`Serialize` and a redacted `Debug`. It reaches one place, the `Authorization`
header. It is never in a log line, an error, the body or the URL. An error
message inside a GraphQL answer is never kept: the answer's `extensions.code`
is read and nothing else.

**What a query costs.** Cloudflare's default quota is 300 queries in five
minutes for each user, and counts a request as its scopes multiplied by the
dataset nodes they apply to. `query_cost` counts the same way, so
`analytics_request.json` costs 3 (one account with two nodes, one zone with
one). It reads only one form, and P4-02 and P4-03 must write their queries in
it: a single `query` with the root field `viewer`, whose children are
`accounts(filter: {accountTag: ...})` and `zones(filter: ...)` blocks. A
`zones` filter is `{zoneTag: <one value>}` (a `$name` there must name a string), or `{zoneTag_in: $name}` where
`variables[name]` is an array of 1 to 10 strings. Each block holds the dataset
nodes; their arguments and selections are skipped by depth and never read. The
cost is the sum of each block's scopes times its nodes. The client refuses,
with one fixed text and before anything is sent, a query longer than 16 KiB,
more than one operation, a mutation or subscription, a fragment or `...`, a
directive, an alias on `viewer`, a scope block or a dataset node, a scope block
with no filter or no dataset node or nested in another, any child of `viewer`
other than `accounts` and `zones`, an `accounts` filter that is not a single
`accountTag`, a `zones` filter in any other form, and unbalanced brackets or an
unterminated string.

**The scheme.** The wire compares the text of the parsed URI with the one fixed
URL. The `http` crate lower-cases the scheme when it parses, so `HTTPS://` is
the same URL and goes to the same fixed host: the wire cannot tell it apart and
it does no harm. The host and the path keep their case, so an upper-case host
or path is refused (tests pin both).

**The budget and the back-off.** These numbers are the client's own safety
values and are not owner decisions; the collection interval in "Collection
intervals" stays proposed. The client spends at most 100 queries in any 300
seconds, a third of Cloudflare's 300, because the dashboard and other tools
share the quota. A call that does not fit sends nothing and answers
`RateLimited` with the time until it would. After a refusal (HTTP 429, or the
GraphQL code `budget` that only the opt-in account-based mode gives) the client
pauses for 300 seconds, then 600, 1200, 2400 and at most 3600, and sends
nothing during a pause. A `retry-after` header of digits on a 429 can lengthen
the pause, up to 3600; any other form is ignored. Only a clean HTTP 200 sets
the count back. Every call sends at most one request and never retries. HTTP
503 is `Unavailable` and starts no pause. All arithmetic saturates, the count
of refusals stops at 8, and a pause never ends later than its own length after
the clock's current reading.

**The screens (P4-04).** The Storage and Traffic screens take the newest hour
from the `cloudflare`/`r2` and `cloudflare`/`zones` snapshots, and the trends
from `GET /api/storage/trend` and `GET /api/traffic/trend` (**Proposed**: the
paths, the window of 30 day rows and 48 hour rows, the 64-bucket cap and the
20,000-row limit). A trend is not in the snapshot bodies because a body that
changed every hour and held 30 days of rows would be sent again, whole, to every
stream on every change, and would fill the replay buffer. The routes sit under
the session guard, change nothing, are not audited, take no query parameter, use
fixed SQL text with bound parameters, and log fixed text only (no zone id, no
account id, no bucket name). The window is measured from the hub's clock, not
from the newest row. The collector reads one to two hours behind, so an hour line
usually has about 46 points, and before the first full day of data a day line is
short. The current UTC day is partial: the traffic day line of requests (a flow)
leaves out a newest day of fewer than 24 hours, and the storage size line (a
level, the largest value of the day) keeps it. A bucket that is in the trend but
not in the snapshot is quiet this hour: its operations and egress show a dash.
A zone's name comes from the hub's config, beside its id: Cloudflare's List
Zones route needs Zone Read, which the hub's token does not have. The name is
put into the `zones` snapshot body from the configuration now loaded, so a new
name shows at the first good pass after a restart. A zone with no name shows by
the start of its id. Where the screen reads the storage answer's `truncated`, it shows "Showing
the first 64 buckets."
