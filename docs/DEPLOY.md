# Deploying the hub

This is the owner's runbook for the hub's host. It is written for one
unprivileged Debian container on your Proxmox box, reachable over the tailnet
only (O2). There is one container, which is `prod`. There is no staging host.
Nothing here names a real host, address, tailnet or account: replace every
`<PLACEHOLDER>`.

The scripts were written from the documentation of Proxmox, Tailscale and
`ninja-actions`. On 2026-12-15 the owner ran `proxmox-setup.sh` (after its umask
fix) and deployed v0.1.0 with `deploy.yml`, and did the own-domain steps by hand
the same day. "Known limits" at the end says what has and has not been run.

The order matters. The container needs the deploy key's public line, so make the
key pair first. `DEPLOY_HOST` and `DEPLOY_KNOWN_HOSTS` need the container, so set
them after it exists. A tag only publishes a release, and nothing reaches the host
until you run `deploy.yml`, so deploy the first release only after the host is
registered.

## 1. GitHub

1. Create the `prod` environment (Settings > Environments) with no required
   reviewers. The repository is to be private, and on GitHub Pro an
   environment's reviewers are not enforced there, so starting `deploy.yml` is
   your approval. If a reviewer is still set while the repository is public, a
   deploy you start waits for that approval as well. Limit the environment's
   deployment branches and tags to `main` only. Every deploy and rollback is a
   run from `main`, and a `v*` tag rule must not be added, because a tag can
   carry its own workflow to the deploy key. Anyone or any app that can start a
   workflow in this repository can deploy a published release, and anyone who
   can change `main` can change what a deploy does, so no other person or app
   should have Actions write access.
2. Do not make a `staging` environment. If one exists, delete it.
3. Make the deploy key pair, as `ninja-actions`' README shows. Keep the `.pub`
   line for section 3 below.

   ```sh
   ssh-keygen -t ed25519 -N '' -C ci-ninja-admin-hub-prod -f <PATH>
   gh secret set DEPLOY_SSH_KEY --env prod --repo <OWNER>/ninja-admin < <PATH>
   ```

   Delete both files once the public line is used.
4. Set `DEPLOY_HOST` and `DEPLOY_KNOWN_HOSTS` as variables of the `prod`
   environment after section 3 below prints their values. Give the container a fixed
   LAN address (`--ip`, or a DHCP reservation), because `DEPLOY_HOST` names it.
   Its value shows in the logs of a public repository, so it must be a private
   LAN address or the tailnet name, never a public address.
5. Register the self-hosted runner with `ninja-actions`' `infra/runner-add.sh
   ninja-admin` (see its README). It takes `release.yml`'s `release` job and
   every job of `deploy.yml` (labels `self-hosted`, `linux`, `proxmox`).
   `check` in `ci.yml` and `build` in `release.yml` run on GitHub's hosted
   `ubuntu-24.04` runner for every event.
6. Under Settings > Actions > General, require approval for pull requests from
   outside collaborators (fork pull requests). No job that a pull request starts
   uses the self-hosted runner, but a fork's pull request can change `runs-on`
   in its own copy of a workflow, so that approval is what keeps a stranger's
   code off the runner.

## 2. Tailscale

1. In the admin console turn on MagicDNS and HTTPS certificates (DNS page). Do
   this before step 3: `tailscale serve` cannot publish without them. They are
   needed only without `--domain` (see "Your own domain").
2. Make an auth key: pre-approved, not reusable, tagged `tag:<HUB_TAG>`. A
   tagged machine has key expiry off. If the key has no tag, turn key expiry off
   for the machine, or the hub leaves the tailnet when its key expires.
3. ACLs, with your own names: your devices to the hub's `tcp:443`; only the hub
   (`tag:<HUB_TAG>`) to the services' admin ports and to ninja-ingest's port.

   ```json
   {"action": "accept", "src": ["<YOUR_DEVICES>"], "dst": ["tag:<HUB_TAG>:443"]}
   {"action": "accept", "src": ["tag:<HUB_TAG>"], "dst": ["<SERVICE_TAG>:<ADMIN_PORT>", "<INGEST_TAG>:<INGEST_PORT>"]}
   ```

Never use `tailscale funnel` for the hub: Serve is the tailnet only, Funnel is
the internet.

## 3. The container

Copy this repository's `deploy/` folder to the Proxmox host and, as root there,
run:

```sh
./proxmox-setup.sh --deploy-key '<THE .pub LINE>' --ip <ADDRESS>/<PREFIX>,gw=<GATEWAY>
```

Other options: `--id`, `--hostname` (default `ninja-admin`), `--storage`,
`--template-storage`, `--bridge`, `--memory` (512) and `--disk` (8); see
`--help`. With `--domain <DOMAIN>` (and `--email <EMAIL>`) it sets up nginx under
your own name instead of Tailscale Serve, and asks for a Cloudflare token (see
"Your own domain"). It asks for the Tailscale auth key at a hidden prompt. It
then creates the container, adds Tailscale's two lines for `/dev/net/tun` to
`/etc/pve/lxc/<id>.conf` (from
<https://tailscale.com/kb/1130/lxc-unprivileged>) before the first start,
installs Tailscale with its signing key pinned by fingerprint, joins the tailnet,
runs `install-hub.sh` inside, and runs `tailscale serve --bg --https=443
http://127.0.0.1:8480`. Nothing listens on the LAN except sshd, which allows the
`deploy` user only; `pct enter <id>` is still your way in.

