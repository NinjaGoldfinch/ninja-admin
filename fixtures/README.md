# Fixtures

Recorded answers from the outside systems. The fakes in
`crates/hub/src/sources/fake.rs` read them, so the tests need no network.

## Layout

A file's path mirrors the request it answers.

| Directory | System | Path to request |
| --- | --- | --- |
| `contract/` | a service's admin API | `manifest.json`, `status.json`, `metrics.json` and the other contract bodies |
| `github/` | GitHub REST | `installation/repositories.json`; `repos/<owner>/<repo>/commits/<ref>/check-runs.json`, `.../commits/<ref>/status.json`, `.../tags.json` (one page), `.../compare/<base>...<commit>.json`, `.../pulls.json`, `.../releases/latest.json`, `.../deployments/<environment>.json`, `.../deployments/<id>/statuses.json`, `.../actions/jobs/<id>.json`, `.../contents/<commit>/<path>.json` (one file read at one full commit id, in GitHub's contents shape; a missing file answers as missing); `repos/<owner>/<repo>/actions/workflows/<workflow>/dispatches.json` (the 200 answer of a dispatch with `return_run_details`), `.../actions/runs/<id>.json`, `.../actions/runs/<id>/pending_deployments.json`, `.../actions/runs/<id>/jobs.json`, `.../check-runs/<id>/annotations.json`; `app/installations/dispatch-token.json` (the answer to a dispatch token request), `app/installations/contents-token.json` (the answer to a contents token request); `repos/<owner>/<repo>/repo.json`, `.../branches/<branch>.json`, `.../commits-since/<tag>...<commit>.json` (a compare page with `total_commits` and commits), `.../releases/tags/<tag>.json` (with `assets`), `.../actions/workflows/<workflow>/runs/<commit>.json` (the push runs of one commit, as GitHub's run list; a missing file is an empty list), `.../git/ref/tags/<tag>.json`, `.../git/tags/created-verified.json`, `.../git/tags/created-unverified.json`, `.../git/refs/created.json`, `.../git/refs/exists.json` |
| `ingest/` | `ninja-ingest` | `hosts.json`; `hosts/<host>/stats.json`, `hosts/<host>/alerts.json` |
| `cloudflare/` | GraphQL Analytics | `analytics_request.json` (the request) and `analytics.json` (the answer); `r2_request.json` and `r2_answer.json` (the three R2 datasets); `zones_request.json` and `zones_answer.json` (a zone's hourly requests, hand-written; three zones asked, two in the answer); `rate_limited.json` (an HTTP 429 body) and `budget.json` (the `budget` code, in an HTTP 200 body) |

A missing file answers as a 404 would, except `releases/latest.json` (no
release) and a host's `alerts.json` (no events). Each list file holds one page.
A commit id is 64 lowercase hex characters here, because this repository uses
SHA-256 git objects. The hub also reads repositories with 40 character ids, so
no code may require one length.

## Which are hand-written

Every file under `github/`, `ingest/` and `cloudflare/` is hand-written. None
was recorded from a real system.

- `github/` follows GitHub's REST documentation, trimmed to the fields the hub
  reads. The over-1-MB shape of a contents answer (`encoding` `none`, empty
  `content`) follows GitHub's documentation and has not been seen.
- `ingest/` follows `ingest/src/api.rs` and `src/sample.rs` in
  `NinjaGoldfinch/ninja-monitor`. The stats fixtures follow `Sample` in
  `src/sample.rs`, plus `received_at`, with every field present. The fake
  answers 404 (an unknown host) when `hosts/<host>/` does not exist, and 503
  (no samples yet) when the directory has no `stats.json`.
- `cloudflare/` follows the GraphQL Analytics documentation and the R2 metrics
  page (`r2_request.json`, `r2_answer.json`), and the errors and rate limiting
  pages (`rate_limited.json`, `budget.json`). No real answer has been seen. It
  uses the placeholders `<ACCOUNT_ID>` and `<ZONE_ID>`.
- `contract/` is written to `docs/CONTRACT.md`.

## Recording a real fixture

1. Make the request yourself, with the token taken from your environment and
   never typed into a file or a shell history. Save the body.
2. Trim it to the fields the hub reads.
3. Replace every token, account id, zone id, email address and private or
   tailnet address with a placeholder such as `<ACCOUNT_ID>`, `<ZONE_ID>` or
   `<HOST>`. Private ranges are 10/8, 172.16/12, 192.168/16 and 100.64/10;
   tailnet names are the ones under the tailnet's own domain.
4. Check that the path mirrors the request, then run the tests.

A committed fixture holds none of these: no token (including a `Bearer <TOKEN>`
header), no account id, no zone id, no email address, no private or tailnet
address. The `fixtures_scan` test in `crates/hub/tests` reads every file here,
this one too, and fails on any of them.

The P3-03 fixtures for the release page (`repo.json`, `branches/`,
`commits-since/`, `releases/tags/`, `git/ref/`, `contents-token.json`) follow the
shapes read from GitHub for a tag the owner made by hand, but are written by
hand. The create answers (`git/tags/created-*.json`, `git/refs/*.json`) were not
seen for a tag the hub made: they follow GitHub's documentation, and the first
real tag will show whether they are right. `signing/` holds two tag objects
that real git (with `gpg.format=ssh`) made with the throwaway key in
`crates/hub/tests/keys`: one for a 40-character commit and one for a
64-character commit, both for tag `v1.2.3`, tagger `ninja-admin-hub
<tagger@example.com>` and 1797411600 seconds. The key is never in `fixtures/`.

`bump/` holds hand-written files for the version-bump edits (P3-05), in the shape
of the real ones with made-up content: `kage-api/pyproject.toml`,
`kage-api/uv.lock` and `kage-api/openapi.json`, and `kage-recorder/package.json`.
kage-api is a private repository, so none of its real files is copied. For
ninja-admin the test reads the repository's own `Cargo.toml` and `Cargo.lock`.
