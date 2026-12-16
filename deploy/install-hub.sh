#!/bin/sh
# Sets up the ninja-admin hub on this host: its user, /etc/ninja-admin/hub.toml
# and env, the systemd unit, and the registration with ninja-actions' host
# scripts, so that from then on releases arrive only through deploy.yml. Run as
# root, inside the hub's container, after Tailscale is up. Safe to run again: it
# never overwrites an existing hub.toml or env file. It enables the unit but
# does not start it: there is no binary until the first deploy.
#
# Usage:
#   ./install-hub.sh --deploy-key '<ssh public key line>' [options]
#   ./install-hub.sh --github-app
#   ./install-hub.sh --domain <name> [--email <address>]
#   ./install-hub.sh --uninstall
#
# Options:
#   --hostname <name>     the machine's Tailscale host name, one DNS label
#                         (default: ninja-admin)
#   --deploy-key <line>   the public half of the deploy key: one line such as
#                         'ssh-ed25519 AAAA... ci-ninja-admin-hub-prod'. Needed
#                         for an install; the private half is the prod
#                         environment's DEPLOY_SSH_KEY secret
#   --github-app          ask at hidden prompts for the GitHub App's client ID
#                         and installation ID, and at a visible prompt for the
#                         path to its PEM key file, and write them into
#                         /etc/ninja-admin/env. On its own it changes only those
#                         three lines, and needs an installed env file. The key
#                         is base64-encoded and never kept anywhere else
#   --domain <name>       use your own name for the hub instead of Tailscale Serve:
#                         a lower-case DNS name of at least two labels, not under
#                         ts.net, with a DNS A record (DNS only) pointing at this
#                         machine's tailnet address. [auth] in a new hub.toml
#                         then names it, and nginx on the tailnet address ends
#                         TLS with a Let's Encrypt certificate from certbot's
#                         Cloudflare DNS challenge and proxies to 127.0.0.1:8480.
#                         Asks at a hidden prompt for a Cloudflare API token
#                         (kept in /root/.secrets/cloudflare.ini), resets
#                         Tailscale Serve if it is set, and never edits an
#                         existing hub.toml: it prints the lines to change. On its
#                         own it needs an installed hub.toml and changes nothing
#                         else. Running it again is safe. Exit status 3 means the
#                         hub is fine and the domain setup stopped
#   --email <address>     the contact address of the Let's Encrypt account (only
#                         with --domain; without it the account has none)
#   --uninstall           stop and remove the unit, the sshd file and the user
#                         (keeps /etc/ninja-admin and /var/lib/ninja-admin)
#   -h, --help            show this text
#
# For tests only: NINJA_ADMIN_INSTALL_ROOT names an existing directory. Every
# path is then put under it, and the steps that change the real system (the
# root check, apt, useradd and userdel, owners, sshd, the download and
# ninja-actions' scripts, and with --domain sysctl, certbot, nginx and Tailscale
# Serve) are skipped, and the Cloudflare token is read from standard input.
set -eu
# Modes below do not depend on the caller's umask, nor do those of ninja-actions' scripts.
umask 022

name=ninja-admin
unit_name=ninja-admin-hub.service
actions_ref=v1
actions_url=https://codeload.github.com/NinjaGoldfinch/ninja-actions/tar.gz/refs/tags
here=$(cd "$(dirname "$0")" && pwd)

say() { printf '%s\n' "$*"; }
err() { printf 'install-hub.sh: %s\n' "$*" >&2; }
usage_err() { err "$* (try --help)"; exit 2; }
die() { err "$*"; exit 1; }

# One clean-up for every exit path. It is set once and never reset: it turns
# terminal echo back on if a prompt left it off, and removes every temporary
# file and directory.
tmp_files='' tmp_dir='' echo_off=no secret='' app_key_b64=''
cleanup() {
    if [ "$echo_off" = yes ]; then
        stty echo < /dev/tty 2> /dev/null || true
    fi
    for f in $tmp_files; do
        rm -f "$f"
    done
    if [ -n "$tmp_dir" ]; then
        rm -rf "$tmp_dir"
    fi
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

hostname=ninja-admin deploy_key='' github_app=no uninstall=no
domain='' domain_given=no email='' email_given=no
need_value() { [ "$1" -ge 2 ] || usage_err "$2 needs a value"; }
while [ $# -gt 0 ]; do
    case $1 in
        --hostname) need_value $# "$1"; shift; hostname=$1 ;;
        --deploy-key) need_value $# "$1"; shift; deploy_key=$1 ;;
        --github-app) github_app=yes ;;
        --domain) need_value $# "$1"; shift; domain=$1 domain_given=yes ;;
        --email) need_value $# "$1"; shift; email=$1 email_given=yes ;;
        --uninstall) uninstall=yes ;;
        -h | --help)
            awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
            exit 0
            ;;
        *) usage_err "unknown option $1" ;;
    esac
    shift
