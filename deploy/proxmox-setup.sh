#!/bin/sh
# Creates the hub's unprivileged Debian LXC container on a Proxmox host, joins
# it to your tailnet, installs the hub's user, config and unit inside it, and
# publishes it over HTTPS with Tailscale Serve, or with --domain through nginx
# under your own name. Run it once, as root, on the Proxmox host, from a copy of
# the repository's deploy/ folder.
#
# Usage:
#   ./proxmox-setup.sh --deploy-key '<ssh public key line>' [options]
#   ./proxmox-setup.sh --deploy-key '<ssh public key line>' --domain <name> [--email <address>] [options]
#
# Options:
#   --deploy-key <line>   the public half of the deploy key (required): one line
#                         such as 'ssh-ed25519 AAAA... ci-ninja-admin-hub-prod'
#   --id <ctid>           container id (default: next free id)
#   --hostname <name>     container and Tailscale host name, one DNS label
#                         (default: ninja-admin)
#   --storage <name>      storage for the root disk (default: local-lvm)
#   --template-storage <name>  storage for the Debian template (default: local)
#   --bridge <name>       network bridge (default: vmbr0)
#   --ip <cidr>,gw=<ip>   static address, for example 192.168.1.50/24,gw=192.168.1.1
#                         (default: dhcp). The deploy host name in GitHub names
#                         this address, so give it a fixed one
#   --domain <name>       use your own name instead of Tailscale Serve: a lower-case
#                         DNS name of at least two labels, not under ts.net. nginx
#                         in the container ends TLS on the tailnet address with a
#                         Let's Encrypt certificate (certbot, Cloudflare DNS
#                         challenge). Asks at a second hidden prompt for a
#                         Cloudflare API token, and prints the DNS record to
#                         create (an A record, DNS only) at the end
#   --email <address>     the contact address of the Let's Encrypt account (only
#                         with --domain)
#   --memory <MiB>        memory limit (default: 512)
#   --disk <GiB>          root disk size (default: 8)
#   -h, --help            show this text
#
# The Tailscale auth key, and with --domain the Cloudflare token, are typed at
# hidden prompts and reach the container through root-only files that are
# removed straight after; they are never on a command line or in the output.
# The single-quoted blocks below are scripts that run inside the container.

# shellcheck disable=SC2016
set -eu
# pct create (rootfs unpack) and the scripts run through pct exec need the normal umask.
umask 022

# The signing key of Tailscale's package repository. The download is refused
# unless it has exactly this fingerprint.
TAILSCALE_KEY_FPR=2596A99EAAB33821893C0A79458CA832957F5868

here=$(cd "$(dirname "$0")" && pwd)
err() { printf 'proxmox-setup.sh: %s\n' "$*" >&2; }
usage_err() { err "$* (try --help)"; exit 2; }
die() { err "$*"; exit 1; }

# One clean-up for every exit path, set once and never reset. It turns echo
# back on, removes the key file here, the throwaway files, and (best effort) the
# key file in the container, and says what to do if a step failed.
keyfile='' cffile='' echo_off=no ctid='' created=no pushed=no finished=no step='checking the options'
cleanup() {
    rc=$?
    if [ "$echo_off" = yes ]; then
        stty echo < /dev/tty 2> /dev/null || true
    fi
    if [ -n "$keyfile" ]; then
        rm -f "$keyfile"
    fi
    if [ -n "$cffile" ]; then
        rm -f "$cffile"
    fi
    if [ "$pushed" = yes ]; then
        pct exec "$ctid" -- rm -f /root/.ninja-admin-ts-key < /dev/null > /dev/null 2>&1 || true
    fi
    if [ "$rc" -ne 0 ] && [ "$created" = yes ] && [ "$finished" = no ]; then
        {
            echo
            echo "proxmox-setup.sh failed while: $step"
            echo "Container $ctid exists, and this script cannot be run again for that id."
            echo "To start over:"
            echo "  pct stop $ctid"
            echo "  pct destroy $ctid"
            echo "  remove the machine in the Tailscale admin console, and make a new auth key"
            echo "  if the old one was single-use"
        } >&2
    fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

deploy_key='' hostname=ninja-admin storage=local-lvm tstorage=local bridge=vmbr0
ip=dhcp memory=512 disk=8 domain='' domain_given=no email='' email_given=no
need_value() { [ "$1" -ge 2 ] || usage_err "$2 needs a value"; }
while [ $# -gt 0 ]; do
    case $1 in
        --deploy-key) need_value $# "$1"; shift; deploy_key=$1 ;;
        --id) need_value $# "$1"; shift; ctid=$1 ;;
        --hostname) need_value $# "$1"; shift; hostname=$1 ;;
        --storage) need_value $# "$1"; shift; storage=$1 ;;
        --template-storage) need_value $# "$1"; shift; tstorage=$1 ;;
        --bridge) need_value $# "$1"; shift; bridge=$1 ;;
        --ip) need_value $# "$1"; shift; ip=$1 ;;
        --memory) need_value $# "$1"; shift; memory=$1 ;;
        --disk) need_value $# "$1"; shift; disk=$1 ;;
        --domain) need_value $# "$1"; shift; domain=$1 domain_given=yes ;;
        --email) need_value $# "$1"; shift; email=$1 email_given=yes ;;
        -h | --help)
            awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
            exit 0
            ;;
        *) usage_err "unknown option $1" ;;
    esac
    shift