It ends by printing the container's id, tailnet name and LAN address, and the
`DEPLOY_HOST` and `DEPLOY_KNOWN_HOSTS` values for step 1.4. If Serve could not be
set up it says so, with the exact command to run once HTTPS certificates are on.
If any step fails after the container exists, the script says which and how to
start over (`pct stop`, `pct destroy`, remove the machine in the Tailscale admin
console, make a new auth key if the old one was single-use).

The container template (`debian-12-standard`) and Tailscale's apt list and key
(`bookworm`) are pinned to Debian 12. Both must change together when Debian 13
templates become the default.

## 4. The GitHub App

Create and install the GitHub App yourself (see `docs/IMPLEMENTATION_PLAN.md`). Then:

```sh
pct push <ID> <PATH> /root/<FILE> --perms 0600
pct enter <ID>
sh /root/ninja-admin-deploy/install-hub.sh --github-app
```

It asks at hidden prompts for the client ID and the installation ID, and at a
visible prompt for the path `/root/<FILE>`, and writes the three
`NINJA_ADMIN_HUB_GITHUB_*` lines into `/etc/ninja-admin/env`. Delete the PEM in
the container and on the Proxmox host. Restart the hub afterwards: `systemctl
restart ninja-admin-hub`.

To let the panel start deploys (P2-03), also give the App **Actions: Read and
write** (GitHub > Settings > Developer settings > GitHub Apps > the hub's App >
Permissions), then accept the new permission on the installation. The hub's
everyday token stays read-only either way: for each dispatch it asks for a
separate token for one repository. Until you do, a deploy from the panel
answers "the GitHub App cannot start workflows yet". To set the
admin read token, put `NINJA_ADMIN_HUB_READ_TOKEN_SHA256` in the same file by
hand (it is a digest, not the token).

## 5. The first tag and its deploy

Make the tag locally and signed (O5), and push it:

```sh
git tag -s v<VERSION> -m v<VERSION>
git push origin v<VERSION>
```

`release.yml` runs the gate, builds and publishes the release, and deploys
nothing. Once that run is green, deploy it yourself:

```sh
gh workflow run deploy.yml --repo <OWNER>/ninja-admin --ref main -f env=prod -f version=v<VERSION>
```

Or use Actions > deploy > Run workflow with the branch `main`. (`ngf-deploy`
works once ninja-actions lists ninja-admin, which it does not yet.) ninja-deploy
then unpacks the release, points `current` at it, restarts the unit, waits for
`/readyz` to report the version and fetches `http://127.0.0.1:8480/`.

If the first deploy fails, look at `journalctl -u ninja-admin-hub -n 50` and
`systemctl status ninja-admin-hub` in the container.

- `cannot bind` means Tailscale is not up or its address changed. Compare
  `tailscale ip -4` with `admin_listen` in `/etc/ninja-admin/hub.toml`.
- Exit status 2 with a `config` message is the config or the env file.
- `status=31/SYS` is the unit's system call filter. Report it.
- If a tailnet name does not resolve inside the container, look at
  `/etc/resolv.conf`.

To try again, run `deploy.yml` by hand for the same version: the host already has
it, so it only activates it.

## 6. The first passkey

Once the hub runs, register the first passkey at `https://<HUB_NAME>.<TAILNET>.ts.net`:

```sh
code=$(head -c 20 /dev/urandom | base32); echo "$code"
printf '%s' "$code" | sha256sum
```