done

# ---- every argument is checked before anything else happens ------------------
case $hostname in
    '' | *[!a-z0-9-]* | -* | *-) usage_err "--hostname must be one lower-case DNS label (a-z, 0-9, -)" ;;
esac
[ "${#hostname}" -le 63 ] || usage_err "--hostname is longer than 63 characters"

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

mode=install
if [ "$uninstall" = yes ]; then
    [ "$github_app" = no ] || usage_err "--uninstall and --github-app do not go together"
    [ "$domain_given" = no ] || usage_err "--uninstall and --domain do not go together"
    mode=uninstall
elif [ -z "$deploy_key" ]; then
    if [ "$domain_given" = yes ]; then
        [ "$github_app" = no ] || usage_err "--domain on its own and --github-app do not go together; give --deploy-key to do both"
        mode=domain
    else
        [ "$github_app" = yes ] || usage_err "--deploy-key '<ssh public key line>' is required"
        mode=github
    fi
fi
if [ "$mode" = install ]; then
    case $deploy_key in
        *'
'*) usage_err "--deploy-key must be one line" ;;
    esac
    printf '%s' "$deploy_key" | grep -Eqx '(ssh-ed25519|ssh-rsa|ecdsa-sha2-nistp(256|384|521)|sk-ssh-ed25519@openssh.com) [A-Za-z0-9+/]+=* ?[A-Za-z0-9@._+-]*' \
        || usage_err "--deploy-key must be one public key line, for example 'ssh-ed25519 AAAA... ci-ninja-admin-hub-prod'"
fi

root=${NINJA_ADMIN_INSTALL_ROOT:-}
test_root=no
if [ -n "$root" ]; then
    [ -d "$root" ] || usage_err "NINJA_ADMIN_INSTALL_ROOT must name an existing directory"
    test_root=yes
    say "NINJA_ADMIN_INSTALL_ROOT is set: working under $root and skipping steps that change the system (test use only)"
fi
etc=$root/etc/ninja-admin
unit=$root/etc/systemd/system/$unit_name
sshd_conf=$root/etc/ssh/sshd_config.d/ninja-admin.conf
cf_dir=$root/root/.secrets
cf_file=$cf_dir/cloudflare.ini
nginx_site=$root/etc/nginx/sites-available/ninja-admin

# Steps that change the real system are skipped under a test root.
real() { [ "$test_root" = no ]; }
skipped() { say "skipped (test root): $*"; }

if real && [ "$(id -u)" -ne 0 ]; then
    die "run as root"
fi
if ! real; then
    skipped "root check"
fi

# Owner options for install(1); empty under a test root.
if real; then own_root='-o root -g root'; own_hub='-o root -g ninja-admin'; else own_root='' own_hub=''; fi

reload_sshd() {
    if real; then
        systemctl try-reload-or-restart ssh
    else
        skipped "reload of sshd"
    fi
}