done

# ---- everything is checked before anything is touched ------------------------
case $hostname in
    '' | *[!a-z0-9-]* | -* | *-) usage_err "--hostname must be one lower-case DNS label (a-z, 0-9, -)" ;;
esac
[ "${#hostname}" -le 63 ] || usage_err "--hostname is longer than 63 characters"
case $ctid in
    *[!0-9]*) usage_err "--id is digits only" ;;
esac
for v in "$memory" "$disk"; do
    case $v in
        '' | *[!0-9]*) usage_err "--memory and --disk are whole numbers" ;;
    esac
done
for v in "$storage" "$tstorage" "$bridge"; do
    case $v in
        '' | *[!A-Za-z0-9._-]*) usage_err "storage and bridge names use letters, digits, '.', '_' and '-'" ;;
    esac
done
if [ "$ip" != dhcp ]; then
    printf '%s' "$ip" | grep -Eqx '[0-9.]+/[0-9]+(,gw=[0-9.]+)?' \
        || usage_err "--ip is dhcp or <address>/<prefix>[,gw=<address>]"
fi
[ -n "$deploy_key" ] || usage_err "--deploy-key '<ssh public key line>' is required"
case $deploy_key in
    *'
'*) usage_err "--deploy-key must be one line" ;;
esac
printf '%s' "$deploy_key" | grep -Eqx '(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)|sk-ssh-ed25519@openssh.com) [A-Za-z0-9+/]+=* ?[A-Za-z0-9@._+-]*' \
    || usage_err "--deploy-key must be one public key line, for example 'ssh-ed25519 AAAA... ci-ninja-admin-hub-prod'"

# A lower-case DNS name: at least two labels, each 1 to 63 characters of a-z,
# 0-9 and '-' that does not start or end with '-', at most 253 characters in
# all, a last label that is not all digits (no IP address), and not under ts.net.
check_domain() {
    d=$1
    case $d in
        '' | *[!a-z0-9.-]* | .* | *. | *..*) return 1 ;;
        ts.net | *.ts.net) return 1 ;;
        *.*) ;;
        *) return 1 ;;
    esac
    [ "${#d}" -le 253 ] || return 1
    oldifs=$IFS
    IFS=.
    # shellcheck disable=SC2086
    set -- $d
    IFS=$oldifs
    for label in "$@"; do
        case $label in
            -* | *-) return 1 ;;
        esac
        [ "${#label}" -le 63 ] || return 1
    done
    case $label in
        *[!0-9]*) return 0 ;;
    esac
    return 1
}
if [ "$domain_given" = yes ]; then
    check_domain "$domain" || usage_err "--domain must be a lower-case DNS name of at least two labels, not under ts.net (for example admin.<DOMAIN>)"
fi
if [ "$email_given" = yes ]; then
    [ "$domain_given" = yes ] || usage_err "--email only goes with --domain"
    case $email in
        '' | *[[:space:]]* | -*) usage_err "--email must be one address such as <EMAIL>, with no spaces" ;;
    esac
    printf '%s' "$email" | grep -Eqx '[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]+' \
        || usage_err "--email must be one address such as <EMAIL>"
fi

if [ "$(id -u)" -ne 0 ]; then
    die "run as root on the Proxmox host"
fi
for cmd in pct pveam pvesh; do
    command -v "$cmd" > /dev/null 2>&1 || die "$cmd not found; this runs on a Proxmox VE host"