Put the digest (the first field) in `/etc/ninja-admin/env` as
`NINJA_ADMIN_HUB_SETUP_CODE_SHA256=<digest>` and run `systemctl restart
ninja-admin-hub`. Open the address, enter the code and register the passkey.
Then delete that line from the env file and restart again. The code is never
written to a file. Tailscale Serve, and nginx with `--domain`, pass the
browser's `Host` header through unchanged. The hub's `[auth] hosts` check relies
on that. The hub ignores `X-Forwarded-*` and `Tailscale-*` headers.

To check the config by hand from a shell:

```sh
/srv/ninja-admin-hub/current/ninja-admin-hub --check --config /etc/ninja-admin/hub.toml
```

It reports secrets as unset because only systemd reads the env file. To check
with them, use `systemd-run --pipe --wait -p User=ninja-admin -p
EnvironmentFile=/etc/ninja-admin/env <the same command>`.

## 7. Adding services

Add a `[[service]]` table to `/etc/ninja-admin/hub.toml` for each repository (the
keys are in `config/services.example.toml`), and an `[ingest]` table for the
Hosts screen. A service's `admin_url` needs its read token in the env file as
`NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_<NAME>` (the name in upper case, `-` as `_`).
Check the file with `--check` as above, then `systemctl restart ninja-admin-hub`.
The hub's own entry has `environments = ["prod"]`. `install-hub.sh` never
overwrites `hub.toml` or `env`.

## 8. Releasing a new version

Run `just setup` once first: `just bump-version` works offline and needs the
crates downloaded.

1. In a clean clone of `main`, run `just bump-version <X.Y.Z>`. It sets the
   workspace version in `Cargo.toml`, updates `Cargo.lock` to follow, and
   refuses a version that is not higher than the current one. It never commits,
   tags or pushes.
2. Commit `Cargo.toml` and `Cargo.lock` and push them to `main` (or open a pull
   request and merge it). The bump commit must be on `main` before the tag is
   made: `release.yml` compares the tag with the workspace version at the tagged
   commit.
3. Make the signed tag and push it:

   ```sh
   git tag -s v<X.Y.Z> -m v<X.Y.Z>
   git push origin v<X.Y.Z>
   ```

4. Wait for `release.yml` to go green.
5. Deploy it by hand, as in section 5:

   ```sh
   gh workflow run deploy.yml --repo <OWNER>/ninja-admin --ref main -f env=prod -f version=v<X.Y.Z>
   ```

6. Check that `/readyz` reports the new version: `curl -s
   http://127.0.0.1:8480/readyz` in the container, or
   `https://<DOMAIN>/readyz` from a tailnet device.

A release that adds a database migration cannot be rolled back by
ninja-deploy to a release before it: the older binary refuses the newer schema.
Before deploying such a release (P2-03 adds migration 5, the `dispatches`
table), copy the database on the host: `cp -p /var/lib/ninja-admin/hub.sqlite3*
/root/`.

## 9. Rollback

A rollback is the same command as in section 5 with an older version (or
Actions > deploy > Run workflow, with `env` prod and that version). The release
is still on the host if it is one of the last five, so it only activates it.
ninja-deploy also rolls back on its own when a new release fails its health
check.

## Discord lines

The hub can post one line to a Discord channel when a deploy you started from
the panel goes live, fails or rolls back. It is optional: with no webhook the
hub makes no lines.

1. In Discord, open the server's settings, then Integrations > Webhooks > New
   webhook. Pick a text channel, name the webhook, and use "Copy Webhook URL".
   The URL looks like `https://discord.com/api/webhooks/<WEBHOOK_ID>/<WEBHOOK_TOKEN>`.
2. Add one line to `/etc/ninja-admin/env` with an editor, as root, so that the
   URL stays out of the shell history (do not use `echo`):

   ```text
   NINJA_ADMIN_HUB_DISCORD_WEBHOOK_URL=<the webhook URL>
   ```

3. Restart the hub: `systemctl restart ninja-admin-hub`. This release adds
   database migration 6, so copy `/var/lib/ninja-admin/hub.sqlite3*` before the
   first deploy of it.
4. Check that the hub reads it. `--check` never prints the URL:

   ```sh
   systemd-run --pipe --wait -p User=ninja-admin -p EnvironmentFile=/etc/ninja-admin/env \
     /srv/ninja-admin-hub/current/ninja-admin-hub --check --config /etc/ninja-admin/hub.toml
   ```

   The line holds `Discord webhook set`. A value that is not a Discord
   webhook URL stops the hub at start and the error names the variable only.