# ---- uninstall ---------------------------------------------------------------
if [ "$mode" = uninstall ]; then
    systemctl disable --now "$unit_name" 2> /dev/null || true
    rm -f "$unit"
    systemctl daemon-reload
    if [ -e "$sshd_conf" ]; then
        rm -f "$sshd_conf"
        reload_sshd
    fi
    if real; then
        if id "$name" > /dev/null 2>&1; then
            userdel "$name"
        fi
    else
        skipped "userdel $name"
    fi
    say "removed the unit, the sshd file and the $name user; $etc and /var/lib/ninja-admin were kept"
    say "  to delete them:  rm -r $etc /var/lib/ninja-admin"
    say "  ninja-deploy's registration is kept too:"
    say "    rm /etc/ninja-deploy/ninja-admin-hub.conf /etc/sudoers.d/ninja-deploy-ninja-admin-hub"
    say "    remove the ninja-admin-hub line from the deploy user's .ssh/authorized_keys"
    say "    rm -r /srv/ninja-admin-hub"
    site_domain=''
    if [ -e "$nginx_site" ]; then
        site_domain=$(sed -n 's/^[[:space:]]*server_name[[:space:]]\{1,\}\([^;[:space:]]*\);.*$/\1/p' "$nginx_site" | head -n 1)
        say "  the nginx site $nginx_site and the nginx package were kept; to remove the site:"
        say "    rm /etc/nginx/sites-enabled/ninja-admin $nginx_site && systemctl reload nginx"
    fi
    if [ -n "$site_domain" ] && check_domain "$site_domain" && [ -d "$root/etc/letsencrypt/live/$site_domain" ]; then
        say "  the certificate for $site_domain under /etc/letsencrypt was kept; to delete it: certbot delete --cert-name $site_domain"
    fi
    if [ -e "$cf_file" ]; then
        say "  $cf_file was kept: delete it, and revoke the token in Cloudflare"
    fi
    exit 0
fi

# ---- the GitHub App prompts --------------------------------------------------
# Reads one line from the terminal without echoing it, into $secret. Under a
# test root it reads standard input instead, with no terminal handling.
prompt_secret() {
    if real; then
        printf '%s' "$1" > /dev/tty
        stty -echo < /dev/tty
        echo_off=yes
        IFS= read -r secret < /dev/tty || secret=
        stty echo < /dev/tty
        echo_off=no
        printf '\n' > /dev/tty
    else
        printf '%s' "$1" >&2
        IFS= read -r secret || secret=
        printf '\n' >&2
    fi
}

# Reads one line into $secret with the input visible, for a value that is not
# secret, such as a file path. Under a real run it uses the terminal and does not
# touch its echo setting. Under a test root it reads standard input. It trims
# whitespace (and a carriage return) from both ends.
prompt_line() {
    if real; then
        printf '%s' "$1" > /dev/tty
        IFS= read -r secret < /dev/tty || secret=
    else
        printf '%s' "$1" >&2
        IFS= read -r secret || secret=
        printf '\n' >&2
    fi
    secret=$(printf '%s' "$secret" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')
}

# Sets or adds NAME=value in the env file. The value goes to awk through the
# environment, never an argument, and is never printed.
set_env() {
    tmp=$(mktemp "$etc/.env.XXXXXX")
    tmp_files="$tmp_files $tmp"
    chmod 0600 "$tmp"
    KEY=$1 VALUE=$2 awk '
        BEGIN { key = ENVIRON["KEY"]; line = key "=" ENVIRON["VALUE"] }
        index($0, key "=") == 1 || index($0, "# " key "=") == 1 || index($0, "#" key "=") == 1 {
            if (!done) print line
            done = 1
            next
        }
        { print }
        END { if (!done) print line }
    ' "$etc/env" > "$tmp"
    if real; then chown root:root "$tmp"; fi
    mv -f "$tmp" "$etc/env"
}

github_app_prompts() {
    [ -f "$etc/env" ] || die "$etc/env does not exist; run install-hub.sh --deploy-key '...' first"
    if real; then
        (: < /dev/tty) 2> /dev/null || die "--github-app needs a terminal for its prompts"
    fi

    prompt_secret "GitHub App client ID (input hidden): "
    case $secret in
        '' | *[!A-Za-z0-9._-]*) die "the client ID is 1 to 100 letters, digits, '.', '_' or '-'" ;;
    esac
    [ "${#secret}" -le 100 ] || die "the client ID is 1 to 100 letters, digits, '.', '_' or '-'"
    client_id=$secret

    prompt_secret "GitHub App installation ID (input hidden): "
    case $secret in
        '' | *[!0-9]*) die "the installation ID is digits only" ;;
        *[!0]*) ;;
        *) die "the installation ID must be greater than 0" ;;
    esac
    installation_id=$secret

    prompt_line "Path to the App's PEM key file: "
    pem=$secret
    if ! [ -f "$pem" ] || ! [ -r "$pem" ]; then
        die "that is not a readable file"
    fi
    head -n 1 "$pem" | grep -q 'PRIVATE KEY' || die "that file does not start like a PEM private key"
    app_key_b64=$(base64 -w0 < "$pem")
    case $app_key_b64 in
        '' | *[!A-Za-z0-9+/=]*) die "could not encode the key as one base64 line" ;;
    esac
    secret='' pem=''

    set_env NINJA_ADMIN_HUB_GITHUB_CLIENT_ID "$client_id"
    set_env NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID "$installation_id"
    set_env NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64 "$app_key_b64"
    client_id='' installation_id='' app_key_b64=''
    say "wrote the three GitHub App lines to $etc/env (no value is shown)"
    say "delete the PEM file you uploaded, here and where you copied it from"
    say "next: systemctl restart ninja-admin-hub   (once the first release is deployed)"
}