done
for f in install-hub.sh hub.toml.template env.example ninja-admin-hub.service nginx-ninja-admin.conf.template; do
    [ -f "$here/$f" ] || die "$here/$f is missing; run this from the repository's deploy/ folder"
done
if [ -z "$ctid" ]; then
    ctid=$(pvesh get /cluster/nextid)
fi
if pct status "$ctid" > /dev/null 2>&1; then
    die "container $ctid already exists; pick another with --id"
fi

# ---- the auth key, asked for first, before anything is created ----------------
# Reads one line from the terminal without echoing it, into $secret.
prompt_secret() {
    printf '%s' "$1" > /dev/tty
    stty -echo < /dev/tty
    echo_off=yes
    IFS= read -r secret < /dev/tty || secret=
    stty echo < /dev/tty
    echo_off=no
    printf '\n' > /dev/tty
    secret=$(printf '%s' "$secret" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')
}

(: < /dev/tty) 2> /dev/null || die "this needs a terminal for the hidden auth key prompt"
echo "Make a Tailscale auth key first: Settings > Keys > Generate auth key, pre-approved and"
echo "not reusable, tagged for the hub (see docs/DEPLOY.md)."
prompt_secret "Tailscale auth key (input hidden): "
case $secret in
    *[[:space:]]*) usage_err "that does not look like a Tailscale auth key" ;;
    tskey-*) ;;
    *) usage_err "that does not look like a Tailscale auth key" ;;
esac
keyfile=$(mktemp /root/.ninja-admin-ts-key.XXXXXX)
printf '%s' "$secret" > "$keyfile"
[ "$(stat -c %a "$keyfile")" = 600 ] || die "$keyfile is not mode 0600"
secret=''

# With --domain: the Cloudflare token for certbot, in its own root-only file.
if [ "$domain_given" = yes ]; then
    echo "Make a Cloudflare API token too: the template \"Edit zone DNS\", limited to the one zone"
    echo "that holds the name (see docs/DEPLOY.md, \"Your own domain\")."
    prompt_secret "Cloudflare API token (input hidden): "
    case $secret in
        *[!A-Za-z0-9_-]*) usage_err "that does not look like a Cloudflare API token (20 to 200 letters, digits, '_' or '-')" ;;
    esac
    if [ "${#secret}" -lt 20 ] || [ "${#secret}" -gt 200 ]; then
        usage_err "that does not look like a Cloudflare API token (20 to 200 letters, digits, '_' or '-')"
    fi
    cffile=$(mktemp /root/.ninja-admin-cf.XXXXXX)
    printf 'dns_cloudflare_api_token = %s\n' "$secret" > "$cffile"
    [ "$(stat -c %a "$cffile")" = 600 ] || die "$cffile is not mode 0600"
    secret=''
fi

# in_ct runs a fixed script inside the container with stdin closed. No value
# and no secret is ever put into the script text: values are passed as
# arguments after it.
in_ct() {
    script=$1
    shift
    pct exec "$ctid" -- sh -c "$script" sh "$@" < /dev/null
}

# ---- the container -----------------------------------------------------------
step="finding the newest Debian 12 template"
echo "Finding the newest Debian 12 template..."
pveam update > /dev/null
template=$(pveam available --section system | awk '$2 ~ /^debian-12-standard_/ { print $2 }' | sort -V | tail -n 1)
[ -n "$template" ] || die "no debian-12-standard template offered by pveam"
if ! pveam list "$tstorage" | grep -q "$template"; then
    echo "Downloading $template to $tstorage..."
    pveam download "$tstorage" "$template" > /dev/null
fi

step="creating the container"
echo "Creating container $ctid ($hostname) on $storage..."
# nesting=1 lets systemd set up the mount namespaces the hardened unit asks for
# inside an unprivileged container. No root password and no SSH key are set:
# `pct enter` is the way in.
pct create "$ctid" "$tstorage:vztmpl/$template" \
    --hostname "$hostname" \
    --ostype debian \
    --unprivileged 1 \
    --features nesting=1 \
    --cores 1 \
    --memory "$memory" \
    --swap 0 \
    --rootfs "$storage:$disk" \
    --net0 "name=eth0,bridge=$bridge,ip=$ip" \
    --onboot 1 > /dev/null
created=yes

