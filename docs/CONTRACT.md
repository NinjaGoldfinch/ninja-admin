# The admin contract, version 1 (draft)

**This is a draft, not final.** P0-04 builds the contract crate and corrects
this document wherever the types have to differ. If the code disagrees with
this document, the code is right and the document is corrected.

The types are in `crates/contract`. The canonical examples are the files under
`fixtures/contract/`; each is read and written back unchanged by a test. The
shapes of the metrics response, the action result and the event were not in
the first draft and were chosen in P0-04.

Base path `/admin/v1`, on the tailnet listener. Every request carries
`Authorization: Bearer <token>`. A token has `read`, or `act`; `act` includes
`read`. A service is given the SHA-256 of its token, not the token.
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
  "capabilities": ["status", "metrics", "events", "actions", "config"],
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

`state` is `ok`, `degraded` or `down`. `detail` may be empty.

All timestamps are RFC 3339 strings. The types do not validate them.

`GET /metrics`:

```json
{
  "at": "2026-12-01T00:05:00Z",
  "values": [
    { "id": "cache_entries", "value": 1234 },
    { "id": "hit_ratio", "value": 0.5 }
  ]
}
```

`POST /actions/{id}` takes `{ "params": {}, "request_id": "<uuid>" }`.
`params` may be left out and then means `{}`. `request_id` is required and is
an opaque string; a UUID is recommended. The answer is an action result, and
`GET /actions/runs/{run_id}` returns the same shape. **Every result carries a
`run_id`, a `200` included.** `state` is `running`, `succeeded` or `failed`.
A `200` carries `succeeded` or `failed`; a `202` carries `running`. A
`succeeded` result carries `result`; a `failed` one carries `error`. `null` and
a missing `result` mean the same.

```json
{
  "run_id": "run-0001",
  "request_id": "6f1c1a52-7c4e-4d0e-9a54-0f4f6c2b8a10",
  "state": "succeeded",
  "result": { "flushed": 1234 }
}
```

```json
{
  "run_id": "run-0002",
  "request_id": "0b9d4c1e-2f3a-4b7c-8d6e-1a2b3c4d5e6f",
  "state": "failed",
  "error": { "code": "bad_request", "message": "unknown namespace" }
}
```

An event is the JSON in the `data:` line of one SSE event. Its `id` is also
sent in the SSE `id:` field, and a client resumes with it as `Last-Event-ID`.

```json
{
  "id": 42,
  "kind": "cache.flushed",
  "at": "2026-12-01T00:06:00Z",
  "data": { "entries": 1234 }
}
```

Rules:

- **The manifest drives the UI.** The panel draws metric tiles, action buttons
  and forms from it. A new service needs no change to the panel.
- **Actions are safe to repeat.** The body is
  `{ "params": {}, "request_id": "<uuid>" }`. A repeat of one `request_id`
  returns the first result. An action answers `200` with its result or `202`
  with a `run_id`.
- **`danger`** is `none`, `confirm` or `step_up`. The hub asks for a fresh
  passkey check before it calls a `step_up` action.
  (The passkey check rests on D6, which is Proposed. See `DECISIONS.md`.)
- **Events.** Each SSE event has an `id` that only grows. A client resumes with
  `Last-Event-ID`. The server sends a comment line every 15 seconds so that an
  idle connection is not dropped.
- **Compatibility.** Within version 1, changes only add fields. A client ignores
  a field it does not know. A server refuses a request field it does not know.
  Two value sets are open: a `capabilities` entry and a metric `kind` that a
  client does not know are kept and written back unchanged. The others are
  closed, and an unknown value is a parse error: `state` of a status and a
  check, `danger` and the `state` of a run. For `danger` this is deliberate,
  because an unknown level must never be read as `none`.
- **Errors** are JSON: `{ "error": { "code": "...", "message": "..." } }`.
  Codes: `unauthenticated` (`401`, with `WWW-Authenticate: Bearer`),
  `forbidden` (`403`, a known token without the scope), `not_found` (`404`) and
  `bad_request` (`400`). A missing header, a wrong scheme, an empty token and
  an unknown token all get the same `401` answer, and no answer holds the
  token.

Services already have routes that overlap. `riot-proxy` serves `/healthz`,
`/readyz`, `/status`, `/v1/admin/info`, `/v1/admin/recent` and
`/v1/admin/metrics`. Its contract task maps these and does not duplicate them.