if [ "$mode" = github ]; then
    github_app_prompts
    exit 0
fi

# ---- the Cloudflare token for certbot ----------------------------------------
# With --domain only. The value goes through read, shell variables and the
# printf builtin into a 0600 file and nowhere else: never an argument or
# environment variable of another program, and never printed.
cloudflare_token() {
    if [ -e "$cf_file" ]; then
        # shellcheck disable=SC2086
        install -d -m 0700 $own_root "$cf_dir"
        chmod 0700 "$cf_dir"
        chmod 0600 "$cf_file"
        grep -q '^dns_cloudflare_api_token = ' "$cf_file" \
            || die "$cf_file has no dns_cloudflare_api_token line; delete the file and run this again"
        say "kept existing $cf_file (not asking for the token again)"
        return 0
    fi
    if real; then
        (: < /dev/tty) 2> /dev/null || die "--domain needs a terminal for the hidden Cloudflare token prompt"
    fi
    prompt_secret "Cloudflare API token (input hidden): "
    secret=$(printf '%s' "$secret" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')
    case $secret in
        *[!A-Za-z0-9_-]*)
            secret=''
            die "the Cloudflare token is 20 to 200 letters, digits, '_' or '-'; nothing was written"
            ;;
    esac
    if [ "${#secret}" -lt 20 ] || [ "${#secret}" -gt 200 ]; then
        secret=''
        die "the Cloudflare token is 20 to 200 letters, digits, '_' or '-'; nothing was written"
    fi
    # shellcheck disable=SC2086
    install -d -m 0700 $own_root "$cf_dir"
    chmod 0700 "$cf_dir"
    tmp=$(mktemp "$cf_dir/.cloudflare.XXXXXX")
    tmp_files="$tmp_files $tmp"
    chmod 0600 "$tmp"
    printf 'dns_cloudflare_api_token = %s\n' "$secret" > "$tmp"
    secret=''
    if real; then chown root:root "$tmp"; fi
    mv -f "$tmp" "$cf_file"
    say "wrote $cf_file (no value is shown)"
}

# An existing hub.toml is never edited. If its rp_id is not the --domain name,
# say what to change by hand.
auth_note() {
    auth_differs=no
    old=$(sed -n 's/^rp_id *= *"\([^"]*\)".*$/\1/p' "$etc/hub.toml" | head -n 1)
    if [ "$old" = "$domain" ]; then
        say "kept existing $etc/hub.toml (it already names $domain)"
        return 0
    fi
    auth_differs=yes
    say "kept existing $etc/hub.toml, which names ${old:-<no rp_id>}. To use $domain, change these three"
    say "lines under [auth] by hand:"
    say "  rp_id = \"$domain\""
    say "  origin = \"https://$domain\""
    say "  hosts = [\"$domain\"]"
    say "then check the file:"
    say "  /srv/ninja-admin-hub/current/ninja-admin-hub --check --config $etc/hub.toml"
    say "A passkey is bound to its name, so the old one stops working and the hub accepts a setup"
    say "code only while it holds no passkey. After the edit: systemctl stop ninja-admin-hub, then"
    say "  runuser -u ninja-admin -- /srv/ninja-admin-hub/current/ninja-admin-hub --forget-passkeys --config $etc/hub.toml"
    say "make a fresh setup code, start the hub and register again. docs/DEPLOY.md, \"Your own domain\","
    say "has every step."
}

# ---- the tailnet address and name, read and checked --------------------------
if [ "$mode" = domain ] && ! [ -f "$etc/hub.toml" ]; then
    die "$etc/hub.toml does not exist; run install-hub.sh --deploy-key '...' first"
fi
command -v tailscale > /dev/null 2>&1 || die "tailscale not found; join the tailnet first"

