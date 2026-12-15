# Deploying the hub

This is the owner's runbook for the hub's host. It is written for one
unprivileged Debian container on your Proxmox box, reachable over the tailnet
only (O2). There is one container, which is `prod`. There is no staging host.
Nothing here names a real host, address, tailnet or account: replace every
`<PLACEHOLDER>`.

The scripts were written from the documentation of Proxmox, Tailscale and
`ninja-actions` and have not been run end to end. Your first run following this
page is the real check. The unit's sandbox has not yet run the hub either: the
first deploy is the first time.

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
   ninja-admin` (see its README).
6. Under Settings > Actions > General, require approval for pull requests from
   outside collaborators (fork pull requests).

## 2. Tailscale

1. In the admin console turn on MagicDNS and HTTPS certificates (DNS page). Do
   this before step 3: `tailscale serve` cannot publish without them.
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
`--help`. It asks for the Tailscale auth key at a hidden prompt. It then creates
the container, adds Tailscale's two lines for `/dev/net/tun` to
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

## 4. The GitHub App

Create and install the GitHub App yourself (see `docs/IMPLEMENTATION_PLAN.md`). Then:

```sh
pct push <ID> <PATH> /root/<FILE> --perms 0600
pct enter <ID>
sh /root/ninja-admin-deploy/install-hub.sh --github-app
```

It asks at hidden prompts for the client ID, the installation ID and the path
`/root/<FILE>`, and writes the three `NINJA_ADMIN_HUB_GITHUB_*` lines into
`/etc/ninja-admin/env`. Delete the PEM in the container and on the Proxmox host.
Restart the hub afterwards: `systemctl restart ninja-admin-hub`. To set the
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
then unpacks the release, points `current` at
it, restarts the unit, waits for `/readyz` to report the version and fetches
`http://127.0.0.1:8480/`.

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
written to a file. Tailscale Serve passes the browser's `Host` header through
unchanged, which the hub's `[auth] hosts` check relies on; the hub ignores
`X-Forwarded-*` and `Tailscale-*` headers.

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

## 8. Rollback

A rollback is the same command as in section 5 with an older version
(or Actions > deploy > Run workflow, with `env` prod and that version). The release is still on the host if it is one of the
last five, so it only activates it. ninja-deploy also rolls back on its own when
a new release fails its health check.

## Known limits

- With no staging, the deploy board's "behind" mark (which needs
  `staging/smoke`) never shows for ninja-admin itself.
- P2-02's prod rule would make each new hub version a break-glass deploy, and
  needs a decision for the hub when P2-02 is planned.
- The first deploy has no earlier release to roll back to: if it fails,
  ninja-deploy says "no previous release to roll back to", exits 1 and leaves
  `current` on the failed release. Fix the cause and deploy the same version
  again.
- A tag made on a commit older than this change, or a re-run of a release run
  from before it, still uses the old workflow, which tried to deploy. With the
  environment limited to `main`, GitHub refuses that job.
- Not run end to end: `pct`, `pveam`, apt, Tailscale, systemd, sshd and
  `ninja-actions`' host scripts were read but not run.
