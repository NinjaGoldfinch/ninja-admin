# The admin contract, version 1 (draft)

**This is a draft, not final.** P0-04 builds the contract crate and corrects
this document wherever the types have to differ. If the code disagrees with
this document, the code is right and the document is corrected.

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
  (The passkey check rests on D6, which is Proposed. See `DECISIONS.md`.)
- **Events.** Each SSE event has an `id` that only grows. A client resumes with
  `Last-Event-ID`. The server sends a comment line every 15 seconds so that an
  idle connection is not dropped.
- **Compatibility.** Within version 1, changes only add fields. A client ignores
  a field it does not know. A server refuses a request field it does not know.
- **Errors** are JSON: `{ "error": { "code": "...", "message": "..." } }`.

Services already have routes that overlap. `riot-proxy` serves `/healthz`,
`/readyz`, `/status`, `/v1/admin/info`, `/v1/admin/recent` and
`/v1/admin/metrics`. Its contract task maps these and does not duplicate them.