# A dotted quad in the tailnet's address range, nothing else.
check_tailnet_ip() {
    case $1 in
        '' | *[!0-9.]*) return 1 ;;
    esac
    oldifs=$IFS
    IFS=.
    # shellcheck disable=SC2086
    set -- $1
    IFS=$oldifs
    [ $# -eq 4 ] || return 1
    for octet in "$@"; do
        case $octet in
            '' | ????*) return 1 ;;
        esac
        [ "$octet" -le 255 ] || return 1
    done
    [ "$1" -eq 100 ] && [ "$2" -ge 64 ] && [ "$2" -le 127 ]
}

ip_out=$(tailscale ip -4) || die "tailscale ip -4 failed; is the machine on the tailnet?"
[ "$(printf '%s\n' "$ip_out" | wc -l)" -eq 1 ] || die "tailscale ip -4 did not give exactly one address"
tailnet_ip=$ip_out
check_tailnet_ip "$tailnet_ip" || die "tailscale ip -4 gave something that is not a tailnet address"

if [ "$domain_given" = yes ]; then
    [ -f "$here/nginx-ninja-admin.conf.template" ] \
        || die "$here/nginx-ninja-admin.conf.template is missing; run this from a copy of the deploy/ folder"
    auth_name=$domain
    cloudflare_token
else
    status_out=$(tailscale status --json --peers=false) || die "tailscale status failed"
    dns_lines=$(printf '%s\n' "$status_out" | grep -c '"DNSName"' || true)
    [ "$dns_lines" -eq 1 ] || die "expected exactly one DNSName in tailscale's status, found $dns_lines"
    tailnet_name=$(printf '%s\n' "$status_out" | sed -n 's/^ *"DNSName": *"\([^"]*\)",\{0,1\} *$/\1/p')
    tailnet_name=${tailnet_name%.}
    case $tailnet_name in
        '' | .* | *..* | *[!a-z0-9.-]* | *-.* | -*) die "the tailnet name read from tailscale is not a lower-case DNS name" ;;
        *.*.ts.net) ;;
        *) die "the tailnet name read from tailscale does not end in ts.net; are MagicDNS and HTTPS certificates on?" ;;
    esac
    if [ "${tailnet_name%%.*}" != "$hostname" ]; then
        err "warning: the machine is named ${tailnet_name%%.*} on the tailnet, not $hostname; using the name read from tailscale"
    fi
    auth_name=$tailnet_name
fi

# ---- your own domain: nginx, certbot and the renewal hook --------------------
# Every failure here exits with status 3 and says how to go on: the hub itself
# is not at fault, and running this again is safe.
domain_fail() {
    err "$1"
    if [ "$mode" = domain ]; then
        err "the hub itself is untouched."
    else
        err "the hub itself is installed; only the domain setup is unfinished."
    fi
    if [ "${2:-}" = certbot ]; then
        err "Tailscale Serve and any earlier nginx site are unchanged. Likely causes: the Cloudflare token"
        err "is not for this zone or lacks DNS edit, or DNSSEC is broken for the zone (Let's Encrypt checks it)."
    fi
    err "Running install-hub.sh --domain $domain again is safe, and asks for nothing that is already stored."
    exit 3
}

