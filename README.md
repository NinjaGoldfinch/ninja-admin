# ninja-admin

One hub and one web UI that show every repository, service and host the owner
runs, and that start deploys and releases through the existing `ninja-actions`
pipeline. It is reachable over Tailscale only.

**It does not do anything yet.** The Cargo workspace (`crates/contract`,
`crates/hub`), the `web/` package and the gate exist, and the panel itself is
not built. Run `just setup` once, then `just check`. The documents are in
`docs/`, and the task list is `docs/IMPLEMENTATION_PLAN.md`.

Only the visibility is still Open (O1, see `docs/DECISIONS.md`).

To set up the hub's host, follow `docs/DEPLOY.md`.