# Tailscale's own two lines for an unprivileged container (Proxmox 7 and newer,
# https://tailscale.com/kb/1130/lxc-unprivileged). They apply when the container
# starts, so they go in before the first start.
step="giving the container /dev/net/tun"
conf=/etc/pve/lxc/$ctid.conf
for line in \
    'lxc.cgroup2.devices.allow: c 10:200 rwm' \
    'lxc.mount.entry: /dev/net/tun dev/net/tun none bind,create=file'; do
    grep -qxF "$line" "$conf" || printf '%s\n' "$line" >> "$conf"
done
step="starting the container"
pct start "$ctid"

step="waiting for the container's network"
echo "Waiting for the container's network..."
tries=0
until in_ct 'getent hosts deb.debian.org > /dev/null 2>&1'; do
    tries=$((tries + 1))
    if [ "$tries" -ge 30 ]; then
        die "container $ctid has no network after 60s; check --bridge and --ip"
    fi
    sleep 2
done

# ---- Tailscale ---------------------------------------------------------------
step="installing Tailscale"
echo "Installing Tailscale from its package repository..."
in_ct '
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq curl ca-certificates gpg > /dev/null
install -d -m 0755 /usr/share/keyrings
key=/usr/share/keyrings/tailscale-archive-keyring.gpg
home=$(mktemp -d)
trap '"'"'rm -rf "$home"'"'"' EXIT
curl -fsSL --proto "=https" --tlsv1.2 -o "$key" https://pkgs.tailscale.com/stable/debian/bookworm.noarmor.gpg
colons=$(GNUPGHOME=$home gpg --show-keys --with-colons "$key")
pubs=$(printf "%s\n" "$colons" | grep -c "^pub:" || true)
fpr=$(printf "%s\n" "$colons" | awk -F: "\$1 == \"fpr\" { print \$10; exit }")
if [ "$pubs" != 1 ] || [ "$fpr" != "$1" ]; then
    rm -f "$key"
    echo "the Tailscale signing key does not have the pinned fingerprint; nothing was installed" >&2
    exit 1
fi
echo "deb [signed-by=$key] https://pkgs.tailscale.com/stable/debian bookworm main" > /etc/apt/sources.list.d/tailscale.list
apt-get update -qq
apt-get install -y -qq tailscale > /dev/null
systemctl enable --now tailscaled
' "$TAILSCALE_KEY_FPR"

step="joining the tailnet"
echo "Joining the tailnet as $hostname..."
pct push "$ctid" "$keyfile" /root/.ninja-admin-ts-key --perms 0600 --user 0 --group 0
pushed=yes
rm -f "$keyfile"
keyfile=''
if ! pct exec "$ctid" -- tailscale up --auth-key=file:/root/.ninja-admin-ts-key --hostname="$hostname" --timeout=60s < /dev/null; then
    err "tailscale up failed. Likely causes: the auth key is used up or expired, or device"
    err "approval is on in the tailnet and the key is not pre-approved."
    exit 1
fi
pct exec "$ctid" -- rm -f /root/.ninja-admin-ts-key < /dev/null
pushed=no

if [ -n "$cffile" ]; then
    step="copying the Cloudflare token"
    in_ct 'install -d -m 0700 /root/.secrets'
    pct push "$ctid" "$cffile" /root/.secrets/cloudflare.ini --perms 0600 --user 0 --group 0
    rm -f "$cffile"
    cffile=''
fi

# ---- the hub's files ---------------------------------------------------------
step="copying the deploy files"
echo "Copying the deploy files and running install-hub.sh..."
in_ct 'mkdir -p /root/ninja-admin-deploy'
pct push "$ctid" "$here/install-hub.sh" /root/ninja-admin-deploy/install-hub.sh --perms 0755
for f in hub.toml.template env.example ninja-admin-hub.service nginx-ninja-admin.conf.template; do
    pct push "$ctid" "$here/$f" "/root/ninja-admin-deploy/$f" --perms 0644
done
step="running install-hub.sh"
# The domain and the email travel as their own arguments, never inside a string.
# Status 3 from install-hub.sh means the hub is installed and only the domain
# setup (nginx, certbot) stopped: that is reported at the end.
set --
if [ "$domain_given" = yes ]; then
    set -- --domain "$domain"
    if [ "$email_given" = yes ]; then
        set -- "$@" --email "$email"
    fi
fi
install_rc=0
pct exec "$ctid" -- sh /root/ninja-admin-deploy/install-hub.sh --hostname "$hostname" --deploy-key "$deploy_key" "$@" < /dev/null || install_rc=$?
domain_unfinished=no
if [ "$install_rc" -ne 0 ]; then
    if [ "$domain_given" = yes ] && [ "$install_rc" -eq 3 ]; then
        domain_unfinished=yes
    else
        exit "$install_rc"
    fi