domain_setup() {
    site_link=$root/etc/nginx/sites-enabled/ninja-admin
    sysctl_file=$root/etc/sysctl.d/60-ninja-admin.conf
    hook_dir=$root/etc/letsencrypt/renewal-hooks/deploy
    cert=$root/etc/letsencrypt/live/$domain/fullchain.pem

    mkdir -p "$root/etc/sysctl.d" "$root/etc/nginx/sites-available" "$root/etc/nginx/sites-enabled"
    # shellcheck disable=SC2086
    install -d -m 0755 $own_root "$hook_dir"

    # (a) packages
    if real; then
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq || domain_fail "apt-get update failed"
        apt-get install -y -qq nginx certbot python3-certbot-dns-cloudflare > /dev/null \
            || domain_fail "installing nginx, certbot and python3-certbot-dns-cloudflare failed"
    else
        skipped "apt-get install of nginx, certbot and python3-certbot-dns-cloudflare"
    fi

    # (b) nothing may stay on port 80 whatever happens later
    rm -f "$root/etc/nginx/sites-enabled/default"
    if real; then
        systemctl reload-or-restart nginx || domain_fail "nginx did not reload after the default site was removed"
    else
        skipped "reload of nginx"
    fi

    # (c) nginx may bind the tailnet address before Tailscale has it
    printf 'net.ipv4.ip_nonlocal_bind = 1\n' > "$sysctl_file"
    chmod 0644 "$sysctl_file"
    if real; then
        sysctl -p "$sysctl_file" > /dev/null \
            || domain_fail "the container refused net.ipv4.ip_nonlocal_bind (sysctl -p $sysctl_file failed)"
    else
        skipped "sysctl -p"
    fi

    # (d) the renewal hook
    printf '#!/bin/sh\nsystemctl reload nginx\n' > "$hook_dir/reload-nginx"
    chmod 0755 "$hook_dir/reload-nginx"

    # (e) the certificate
    if [ -e "$cert" ]; then
        say "kept the existing certificate for $domain"
    elif real; then
        if [ -n "$email" ]; then
            set -- --email "$email"
        else
            set -- --register-unsafely-without-email
            say "no --email given: the Let's Encrypt account is registered without an address"
        fi
        certbot certonly --non-interactive --agree-tos --no-eff-email \
            --dns-cloudflare --dns-cloudflare-credentials /root/.secrets/cloudflare.ini \
            --dns-cloudflare-propagation-seconds 30 "$@" -d "$domain" \
            || domain_fail "certbot could not get a certificate for $domain" certbot
        [ -e "$cert" ] || domain_fail "certbot finished but $cert is not there" certbot
    else
        skipped "certbot certonly for $domain"
    fi

    # (f) Tailscale Serve holds port 443 on the tailnet address: let go of it
    if real; then
        serve_reset=no
        if serve_out=$(tailscale serve status --json 2> /dev/null); then
            serve_out=$(printf '%s' "$serve_out" | tr -d '[:space:]')
            case $serve_out in
                '' | '{}') ;;
                *) serve_reset=yes ;;
            esac
        else
            serve_reset=yes
        fi
        if [ "$serve_reset" = yes ]; then
            say "Tailscale Serve may hold port 443 on the tailnet address; resetting it"
            tailscale serve reset || domain_fail "tailscale serve reset failed; run it by hand: tailscale serve reset"
        fi
    else
        skipped "tailscale serve status and reset"
    fi

    # (g) the site, linked only now that its certificate is there
    sed -e "s|@TAILNET_IPV4@|$tailnet_ip|g" -e "s|@DOMAIN@|$domain|g" \
        "$here/nginx-ninja-admin.conf.template" > "$nginx_site"
    chmod 0644 "$nginx_site"
    ln -sfn /etc/nginx/sites-available/ninja-admin "$site_link"
    if real; then
        if ! nginx -t; then
            rm -f "$site_link"
            domain_fail "nginx rejected its configuration; removed the link $site_link"
        fi
        # (h)
        systemctl enable nginx || domain_fail "nginx could not be enabled at boot"
        systemctl restart nginx || domain_fail "nginx did not restart"
    else
        skipped "nginx -t and the nginx restart"
    fi
    say "nginx serves https://$domain on the tailnet address $tailnet_ip"
}

if [ "$mode" = domain ]; then
    domain_setup
    say
    say "Create a DNS record $domain A $tailnet_ip, DNS only, before opening https://$domain."
    auth_note
    if [ "$auth_differs" = yes ]; then
        say "The hub answers on the new name after the [auth] lines are edited and: systemctl restart ninja-admin-hub"
    fi
    exit 0
fi

# ---- packages, user and directories ------------------------------------------
if real; then
    export DEBIAN_FRONTEND=noninteractive
    apt-get update -qq
    apt-get install -y -qq curl ca-certificates sudo openssh-server > /dev/null
    if ! id "$name" > /dev/null 2>&1; then
        useradd --system --no-create-home --home-dir /nonexistent --shell /usr/sbin/nologin --user-group "$name"
    fi
else
    skipped "apt-get and useradd"
fi
# shellcheck disable=SC2086
install -d -m 0750 $own_hub "$etc"
mkdir -p "$(dirname "$unit")" "$(dirname "$sshd_conf")"

# ---- the config, the env file and the unit -----------------------------------
for f in hub.toml.template env.example ninja-admin-hub.service; do
    [ -f "$here/$f" ] || die "$here/$f is missing; run this from a copy of the deploy/ folder"