5. To test, deploy a service to staging from the Release and deploy page. One line
   appears in the channel when the run goes live, and only one.
   `journalctl -u ninja-admin-hub -n 50` shows "Discord lines are on" and no
   URL.

A line is sent at least once: if the hub stops at the wrong moment, the same
line can appear twice. A line that Discord does not accept is tried again for
about 90 minutes and then given up; a line older than 2 hours is never sent. If
Discord answers 401, 403 or 404, the webhook was deleted or is wrong: no more
lines are sent until you fix the URL and restart the hub.

Anyone who has the URL can post to the channel. If it leaks, delete the webhook
in Discord and make a new one.

## Cloudflare summaries

The hub can read the size, the requests and the egress of your R2 buckets from
Cloudflare's analytics, and the requests, bytes and status classes of the zones
you choose, once every 5 minutes, and keep hourly and daily summaries. It is
optional: without the token and the account id the hub runs as before, and
without a `zones` list it does not read zones. The Storage and Traffic screens
show what it reads. The names and the interval here are proposed, not agreed.

**The order matters.** The env line can go in at any time. The `[cloudflare]`
table, and now its `zones` list, go into `/etc/ninja-admin/hub.toml` only after
the release that knows them is live: an older hub refuses an unknown table or
key and would not restart. Then run `--check` against the new binary, and then
restart.

1. Make the token. In Cloudflare open My Profile > API Tokens (or, for an
   account token, Manage Account > Account API tokens), choose Create Token,
   then Custom token. Give it the permission Account, Account Analytics, Read.
   For zone summaries add Zone, Analytics, Read, for the zones you want or for
   all zones of the account. If you made the token earlier, edit it: its value
   does not change. Limit it to your one account and add no other permission. A
   token with an end date stops the collector on that date. Leave the client
   address filter empty unless the hub's outgoing address is fixed. Copy the
   token once, when it is shown.
2. Add one line to `/etc/ninja-admin/env` with an editor, as root, so that the
   token stays out of the shell history (do not use `echo`). This can be done
   before the release is live:

   ```text
   NINJA_ADMIN_HUB_CLOUDFLARE_TOKEN=<the token>
   ```

3. Copy `/var/lib/ninja-admin/hub.sqlite3*` before you deploy the release that
   adds the zone summaries: it adds database migration 8, which only goes
   forward. Deploy it, and wait until it is live.
4. Only now add the account id to `/etc/ninja-admin/hub.toml`, and for zone
   summaries the zone ids. The account id is 32 lower-case hex characters,
   shown in the Cloudflare dashboard. Each zone id is "Zone ID" in the right
   column of the zone's Overview page, also 32 lower-case hex characters; list
   up to 10, with no repeats. None is a secret, and the token never goes in this
   file:

   ```toml
   [cloudflare]
   account_id = "<ACCOUNT_ID>"
   zones = ["<ZONE_ID>", "<ZONE_ID>"]
   ```

   A zone can also have a name, which the Traffic screen shows in place of the
   start of its id. Write its entry as a table; both forms may be mixed, and a
   name is a lower-case DNS name, used once:

   ```toml
   zones = [{ id = "<ZONE_ID>", name = "example.com" }, "<ZONE_ID>"]
   ```

   A hub older than this form refuses it and does not start. So add the names
   only after the release that knows them is live, and take them out of the file
   before you roll back to an older one. The names show about 5 minutes after a
   restart, at the next good read.

5. Check that the new hub reads all of it. `--check` never prints the token or
   an id or a name:

   ```sh
   systemd-run --pipe --wait -p User=ninja-admin -p EnvironmentFile=/etc/ninja-admin/env \
     /srv/ninja-admin-hub/current/ninja-admin-hub --check --config /etc/ninja-admin/hub.toml
   ```

   The line holds `Cloudflare token set; Cloudflare account set; Cloudflare
   zones 2` (the number of zones in the list, 0 when there is none). A token
   that is not 1 to 4096 visible characters, an id that is not 32 lower-case hex
   characters, more than 10 zones, a repeated zone, a name that is not a
   lower-case DNS name, a repeated name or an unknown key in a zone's table stops
   the hub at start and the error names the variable or key only.
6. Restart the hub: `systemctl restart ninja-admin-hub`.
7. Check the journal: `journalctl -u ninja-admin-hub -n 80 --no-pager`. You
   should see "the Cloudflare collector runs", "the Cloudflare request collector
   reads zones" with the number of zones, lines about catching up on the last 24
   hours (the first start reads one hour at a time, every 5 minutes), and, after
   the first good reads, "read Cloudflare's R2 analytics" with the number of
   buckets and "read Cloudflare's zone analytics" with the number of zones. A
   line "cannot read Cloudflare's zone analytics; keeping the last values" with
   the kind `refused` usually means the token lacks Zone, Analytics, Read for
   that zone, or has ended; the R2 reads go on. The journal never holds the
   token, an id or a name.