fi

# ---- Tailscale Serve ---------------------------------------------------------
serve_ok=yes
if [ -z "$domain" ]; then
    step="setting up Tailscale Serve"
    echo "Publishing the hub on the tailnet with Tailscale Serve..."
    pct exec "$ctid" -- timeout 60 tailscale serve --bg --https=443 http://127.0.0.1:8480 < /dev/null > /dev/null 2>&1 || serve_ok=no
    if [ "$serve_ok" = yes ]; then
        pct exec "$ctid" -- tailscale serve status --json < /dev/null 2> /dev/null | grep -q '127.0.0.1:8480' || serve_ok=no
    fi
fi

# ---- the summary -------------------------------------------------------------
step="reading the summary"
tailnet_name=$(pct exec "$ctid" -- tailscale status --json --peers=false < /dev/null 2> /dev/null \
    | sed -n 's/^ *"DNSName": *"\([^"]*\)",\{0,1\} *$/\1/p' | head -n 1)
tailnet_name=${tailnet_name%.}
lan_ip=$(pct exec "$ctid" -- ip -4 -o addr show eth0 < /dev/null 2> /dev/null | awk '{ sub(/\/.*/, "", $4); print $4; exit }')
hostkey=$(pct exec "$ctid" -- cat /etc/ssh/ssh_host_ed25519_key.pub < /dev/null 2> /dev/null | awk '{ print $1 " " $2; exit }')

tailnet_ip=''
if [ -n "$domain" ]; then
    tailnet_ip=$(pct exec "$ctid" -- tailscale ip -4 < /dev/null 2> /dev/null | head -n 1)
fi

echo
echo "Container:      $ctid"
echo "Tailnet name:   ${tailnet_name:-<not read>}"
echo "LAN address:    ${lan_ip:-<not read>}"
if [ -n "$domain" ]; then
    echo
    echo "Create a DNS record $domain A ${tailnet_ip:-<tailnet IP>}, DNS only, before opening https://$domain."
fi
echo
echo "Next steps (docs/DEPLOY.md has the detail):"
echo "  1. In the GitHub repository's prod environment, set the variables:"
echo "       DEPLOY_HOST        ${lan_ip:-<LAN address>}"
if [ -n "$hostkey" ] && [ -n "$lan_ip" ]; then
    echo "       DEPLOY_KNOWN_HOSTS $lan_ip $hostkey"
else
    echo "       DEPLOY_KNOWN_HOSTS the output of: ssh-keyscan -t ed25519 ${lan_ip:-<LAN address>}"
fi
echo "  2. Add the GitHub App: pct push $ctid <PATH> /root/<FILE> --perms 0600, then"
echo "       pct enter $ctid"
echo "       sh /root/ninja-admin-deploy/install-hub.sh --github-app"
echo "     (it asks for the client ID and the installation ID at hidden prompts, and for the"
echo "     PEM file's path), then delete the PEM file in the container and here."
echo "  3. Push the first signed v* tag, wait for release.yml, then run deploy.yml by hand"
echo "     (docs/DEPLOY.md section 5)."
echo "  4. Register the first passkey: the steps are printed by install-hub.sh and are in"
echo "     docs/DEPLOY.md."

if [ "$domain_unfinished" = yes ]; then
    {
        echo
        echo "The certificate and nginx are NOT set up. The hub itself is installed. To finish:"
        echo "  pct enter $ctid"
        if [ "$email_given" = yes ]; then
            echo "  sh /root/ninja-admin-deploy/install-hub.sh --domain $domain --email $email"
        else
            echo "  sh /root/ninja-admin-deploy/install-hub.sh --domain $domain"
        fi
        echo "(it is safe to run again, and does not ask for the Cloudflare token again)"
    } >&2
    finished=yes
    exit 1
fi
if [ -z "$domain" ] && [ "$serve_ok" = no ]; then
    {
        echo
        echo "Tailscale Serve is NOT set up. Usually HTTPS certificates are off for the tailnet:"
        echo "turn them on in the Tailscale admin console (DNS > HTTPS Certificates), then run:"
        echo "  pct exec $ctid -- tailscale serve --bg --https=443 http://127.0.0.1:8480"
        echo "and check it with: pct exec $ctid -- tailscale serve status"
    } >&2
    finished=yes
    exit 1
fi
finished=yes
echo
echo "Done."