done
rendered=$(mktemp)
tmp_files="$tmp_files $rendered"
sed -e "s|@TAILNET_IPV4@|$tailnet_ip|g" -e "s|@TAILNET_NAME@|$auth_name|g" "$here/hub.toml.template" > "$rendered"
if [ -e "$etc/hub.toml" ]; then
    if [ "$domain_given" = yes ]; then
        auth_note
    else
        say "kept existing $etc/hub.toml"
    fi
else
    # shellcheck disable=SC2086
    install -m 0640 $own_hub "$rendered" "$etc/hub.toml"
    say "wrote $etc/hub.toml"
fi
if [ -e "$etc/env" ]; then
    say "kept existing $etc/env"
else
    # shellcheck disable=SC2086
    install -m 0600 $own_root "$here/env.example" "$etc/env"
    say "wrote $etc/env (every variable commented out)"
fi
# shellcheck disable=SC2086
install -m 0644 $own_root "$here/ninja-admin-hub.service" "$unit"
systemctl daemon-reload
systemctl enable "$unit_name"

# ---- sshd: the deploy user only ----------------------------------------------
cat > "$sshd_conf" << 'EOF'
# Written by install-hub.sh: key logins for the deploy user only.
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
AllowUsers deploy
EOF
if real; then
    if ! sshd -t; then
        rm -f "$sshd_conf"
        die "sshd rejected its configuration; removed $sshd_conf"
    fi
else
    skipped "sshd -t"
fi
reload_sshd

# ---- ninja-actions' host scripts ---------------------------------------------
if real; then
    tmp_dir=$(mktemp -d)
    say "downloading ninja-actions $actions_ref"
    curl -fsSL --proto '=https' --tlsv1.2 -o "$tmp_dir/actions.tar.gz" "$actions_url/$actions_ref"
    mkdir "$tmp_dir/src"
    tar -xzf "$tmp_dir/actions.tar.gz" --strip-components=1 -C "$tmp_dir/src"
    setup_out=$(cd "$tmp_dir/src" && sh infra/deploy-host-setup.sh --env prod 2>&1) \
        || die "deploy-host-setup.sh failed: $setup_out"
    say "$setup_out"
    case $setup_out in
        *WARNING*) die "sshd would refuse the deploy user; fix that, then run this script again" ;;
    esac
    (cd "$tmp_dir/src" && sh infra/deploy-host-add.sh ninja-admin-hub --unit ninja-admin-hub.service --health-url http://127.0.0.1:8480/readyz --health-wait 60 --key "$deploy_key" --smoke-urls 'http://127.0.0.1:8480/')
else
    skipped "the ninja-actions download and its host scripts"
fi

if [ "$github_app" = yes ]; then
    github_app_prompts
fi

if [ "$domain_given" = yes ]; then
    domain_setup
fi

# ---- what to do next ---------------------------------------------------------
say
say "The hub is installed and enabled, and not started: the first deploy starts it."
say "After the first deploy, check it:"
say "  systemctl status ninja-admin-hub"
say "  curl -s http://127.0.0.1:8480/readyz"
say "  /srv/ninja-admin-hub/current/ninja-admin-hub --check --config $etc/hub.toml"
say "    (from a shell this reports secrets as unset, because only systemd reads the env file;"
say "     to check with them: systemd-run --pipe --wait -p User=ninja-admin \\"
say "       -p EnvironmentFile=$etc/env /srv/ninja-admin-hub/current/ninja-admin-hub \\"
say "       --check --config $etc/hub.toml)"
say
say "First sign-in, once the hub runs:"
say "  1. code=\$(head -c 20 /dev/urandom | base32); echo \"\$code\""
say "  2. printf '%s' \"\$code\" | sha256sum       (the digest is the first field)"
say "  3. put the digest in $etc/env as NINJA_ADMIN_HUB_SETUP_CODE_SHA256=<digest>"
say "  4. systemctl restart ninja-admin-hub"
say "  5. open https://$auth_name and register the passkey with the code"
say "  6. delete that line from $etc/env and run systemctl restart ninja-admin-hub"
say "The code itself is never written to a file."
if [ "$domain_given" = yes ]; then
    say "Create a DNS record $domain A $tailnet_ip, DNS only, before opening it."
fi