The values are one to two hours old: the hub reads the newest whole UTC hour.
Cloudflare leaves out transfers under 100 KiB from the R2 egress, so egress is a
lower bound. A zone you add later is read from the hour the hub is at; the hours
before are not filled in.

## Releases from the panel

The hub can make a release tag itself (P3-03): it signs the tag with its own
signing-only SSH key and creates it through GitHub. It cannot push code. The
page that uses this is the Release and deploy page in the panel; these steps get the hub
ready for it. Do them in this order.

1. Deploy the version that has this change, as `docs/DEPLOY.md` section 8 and
   the redeploy steps say. Copy the database first
   (`/var/lib/ninja-admin/hub.sqlite3*`): this version adds a table. An older
   hub refuses the config keys below, so add them only after this step, and
   remove them before you roll back to an older version.
2. Make the key, on the hub's host, as root. It has no passphrase and signs only:

   ```sh
   ssh-keygen -t ed25519 -N '' -C ninja-admin-hub-signing -f <PATH>
   ```

   On GitHub open Settings > SSH and GPG keys > New SSH key, paste
   `<PATH>.pub` and choose the key type **Signing Key**. Never add it as an
   authentication key. Compare the fingerprint GitHub shows with the one
   `ninja-admin-hub --check` prints later.
3. Put the private key in the environment file and remove the key file:

   ```sh
   printf 'NINJA_ADMIN_HUB_RELEASE_SIGNING_KEY_B64=%s\n' "$(base64 -w0 <PATH>)" >> /etc/ninja-admin/env
   shred -u <PATH> <PATH>.pub
   ```

   The file stays `root`-owned and unreadable by others, like the other
   secrets in it.
4. In the GitHub App's settings give **Contents: Read and write**, then accept
   the new permission on the installation. Until you do, the hub answers "the
   GitHub App cannot create tags yet" and makes no tag. The hub still asks
   for a token for one repository and for one step only, and never keeps it.
5. Add the tagger to `/etc/ninja-admin/hub.toml`, and a `release` table to each
   service, then restart the hub:

   ```toml
   [release_signing]
   tagger_name = "ninja-admin-hub"
   tagger_email = "<YOUR_GITHUB_VERIFIED_EMAIL>"
   ```

   `tagger_email` must be an email that GitHub shows as verified on the account
   that holds the signing key: otherwise GitHub does not mark the tag Verified
   and the hub refuses to make it. It is written into the tag, so it is public
   in a public repository. The name can say it is the hub. The name may hold
   letters, digits, spaces, `.`, `_` and `-` only.

The release table of each service says which checks must be green and where the
version lives. The hub refuses a release whose version file does not hold the
version of the tag:

| Service | `release` table |
| --- | --- |
| `ninja-admin` | `release = { required_checks = ["check"] }` (the default `Cargo.toml`, `cargo` fits) |
| `riot-proxy` | `release = { required_checks = ["<CI_CHECK_NAME>"] }` (read the name from the commit's checks page; the default `Cargo.toml`, `cargo` fits) |
| `ninjagoldfinch-lol` | `release = { version_file = { path = "package.json", kind = "npm" } }` (its root `package.json` holds the version; it has no release workflow, so no GitHub release appears and notes stay pending until they are given up after 24 hours) |
| `kage-api` | `release = { required_checks = ["check"], version_file = { path = "pyproject.toml", kind = "pyproject" } }` (a Python service: its version is `version` in the `[project]` table of `pyproject.toml`, and its CI gate is the job `check`. Its own build reads the version line by line, so the line must stay in the plain form `version = "X.Y.Z"` directly under `[project]`. `uv.lock` is not read here, but main's `check` fails when `uv.lock` does not match) |
| `kage-recorder` | `release = { required_checks = ["Version", "Test (windows-latest)", "Third-party notices", "Build (windows-latest)", "Build (windows-latest, devtools)"], version_file = { path = "package.json", kind = "npm" }, workflow = "ci.yml", prerelease = { workflow = "ci.yml", input = "publish_release" } }` (these are the check runs that its CI starts on a push to main; `workflow` is the workflow that a push of a stable tag runs, because its tag build is in `ci.yml` and it has no `release.yml`; `prerelease` is the manual run of `ci.yml` with `publish_release` true, which makes an alpha) |

Check the result with `ninja-admin-hub --check`: it prints `release signing key
set (SHA256:...)` and `release tagger set`, never the name or the email.
Without the key and the table every release answers `signing_not_set`.

Following a release (P3-04). After the tag is made the panel follows the
release workflow to the published files, then the staging deploy and its smoke
test, and offers "Deploy to production" only when production can be deployed.
The `release` table's `workflow` names the workflow that a push of a stable tag
runs: a bare `*.yml` or `*.yaml` file name, `release.yml` when it is not
written. Only `kage-recorder` needs it, with `workflow = "ci.yml"`, because its
tag build is in `ci.yml`. The same file may also be its alpha workflow. See
"Following a release (P3-04)" in `docs/ARCHITECTURE.md`.

Owner step for `kage-recorder`: on CT 106, in `/etc/ninja-admin/hub.toml`,
add `workflow = "ci.yml"` inside its existing `release = { ... }` table, run
the check:

```bash
(set -a; . /etc/ninja-admin/env; set +a; runuser -u ninja-admin -- /srv/ninja-admin-hub/current/ninja-admin-hub --check --config /etc/ninja-admin/hub.toml)
```

then restart the hub with `systemctl restart ninja-admin-hub`. Without it the page looks for
`release.yml` in `kage-recorder` and shows the build as "not started yet".

Alpha builds. A service opts in with `prerelease = { workflow = "ci.yml",
input = "publish_release" }` in its `release` table: a bare workflow file name
(not the deploy workflow) and the plain name of a boolean input. Without it the
hub offers no alpha. The hub never makes a pre-release tag: it runs that
workflow on the default branch with the input set to true, using a token made
for that one dispatch (one repository, Actions write; the GitHub App already
has Actions read and write from P2), and follows the run. The workflow names the
alpha and makes its tag and release. The hub can start an alpha and follow it
now (`POST /api/releases/prerelease`). The "Publish alpha" button is on the
Release and deploy page, in the service's release panel, in its own Alpha build section,
apart from the stable release; it does not
need the release signing key, only the `prerelease` key above. This version
adds a table (migration 10): copy the database first, as step 1 says. An older
hub refuses the `prerelease` key, so remove it before you roll back.

Limits of alphas, said plainly:

- GitHub runs the branch, not a commit. If main moves between the hub's read and
  the dispatch, CI builds the newer commit; the hub reads the run's commit and
  says so.
- A manual run adds its check runs to the commit. While an alpha run is going,
  the commit's checks are pending, so a stable release of it is refused until
  the run ends. After a failed alpha run the commit's checks are failed: a
  stable release and another alpha of that commit are refused until that run's
  failed jobs are re-run green on GitHub, or main moves. The hub cannot re-run
  jobs.
- Publishing a commit that already has its alpha builds it again and replaces
  that alpha's files. `kage-recorder`'s own tool refuses this; its CI allows it,
  and so does the hub.
- Releasing stable X.Y.Z leaves alphas refused (`already_released`) until the
  version file declares the next version.
- Not proved against GitHub yet: the text and status of GitHub's answer when a
  ruleset refuses a tag; that `kage-recorder`'s `release` environment accepts
  the App's dispatch (if it asks for a reviewer the run waits, and the hub shows
  `waiting`); and that a boolean input takes the string "true" from an App
  token as it does from the `gh` tool.

Version bump pull requests. The hub can open the pull request that bumps the
version itself (`POST /api/releases/bump`, P3-05); merging stays yours, on
GitHub. Never POST this route by hand: it opens a real pull request. It uses
the GitHub App with a token made for that one job (one repository, Contents
write and Pull requests write), which it drops at the end. The Prepare next
version button for it is in the service's Release panel on the Release and
deploy page.

1. In the GitHub App's settings give **Pull requests: Read and write** (Sam set
   this on 2026-12-17). Accept a pending permission request on the installation
   if GitHub shows one. Until then the hub answers `app_cannot_bump` ("the
   GitHub App cannot write contents and pull requests yet") and makes nothing.
2. This version adds a table (migration 11). Copy the database first:
   `systemctl stop ninja-admin-hub && cp -a /var/lib/ninja-admin/hub.sqlite3* /root/ && systemctl start ninja-admin-hub`,
   then deploy.
3. After the deploy add the `bump_files` key inside the service's existing
   `release` table in `/etc/ninja-admin/hub.toml` (not a second `release =`
   line), and restart the hub. An older hub refuses the key, so remove it
   before you roll back:

   - `ninja-admin`: `release = { required_checks = ["check"], bump_files = [{ path = "Cargo.lock", kind = "cargo-lock" }] }`
   - `kage-api`: `release = { required_checks = ["check"], version_file = { path = "pyproject.toml", kind = "pyproject" }, bump_files = [{ path = "uv.lock", kind = "uv-lock" }, { path = "openapi.json", kind = "openapi" }] }`
   - `kage-recorder`: none (only its version file changes).

Things to know about bumps:

- The checks the panel will show for a bump pull request are all the checks on
  its head commit; the service's `required_checks` are not used for it.
- A branch left after a failure (`branch_left`) is deleted by hand on GitHub.
  The hub never deletes, updates or merges anything. While it exists the next
  bump of that version answers `branch_exists`.
- The default branch may move after the hub read it. The pull request is then
  behind; update or rebase it on GitHub.
- The mode of a changed file becomes 100644.
- Not proved until the first bump: that GitHub marks the hub's commit Verified
  in a SHA-256 repository. If it does not, the hub stops with
  `commit_not_verified` and makes no branch.

Things to know. The panel makes stable versions, and (with the `prerelease`
config key above, not the signing key) asks for alphas. `kage-recorder`'s stable
release is the panel's signed tag: its CI publishes a release when a pushed
`vX.Y.Z` tag equals the version in `package.json`. The panel ignores its alpha
tags when it finds the latest stable. `kage-recorder` has a tag ruleset named
`release tags` that lets only repository admins create a stable `v*` tag. Before
its first release from the panel, add the hub's GitHub App to that ruleset's
bypass list (repository Settings, Rules, Rulesets). Until then GitHub refuses
the tag and no release is made; the panel says "GitHub refused the tag: a
ruleset blocks it" (the answer is `ref_refused` with `reason: "ruleset"`). This
has not been tried yet. A tag made with an App token does start the release
workflow. For any other repository, if you add a tag ruleset later, it must let
the App create `v*` tags. A ruleset on the default branches and on `v*` tags is
also the way to narrow what a contents-write token could do.

## Your own domain

By default the hub is reached at `https://<HUB_NAME>.<TAILNET>.ts.net` through
Tailscale Serve. With `--domain <DOMAIN>` it is reached at a name of your own on
the same tailnet address, and still only from the tailnet. A DNS A record
(`<DOMAIN> A <TAILNET_IP>`, DNS only, not proxied) points at the container's
tailnet address; nginx in the container ends TLS on that address with a Let's
Encrypt certificate that certbot gets through Cloudflare's DNS challenge, and
proxies to the hub on `127.0.0.1:8480`. Nothing listens on port 80 or on any
other address, and Tailscale Serve is reset. The packages are Debian's `nginx`,
`certbot` and `python3-certbot-dns-cloudflare`.

What you need first:

- A Cloudflare API token: the template "Edit zone DNS", limited to the one zone
  `<ZONE>` that holds `<DOMAIN>`. It can change every DNS record of that zone,
  which is also enough to get a certificate for any name in it. It is kept in
  `/root/.secrets/cloudflare.ini` (root only, mode 0600) in the container and is
  never shown or logged. Revoke it in Cloudflare if the container is retired or
  you doubt it.
- The DNS record `<DOMAIN> A <TAILNET_IP>`, DNS only. The script prints the
  address (`tailscale ip -4` in the container). A router's DNS rebinding
  protection can hide an answer that is a private address: if the name does not
  resolve at home, allow it there or use a resolver without that protection.
- The ACL to `tcp:443` of section 2 is unchanged. HTTPS certificates in the
  tailnet are needed only without `--domain`.

**A new container.** Add `--domain <DOMAIN>` (and `--email <EMAIL>`, the Let's
Encrypt account's contact address; Let's Encrypt no longer sends expiry notices,
so it brings none) to `proxmox-setup.sh`. It then asks for the Cloudflare token
at a second hidden prompt, sets up nginx and the certificate inside the
container, never runs `tailscale serve`, and prints the DNS record to create. If
the certificate step fails it prints the summary, says that the certificate and
nginx are NOT set up, and gives the two commands to finish.

**A running hub.** `install-hub.sh` never edits an existing `hub.toml`, so move
it by hand, in this order. In the container (`pct enter <ID>`):

1. Make the DNS record and the token above.
2. Back up the config: `cp -p /etc/ninja-admin/hub.toml /etc/ninja-admin/hub.toml.bak`
3. Run `sh /root/ninja-admin-deploy/install-hub.sh --domain <DOMAIN> [--email <EMAIL>]`.
   It sets up nginx, certbot and the renewal hook, asks for the token, and
   resets Tailscale Serve. The old `<HUB_NAME>.<TAILNET>.ts.net` address stops
   working when this succeeds. It changes nothing else and never touches
   `hub.toml`; it prints the lines to edit.
4. Edit the three lines under `[auth]` in `/etc/ninja-admin/hub.toml`:

   ```toml
   rp_id = "<DOMAIN>"
   origin = "https://<DOMAIN>"
   hosts = ["<DOMAIN>"]
   ```

5. Check it: `/srv/ninja-admin-hub/current/ninja-admin-hub --check --config /etc/ninja-admin/hub.toml`
6. A passkey is bound to its name, and a setup code registers only while there
   are no passkeys. Stop the hub and forget them, as the hub's own user so that
   the database files keep their owner:

   ```sh
   systemctl stop ninja-admin-hub
   runuser -u ninja-admin -- /srv/ninja-admin-hub/current/ninja-admin-hub --forget-passkeys --config /etc/ninja-admin/hub.toml
   ```

7. Make a fresh setup code as in section 6 (replace an old
   `NINJA_ADMIN_HUB_SETUP_CODE_SHA256` line if one is left), then
   `systemctl start ninja-admin-hub` and check `curl -s http://127.0.0.1:8480/readyz`.
   The hub answers on the new name only after the `[auth]` edit and this start.
8. Register the passkey at `https://<DOMAIN>`. Then delete the setup code line
   from the env file, run `systemctl restart ninja-admin-hub`, and delete the old
   passkey from your password manager.

**If certbot fails,** Tailscale Serve and the hub's nginx site are unchanged
(the packages, the sysctl and the hook are already in place), and the same
command can be run again. Check that the token is for this zone and may edit
DNS. A DNSSEC error means the zone's DS record at the registrar does not match
the DNS host's key; fix that there first. Let's Encrypt limits failed attempts
per hour, so fix the cause before you try again.

**Renewal.** certbot's timer renews the certificate, and the hook
`/etc/letsencrypt/renewal-hooks/deploy/reload-nginx` reloads nginx. Check with
`systemctl list-timers certbot.timer` and `certbot renew --dry-run`.

**Unchanged.** The health check, the deploy smoke and the admin listener use
`127.0.0.1:8480` and the tailnet IP, so they work as before. `install-hub.sh
--domain` writes the nginx site again on every run, so keep no hand edits in it.

**To undo.** Restore the backup (`cp -p /etc/ninja-admin/hub.toml.bak
/etc/ninja-admin/hub.toml`), stop the hub and run the `--forget-passkeys` command
again, remove the nginx site (`rm /etc/nginx/sites-enabled/ninja-admin
/etc/nginx/sites-available/ninja-admin`) and run `systemctl disable --now nginx`,
then `tailscale serve --bg --https=443 http://127.0.0.1:8480`, make a setup code
and register again as in section 6. Optionally run `certbot delete --cert-name
<DOMAIN>`, remove `/root/.secrets/cloudflare.ini`, revoke the token in Cloudflare
and delete the DNS record.

## Known limits

- With no staging, the deploy board's "behind" mark (which needs
  `staging/smoke`) never shows for ninja-admin itself.
- P2-02: a service with no staging, such as the hub, needs only a fresh step-up
  for prod.
- The first deploy has no earlier release to roll back to: if it fails,
  ninja-deploy says "no previous release to roll back to", exits 1 and leaves
  `current` on the failed release. Fix the cause and deploy the same version
  again.
- A tag made on a commit older than this change, or a re-run of a release run
  from before it, still uses the old workflow, which tried to deploy. With the
  environment limited to `main`, GitHub refuses that job.
- Run on the owner's box on 2026-12-15: `proxmox-setup.sh` (after its umask
  fix), the first deploy of v0.1.0, and nginx and the `ip_nonlocal_bind` sysctl
  inside the unprivileged container. That is not a claim that
  `install-hub.sh --domain` itself has been run end to end on a real box.
- Run once by hand: certbot and its Cloudflare plugin.
- Not run: the output of `tailscale serve status --json` when it is empty, and
  `pct exec` handing back the inner exit status (which `proxmox-setup.sh
  --domain` relies on to tell an unfinished domain setup, status 3, from other
  failures).
