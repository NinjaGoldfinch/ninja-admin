//! Checks on the hub's host setup (P1-08): the scripts under deploy/, the unit,
//! the config template, the env example and docs/DEPLOY.md. They read files and
//! run the scripts on small inputs with fake commands first on PATH; they write
//! only under the test directories, open no socket and run no pct, systemd,
//! Tailscale or SSH. The deploy itself is the owner's.

mod common;

use std::fs;
use std::path::PathBuf;

fn repo_file(name: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join(name);
    fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

const INSTALL: &str = "deploy/install-hub.sh";
const PROXMOX: &str = "deploy/proxmox-setup.sh";
const SCRIPTS: [&str; 2] = [INSTALL, PROXMOX];
const FILES: [&str; 7] = [
    INSTALL,
    PROXMOX,
    "deploy/hub.toml.template",
    "deploy/env.example",
    "deploy/ninja-admin-hub.service",
    "deploy/nginx-ninja-admin.conf.template",
    "docs/DEPLOY.md",
];
const FPR: &str = "2596A99EAAB33821893C0A79458CA832957F5868";

fn lines_of(text: &str) -> Vec<&str> {
    text.lines().collect()
}

// ---- the unit ----

#[test]
fn unit_runs_the_deployed_binary_with_the_env_file() {
    let unit = repo_file("deploy/ninja-admin-hub.service");
    let lines = lines_of(&unit);
    for want in [
        "ExecStart=/srv/ninja-admin-hub/current/ninja-admin-hub --config /etc/ninja-admin/hub.toml",
        "EnvironmentFile=/etc/ninja-admin/env",
        "StateDirectory=ninja-admin",
        "StateDirectoryMode=0750",
        "User=ninja-admin",
        "Group=ninja-admin",
        "NoNewPrivileges=yes",
        "ProtectSystem=strict",
        "CapabilityBoundingSet=",
        "AmbientCapabilities=",
        "After=network-online.target tailscaled.service",
        "Wants=network-online.target tailscaled.service",
        "ConditionPathExists=/srv/ninja-admin-hub/current/ninja-admin-hub",
        "Restart=on-failure",
        "RestartSec=5s",
        "WantedBy=multi-user.target",
    ] {
        assert!(lines.contains(&want), "missing {want}");
    }
    // The hub keeps retrying while the tailnet address is not up.
    for line in lines.iter().filter(|l| !l.starts_with('#')) {
        assert!(!line.starts_with("RestartPreventExitStatus"), "{line}");
        assert!(!line.starts_with("StartLimit"), "{line}");
    }
}

// ---- the scripts, as text ----

#[test]
fn install_script_registers_the_hub_with_the_health_and_smoke_urls() {
    let t = repo_file(INSTALL);
    assert!(t.contains("--health-url http://127.0.0.1:8480/readyz"));
    assert!(t.contains("--health-wait 60"));
    assert!(t.contains("--smoke-urls 'http://127.0.0.1:8480/'"));
    assert!(t.contains("--unit ninja-admin-hub.service"));
    assert!(t.contains("--key \"$deploy_key\""));
    assert!(t.contains("deploy-host-setup.sh --env prod"));
    assert!(!t.contains("--adopt"));
    assert!(t.contains("apt-get install -y -qq curl ca-certificates sudo openssh-server"));
    assert!(t.contains("AllowUsers deploy"));
    assert!(t.contains("base64 -w0"));
}

#[test]
fn install_script_downloads_the_ref_the_deploy_workflow_uses() {
    let wf = repo_file(".github/workflows/deploy.yml");
    let marker = "NinjaGoldfinch/ninja-actions/deploy@";
    let at = wf.find(marker).expect("deploy action") + marker.len();
    let reference: String = wf[at..]
        .chars()
        .take_while(|c| !c.is_whitespace() && *c != '#')
        .collect();
    assert!(!reference.is_empty());
    let t = repo_file(INSTALL);
    assert!(t.contains(&format!("\nactions_ref={reference}\n")));
    assert!(t.contains("tar.gz/refs/tags"));
    assert!(t.contains("\"$actions_url/$actions_ref\""));
}

#[test]
fn scripts_are_strict_and_quiet() {
    for s in SCRIPTS {
        let text = repo_file(s);
        assert_eq!(text.lines().next(), Some("#!/bin/sh"), "{s}");
        assert!(text.lines().any(|l| l == "set -eu"), "{s}: not strict");
        assert!(!text.contains("set -x"), "{s}");
        assert!(!text.contains("printenv"), "{s}");
        assert!(
            !text.contains("trap -"),
            "{s}: the clean-up trap is set once"
        );
        assert_eq!(text.matches("\ntrap cleanup EXIT\n").count(), 1, "{s}");
        assert!(text.contains("rm -f"), "{s}");
        assert!(text.contains("\ntrap 'exit 129' HUP\n"), "{s}: no HUP trap");
        assert!(text.contains("\ntrap 'exit 130' INT\n"), "{s}");
        assert!(text.contains("\ntrap 'exit 143' TERM\n"), "{s}");
    }
}

/// The index of the first line equal to `want`.
fn line_at(text: &str, want: &str) -> usize {
    text.lines()
        .position(|l| l == want)
        .unwrap_or_else(|| panic!("no line {want:?}"))
}

#[test]
fn no_script_narrows_the_umask_and_both_set_022_first() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
    for e in fs::read_dir(&dir).unwrap() {
        let path = e.unwrap().path();
        if path.is_file() {
            let text = fs::read_to_string(&path).unwrap_or_default();
            assert!(!text.contains("umask 077"), "{}", path.display());
        }
    }
    let px = repo_file(PROXMOX);
    let lines: Vec<&str> = px.lines().collect();
    let strict = line_at(&px, "set -eu");
    let mask = line_at(&px, "umask 022");
    let first_pct = lines
        .iter()
        .position(|l| !l.trim().starts_with('#') && l.contains("pct "))
        .expect("a pct call");
    assert!(strict < mask && mask < first_pct, "{PROXMOX}: umask 022");
    assert!(mask < line_at(&px, "trap cleanup EXIT"));
    let write = lines
        .iter()
        .position(|l| l.contains("> \"$keyfile\""))
        .expect("key file write");
    let check = lines
        .iter()
        .position(|l| l.contains("stat -c %a \"$keyfile\""))
        .expect("key mode check");
    let push = lines
        .iter()
        .position(|l| l.starts_with("pct push"))
        .expect("pct push");
    assert!(write < check && check < push, "{PROXMOX}: key mode check");

    let ins = repo_file(INSTALL);
    let mask = line_at(&ins, "umask 022");
    assert!(line_at(&ins, "set -eu") < mask, "{INSTALL}");
    assert!(mask < line_at(&ins, "trap cleanup EXIT"), "{INSTALL}");
}

/// The option names in the `case` arms of an argument loop.
fn option_arms(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if !t.starts_with('-') {
            continue;
        }
        let Some(close) = t.find(')') else { continue };
        let head = &t[..close];
        if head
            .chars()
            .all(|c| c.is_ascii_lowercase() || matches!(c, '-' | '|' | ' ' | '*' | '='))
        {
            for name in head.split('|') {
                out.push(name.trim().to_string());
            }
        }
    }
    out
}

#[test]
fn no_option_takes_a_secret() {
    for s in SCRIPTS {
        let arms = option_arms(&repo_file(s));
        assert!(arms.contains(&"--help".to_string()), "{s}: {arms:?}");
        assert!(arms.contains(&"--hostname".to_string()), "{s}: {arms:?}");
        for arm in arms {
            if arm == "--deploy-key" {
                continue; // a public key line
            }
            for bad in ["key", "token", "secret", "password", "auth"] {
                assert!(!arm.contains(bad), "{s}: option {arm}");
            }
        }
    }
}

#[test]
fn the_tailscale_key_goes_in_through_a_file_and_a_hidden_prompt() {
    let t = repo_file(PROXMOX);
    assert!(t.contains("--auth-key=file:/root/.ninja-admin-ts-key"));
    assert!(t.contains("--timeout=60s"));
    assert!(t.contains("stty -echo"));
    assert!(t.contains("trap cleanup EXIT"));
    assert!(t.contains("rm -f \"$keyfile\""));
    assert!(!t.contains("--auth-key=tskey"));
    // The deploy key is its own argument, never pasted into an `sh -c` string.
    assert!(t.contains(
        "sh /root/ninja-admin-deploy/install-hub.sh --hostname \"$hostname\" --deploy-key \"$deploy_key\""
    ));
    assert!(!t.contains("--password"));
    assert!(!t.contains("--ssh-public-keys"));
    // Tailscale's two lines for an unprivileged container.
    assert!(t.contains("lxc.cgroup2.devices.allow: c 10:200 rwm"));
    assert!(t.contains("lxc.mount.entry: /dev/net/tun dev/net/tun none bind,create=file"));
    assert!(t.contains("timeout 60 tailscale serve --bg --https=443 http://127.0.0.1:8480"));
    assert!(t.contains("tailscale serve status --json"));
}

#[test]
fn the_tailscale_signing_key_is_pinned_by_fingerprint() {
    let t = repo_file(PROXMOX);
    let pin = format!("\nTAILSCALE_KEY_FPR={FPR}\n");
    assert!(t.contains(&pin));
    assert!(FPR.len() == 40 && FPR.chars().all(|c| matches!(c, '0'..='9' | 'A'..='F')));
    assert!(t.contains("--show-keys"));
    assert!(t.contains("--with-colons"));
    assert!(t.contains("signed-by="));
    assert!(t.contains("GNUPGHOME=$home"));
    assert!(t.contains("bookworm.noarmor.gpg"));
}

#[test]
fn the_hub_is_never_published_to_the_internet() {
    for f in [
        INSTALL,
        PROXMOX,
        "deploy/hub.toml.template",
        "deploy/env.example",
        "deploy/ninja-admin-hub.service",
    ] {
        assert!(!repo_file(f).to_lowercase().contains("funnel"), "{f}");
    }
}

#[test]
fn config_template_and_env_example_hold_no_secret_and_no_wildcard_address() {
    let tpl = repo_file("deploy/hub.toml.template");
    for want in [
        "listen = \"127.0.0.1:8480\"",
        "admin_listen = \"@TAILNET_IPV4@:8481\"",
        "database = \"/var/lib/ninja-admin/hub.sqlite3\"",
        "rp_id = \"@TAILNET_NAME@\"",
        "origin = \"https://@TAILNET_NAME@\"",
        "hosts = [\"@TAILNET_NAME@\"]",
        "\n[auth]\n",
    ] {
        assert!(tpl.contains(want), "{want}");
    }
    assert!(!tpl.contains("0.0.0.0"));
    assert!(!tpl.contains("[::"));

    let env = repo_file("deploy/env.example");
    for line in env.lines() {
        assert!(
            line.is_empty() || line.starts_with('#'),
            "not a comment: {line}"
        );
    }
    for name in [
        hub::secrets::READ_TOKEN_VAR,
        hub::secrets::SETUP_CODE_VAR,
        hub::secrets::GITHUB_CLIENT_ID_VAR,
        hub::secrets::GITHUB_INSTALLATION_ID_VAR,
        hub::secrets::GITHUB_APP_KEY_VAR,
        hub::secrets::CLOUDFLARE_TOKEN_VAR,
        "NINJA_ADMIN_HUB_LOG",
        "NINJA_ADMIN_HUB_SERVICE_READ_TOKEN_",
    ] {
        assert!(env.contains(&format!("# {name}")), "{name}");
    }
    assert!(env.contains("REMOVE THIS LINE"));
}

// ---- no real address, name or token anywhere ----

/// A dotted quad that starts with 100.
fn has_tailnet_address(text: &str) -> bool {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .any(|token| {
            let parts: Vec<&str> = token.split('.').collect();
            parts.windows(4).any(|w| {
                w[0] == "100"
                    && w.iter()
                        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
            })
        })
}

/// A `.ts.net` that does not follow a placeholder's closing `>` or a `*`.
fn has_real_tailnet_name(text: &str) -> bool {
    text.match_indices(".ts.net")
        .any(|(i, _)| !matches!(text[..i].chars().last(), Some('>' | '*')))
}

/// A run of 32 or more letters and digits that is not the pinned fingerprint.
fn has_long_run(text: &str) -> bool {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|run| run.len() >= 32 && run != FPR)
}

fn has_token_shape(text: &str) -> bool {
    if ["ghp_", "github_pat_", "-----BEGIN"]
        .iter()
        .any(|p| text.contains(p))
    {
        return true;
    }
    text.match_indices("tskey-").any(|(i, m)| {
        text[i + m.len()..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

#[test]
fn the_scanners_find_what_they_should() {
    assert!(has_tailnet_address("host 100.64.0.1."));
    assert!(has_tailnet_address("x=100.101.102.103/32"));
    assert!(!has_tailnet_address(
        "1100.64.0.1 and 192.168.0.1 and 100.64"
    ));
    assert!(has_real_tailnet_name("a.tail1234.ts.net"));
    assert!(!has_real_tailnet_name(
        "<HUB>.<TAILNET>.ts.net and *.ts.net"
    ));
    assert!(has_long_run(&"a".repeat(32)));
    assert!(!has_long_run(&"a".repeat(31)));
    assert!(!has_long_run(FPR));
    assert!(has_token_shape("tskey-abc"));
    assert!(!has_token_shape("tskey-* and tskey-"));
    assert!(has_token_shape("ghp_x"));
}

#[test]
fn deploy_files_and_the_runbook_name_no_real_address_host_or_token() {
    let mut files: Vec<String> =
        fs::read_dir(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy"))
            .unwrap()
            .map(|e| format!("deploy/{}", e.unwrap().file_name().to_string_lossy()))
            .collect();
    files.push("docs/DEPLOY.md".to_string());
    assert!(files.len() >= FILES.len());
    for f in FILES {
        assert!(files.iter().any(|g| g == f), "{f}");
    }
    for f in files {
        let t = repo_file(&f);
        assert!(!has_tailnet_address(&t), "{f}: a 100.x address");
        assert!(!has_real_tailnet_name(&t), "{f}: a .ts.net name");
        assert!(!has_long_run(&t), "{f}: a long run of letters and digits");
        assert!(!has_token_shape(&t), "{f}: a token-shaped string");
    }
}

#[test]
fn the_runbook_keeps_to_one_container_and_prod_only() {
    let t = repo_file("docs/DEPLOY.md");
    assert!(t.contains("Known limits"));
    assert!(t.contains("no staging"));
    assert!(t.contains("tag:<HUB_TAG>"));
    assert!(t.contains("DEPLOY_KNOWN_HOSTS"));
    assert!(t.contains("infra/runner-add.sh"));
    let o2 = repo_file("docs/DECISIONS.md");
    assert!(o2.contains(
        "One container, prod only, no staging host; tags publish a release and the owner deploys it by hand with deploy.yml (owner, 2026-12-15)."
    ));
    assert!(!o2.contains("after the environment's approval"));
}

#[test]
fn the_runbook_headings_the_scripts_cite_stay_put() {
    let t = repo_file("docs/DEPLOY.md");
    let at = |h: &str| t.lines().any(|l| l == h);
    assert!(at("## 5. The first tag and its deploy"));
    assert!(at("## 8. Releasing a new version"));
    assert!(at("## 9. Rollback"));
    assert!(t.contains("just bump-version <X.Y.Z>"));
    assert!(t.contains("git tag -s v<X.Y.Z> -m v<X.Y.Z>"));
    assert!(t.contains("-f version=v<X.Y.Z>"));
    assert!(!t.contains("read but not run"));
}

#[test]
fn the_proxmox_summary_says_pct_enter_and_deploy_by_hand() {
    let t = repo_file(PROXMOX);
    assert!(!t.contains("approve the prod deploy"));
    assert!(
        !t.contains("pct exec $ctid -- sh /root/ninja-admin-deploy/install-hub.sh --github-app")
    );
    let enter = t.find("pct enter $ctid\"").expect("pct enter line");
    let run = t
        .find("sh /root/ninja-admin-deploy/install-hub.sh --github-app")
        .expect("the --github-app line");
    assert!(enter < run);
    assert!(t.contains("run deploy.yml by hand"));
    assert!(t.contains("docs/DEPLOY.md section 5"));
}

/// The text of `prompt_secret` in a script, from its header to its closing brace.
fn prompt_secret_of(script: &str) -> String {
    let t = repo_file(script);
    let start = t.find("prompt_secret() {").expect("prompt_secret");
    let end = start + t[start..].find("\n}\n").expect("end of prompt_secret") + 3;
    t[start..end].to_string()
}

const TRIM: &str =
    "secret=$(printf '%s' \"$secret\" | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//')";

#[test]
fn proxmox_trims_secrets_at_the_ends_only_like_install() {
    let p = prompt_secret_of(PROXMOX);
    assert!(!p.contains("tr -d"), "{p}");
    assert!(p.contains(TRIM), "{p}");
    assert!(repo_file(INSTALL).contains(TRIM));
    // The value reaches sed on standard input only: run the line on a fixture.
    let prog = format!("secret='  a b\t '\n{TRIM}\nprintf '[%s]' \"$secret\"");
    let o = std::process::Command::new("sh")
        .arg("-c")
        .arg(prog)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout), "[a b]");
    // The Tailscale key check refuses any whitespace inside, before tskey-*.
    let t = repo_file(PROXMOX);
    let space = t.find("*[[:space:]]*) usage_err").expect("whitespace arm");
    let key = t.find("tskey-*) ;;").expect("tskey arm");
    assert!(space < key);
}

#[test]
fn the_pem_path_prompt_is_visible_and_leaves_the_terminal_mode_alone() {
    let t = repo_file(INSTALL);
    let start = t.find("prompt_line() {").expect("prompt_line");
    let end = start + t[start..].find("\n}\n").expect("end of prompt_line") + 3;
    let line = &t[start..end];
    assert!(!line.contains("stty"), "{line}");
    assert!(!line.contains("echo_off"), "{line}");
    assert!(line.contains(TRIM), "{line}");
    let start = t
        .find("github_app_prompts() {")
        .expect("github_app_prompts");
    let end = start + t[start..].find("\n}\n").expect("end") + 3;
    let body = &t[start..end];
    assert!(body.contains("prompt_line \"Path to the App's PEM key file: \""));
    assert!(!body.contains("PEM key file (input hidden)"));
    assert_eq!(body.matches("prompt_secret \"").count(), 2);
}

// ---- your own domain, as text ----

#[test]
fn the_nginx_template_serves_the_tailnet_address_only() {
    let t = repo_file("deploy/nginx-ninja-admin.conf.template");
    let lines = lines_of(&t);
    let listens: Vec<&str> = lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("listen"))
        .collect();
    assert_eq!(
        listens,
        [
            "listen @TAILNET_IPV4@:443 ssl http2 default_server;",
            "listen @TAILNET_IPV4@:443 ssl http2;"
        ]
    );
    for bad in [
        "X-Forwarded",
        "X-Real-IP",
        "Forwarded",
        ":80",
        "[::]",
        "0.0.0.0",
    ] {
        assert!(!t.contains(bad), "{bad}");
    }
    let protocols: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.trim() == "ssl_protocols TLSv1.2 TLSv1.3;")
        .map(|(i, _)| i)
        .collect();
    assert_eq!(protocols.len(), 2);
    let first_name = lines
        .iter()
        .position(|l| l.trim().starts_with("server_name"))
        .expect("server_name");
    assert!(protocols[0] < first_name && first_name < protocols[1]);
    assert_eq!(t.matches("ssl_reject_handshake on;").count(), 1);
    assert_eq!(t.matches("location ").count(), 1);
    for want in [
        "proxy_pass http://127.0.0.1:8480;",
        "proxy_http_version 1.1;",
        "proxy_set_header Host $host;",
        "proxy_set_header Connection \"\";",
        "proxy_buffering off;",
        "proxy_read_timeout 1h;",
        "ssl_certificate /etc/letsencrypt/live/@DOMAIN@/fullchain.pem;",
        "ssl_certificate_key /etc/letsencrypt/live/@DOMAIN@/privkey.pem;",
    ] {
        assert!(lines.iter().any(|l| l.trim() == want), "{want}");
    }
    assert_eq!(t.matches("proxy_set_header").count(), 2);
}

#[test]
fn proxmox_setup_leaves_serve_alone_with_a_domain() {
    let t = repo_file(PROXMOX);
    let lines = lines_of(&t);
    let branch = "if [ -z \"$domain\" ]";
    let mut serve = 0;
    for (i, l) in lines.iter().enumerate() {
        if l.trim_start().starts_with('#') || !l.contains("tailscale serve") {
            continue;
        }
        serve += 1;
        let opener = lines[..i]
            .iter()
            .rposition(|g| g.starts_with(branch))
            .unwrap_or_else(|| panic!("line {i} is outside the no-domain branch"));
        // The branch is closed by the first `fi` at its own indentation after it.
        let close = lines[opener..]
            .iter()
            .position(|g| *g == "fi")
            .map(|n| n + opener)
            .expect("closing fi");
        assert!(i < close, "line {i} is outside the no-domain branch");
    }
    assert!(serve >= 4, "{serve}");
    assert!(t.contains("--domain \"$domain\""));
    assert!(t.contains("--email \"$email\""));
    assert!(t.contains(
        "sh /root/ninja-admin-deploy/install-hub.sh --hostname \"$hostname\" --deploy-key \"$deploy_key\" \"$@\" < /dev/null"
    ));
    // The Cloudflare file: mode checked before the push, pushed 0600 as root.
    let check = lines
        .iter()
        .position(|l| l.contains("stat -c %a \"$cffile\""))
        .expect("cf mode check");
    let push = lines
        .iter()
        .position(|l| l.trim_start().starts_with("pct push") && l.contains("cloudflare.ini"))
        .expect("cf push");
    assert!(check < push);
    assert!(lines[push].contains("--perms 0600 --user 0 --group 0"));
    assert!(t.contains("in_ct 'install -d -m 0700 /root/.secrets'"));
    assert!(t.contains("mktemp /root/.ninja-admin-cf.XXXXXX"));
    // Status 3 from install-hub.sh is the unfinished domain setup.
    let rc3 = lines
        .iter()
        .position(|l| l.contains("\"$install_rc\" -eq 3"))
        .expect("status 3");
    let finished = lines[rc3..]
        .iter()
        .position(|l| l.contains("domain_unfinished=yes"))
        .expect("flag");
    assert!(finished < 3);
    assert!(t.contains("The certificate and nginx are NOT set up"));
    assert!(t.contains("finished=yes"));
    // The template is checked and pushed always.
    assert_eq!(t.matches("nginx-ninja-admin.conf.template").count(), 2);
}

#[test]
fn install_enables_nginx_before_restarting_it() {
    let t = repo_file(INSTALL);
    let enable = t.find("systemctl enable nginx").expect("enable");
    let restart = t.find("systemctl restart nginx").expect("restart");
    assert!(enable < restart);
}

#[test]
fn the_runbook_and_decisions_describe_the_own_domain() {
    let d = repo_file("docs/DEPLOY.md");
    for want in [
        "## Your own domain",
        "--forget-passkeys",
        "runuser -u ninja-admin",
        "Edit zone DNS",
        "DNS only",
        "rebinding",
        "DNSSEC",
        "certbot renew --dry-run",
        "<DOMAIN> A <TAILNET_IP>",
        "tailscale serve --bg --https=443 http://127.0.0.1:8480",
    ] {
        assert!(d.contains(want), "{want}");
    }
    assert!(d.find("## Your own domain") < d.find("## Known limits"));
    let o2 = repo_file("docs/DECISIONS.md");
    assert!(o2.contains(
        "the hub may use the owner's own name on its tailnet address (nginx and Let's Encrypt via Cloudflare DNS) instead of Tailscale Serve; it stays tailnet only."
    ));
    let a = repo_file("docs/ARCHITECTURE.md");
    assert!(
        a.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .contains("or nginx on the tailnet address with the owner's own name")
    );
}

// ---- the scripts, run ----

#[cfg(target_os = "linux")]
mod scripts {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::{Command, Output};

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAbcdefghijklmnopqrstuvwxyz012345 ci-test";
    const NAME: &str = "ninja-admin.example-tailnet.ts.net";

    fn root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn text(o: &Output) -> String {
        format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        )
    }

    /// Held while a fake is written and while any child is spawned. Without
    /// it, another test thread can fork while the fake is open for writing and
    /// hold a copy of that handle until its exec, and running the fake then
    /// fails with "Text file busy".
    static SPAWN: std::sync::Mutex<()> = std::sync::Mutex::new(());

    trait Run {
        fn run(&mut self) -> Output;
    }

    impl Run for Command {
        fn run(&mut self) -> Output {
            let child = {
                let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
                self.stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::piped())
                    .stderr(std::process::Stdio::piped())
                    .spawn()
                    .expect("spawn")
            };
            child.wait_with_output().expect("wait")
        }
    }

    /// Like `run`, with `input` piped to standard input. Spawns under the same lock.
    fn run_with_input(c: &mut Command, input: &str) -> Output {
        use std::io::Write;
        let mut child = {
            let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
            c.stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("spawn")
        };
        let mut stdin = child.stdin.take().expect("stdin");
        // The script may exit without reading it all.
        let _ = stdin.write_all(input.as_bytes());
        drop(stdin);
        child.wait_with_output().expect("wait")
    }

    fn write_exec(path: &Path, body: &str) {
        let _guard = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Two-space indented JSON in the shape `tailscale status --json
    /// --peers=false` prints, with the Self DNSName given.
    fn status_json(dns_names: &[&str]) -> String {
        let mut s = String::from(
            "{\n  \"Version\": \"1.2.3\",\n  \"BackendState\": \"Running\",\n  \"TailscaleIPs\": [\n    \"100.64.0.10\"\n  ],\n  \"Self\": {\n    \"ID\": \"n1\",\n    \"HostName\": \"ninja-admin\",\n",
        );
        for d in dns_names {
            s.push_str(&format!("    \"DNSName\": \"{d}\",\n"));
        }
        s.push_str(
            "    \"OS\": \"linux\"\n  },\n  \"MagicDNSSuffix\": \"example-tailnet.ts.net\",\n  \"CurrentTailnet\": {\n    \"Name\": \"example\",\n    \"MagicDNSSuffix\": \"example-tailnet.ts.net\",\n    \"MagicDNSEnabled\": true\n  },\n  \"CertDomains\": [\n    \"ninja-admin.example-tailnet.ts.net\"\n  ]\n}\n",
        );
        s
    }

    /// A scratch directory with fake commands first on PATH. Each fake appends
    /// its name and arguments to `log`.
    struct Sandbox {
        dir: PathBuf,
        bin: PathBuf,
        root: PathBuf,
        log: PathBuf,
        status: PathBuf,
    }

    impl Sandbox {
        fn new(name: &str, fakes: &[&str]) -> Sandbox {
            let dir = common::test_dir(name);
            let bin = dir.join("bin");
            let root = dir.join("root");
            fs::create_dir_all(&bin).unwrap();
            fs::create_dir_all(&root).unwrap();
            fs::create_dir_all(dir.join("tmp")).unwrap();
            let log = dir.join("fake.log");
            let status = dir.join("status.json");
            fs::write(&status, status_json(&[&format!("{NAME}.")])).unwrap();
            for f in fakes {
                let body = match *f {
                    "tailscale" => "#!/bin/sh\necho \"tailscale $*\" >> \"$FAKE_LOG\"\ncase \"$*\" in\n  'ip -4') echo 100.64.0.10 ;;\n  'status --json --peers=false') cat \"$FAKE_STATUS\" ;;\n  *) exit 1 ;;\nesac\n".to_string(),
                    other => format!("#!/bin/sh\necho \"{other} $*\" >> \"$FAKE_LOG\"\n"),
                };
                write_exec(&bin.join(f), &body);
            }
            Sandbox {
                dir,
                bin,
                root,
                log,
                status,
            }
        }

        fn install_fakes(name: &str) -> Sandbox {
            Sandbox::new(
                name,
                &[
                    "apt-get",
                    "useradd",
                    "userdel",
                    "curl",
                    "sshd",
                    "visudo",
                    "tailscale",
                    "systemctl",
                ],
            )
        }

        /// The install fakes, and fakes for what only a real run may call, so a
        /// call that should have been skipped is logged and runs nothing.
        fn domain_fakes(name: &str) -> Sandbox {
            Sandbox::new(
                name,
                &[
                    "apt-get",
                    "useradd",
                    "userdel",
                    "curl",
                    "sshd",
                    "visudo",
                    "tailscale",
                    "systemctl",
                    "certbot",
                    "nginx",
                    "sysctl",
                ],
            )
        }

        /// Runs install-hub.sh under the test root with `input` on stdin.
        fn install_with(&self, args: &[&str], input: &str) -> Output {
            let mut c = self.command(INSTALL);
            c.env("NINJA_ADMIN_INSTALL_ROOT", &self.root).args(args);
            run_with_input(&mut c, input)
        }

        fn command(&self, script: &str) -> Command {
            let mut c = Command::new("sh");
            c.arg(root().join(script))
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", self.bin.display()))
                .env("TMPDIR", self.dir.join("tmp"))
                .env("FAKE_LOG", &self.log)
                .env("FAKE_STATUS", &self.status)
                .current_dir(&self.dir);
            c
        }

        fn install(&self, args: &[&str]) -> Output {
            let mut c = self.command(INSTALL);
            c.env("NINJA_ADMIN_INSTALL_ROOT", &self.root).args(args);
            c.run()
        }

        fn log(&self) -> Vec<String> {
            fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        fn set_status(&self, dns: &[&str]) {
            fs::write(&self.status, status_json(dns)).unwrap();
        }

        fn etc(&self) -> PathBuf {
            self.root.join("etc/ninja-admin")
        }
    }

    fn mode(p: &Path) -> u32 {
        fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    fn is_empty(dir: &Path) -> bool {
        fs::read_dir(dir).unwrap().next().is_none()
    }

    #[test]
    fn install_from_a_umask_077_shell_gives_the_same_modes() {
        let sb = Sandbox::install_fakes("deploy_umask_077");
        write_exec(
            &sb.bin.join("systemctl"),
            "#!/bin/sh\necho \"systemctl $*\" >> \"$FAKE_LOG\"\numask >> \"$FAKE_LOG.umask\"\n",
        );
        let check = |o: &Output| {
            assert_eq!(o.status.code(), Some(0), "{}", text(o));
            assert_eq!(mode(&sb.etc()), 0o750);
            assert_eq!(mode(&sb.etc().join("hub.toml")), 0o640);
            assert_eq!(mode(&sb.etc().join("env")), 0o600);
            let unit = sb.root.join("etc/systemd/system/ninja-admin-hub.service");
            assert_eq!(mode(&unit), 0o644);
        };
        let o = {
            let mut w = Command::new("sh");
            w.args(["-c", "umask 077 && exec sh \"$@\""])
                .arg("sh")
                .arg(root().join(INSTALL))
                .args(["--deploy-key", KEY])
                .env_clear()
                .env("PATH", format!("{}:/usr/bin:/bin", sb.bin.display()))
                .env("TMPDIR", sb.dir.join("tmp"))
                .env("FAKE_LOG", &sb.log)
                .env("FAKE_STATUS", &sb.status)
                .env("NINJA_ADMIN_INSTALL_ROOT", &sb.root)
                .current_dir(&sb.dir);
            w.run()
        };
        check(&o);
        let rec = fs::read_to_string(sb.dir.join("fake.log.umask")).expect("umask record");
        let masks: Vec<&str> = rec.lines().collect();
        assert!(masks.len() >= 2, "{masks:?}");
        assert!(masks.iter().all(|m| *m == "0022"), "{masks:?}");

        // Control: the same modes without the wrapper.
        let sb2 = Sandbox::install_fakes("deploy_umask_control");
        let o = sb2.install(&["--deploy-key", KEY]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert_eq!(mode(&sb2.etc()), 0o750);
        assert_eq!(mode(&sb2.etc().join("hub.toml")), 0o640);
        assert_eq!(mode(&sb2.etc().join("env")), 0o600);
    }

    #[test]
    fn sh_accepts_both_scripts() {
        for s in SCRIPTS {
            let o = Command::new("sh").arg("-n").arg(root().join(s)).run();
            assert!(o.status.success(), "{s}: {}", text(&o));
        }
    }

    #[test]
    fn both_scripts_answer_help_with_exit_0() {
        let sb = Sandbox::install_fakes("deploy_help");
        let o = sb.command(INSTALL).arg("--help").run();
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(out.contains("Usage:") && out.contains("--deploy-key"));
        assert!(!out.contains("set -eu"));
        let o = sb.command(PROXMOX).arg("-h").run();
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(out.contains("Usage:") && out.contains("--template-storage"));
        assert!(!out.contains("shellcheck"));
        assert!(!sb.log.exists());
    }

    #[test]
    fn install_refuses_a_bad_hostname_and_writes_nothing() {
        let sb = Sandbox::install_fakes("deploy_bad_hostname");
        let long = "a".repeat(64);
        for bad in ["", "Bad", "-x", "x-", "a_b", "a.b", long.as_str()] {
            let o = sb.install(&["--hostname", bad, "--deploy-key", KEY]);
            assert_eq!(o.status.code(), Some(2), "{bad:?}: {}", text(&o));
            assert!(
                String::from_utf8_lossy(&o.stderr).contains("--hostname"),
                "{bad:?}"
            );
            assert!(is_empty(&sb.root), "{bad:?}");
            assert!(!sb.log.exists(), "{bad:?}");
        }
    }

    #[test]
    fn install_refuses_a_missing_or_malformed_deploy_key() {
        let sb = Sandbox::install_fakes("deploy_bad_key");
        let o = sb.install(&[]);
        assert_eq!(o.status.code(), Some(2), "{}", text(&o));
        assert!(String::from_utf8_lossy(&o.stderr).contains("--deploy-key"));
        for bad in [
            "ssh-ed25519",
            "ssh-ed25519 ",
            "command=\"x\" ssh-ed25519 AAAAC3Nza ci",
            "ssh-dss AAAAC3Nza ci",
            "ssh-ed25519 AAAAC3Nza ci\nssh-ed25519 AAAAC3Nza ci",
        ] {
            let o = sb.install(&["--deploy-key", bad]);
            assert_eq!(o.status.code(), Some(2), "{bad:?}: {}", text(&o));
            assert!(!String::from_utf8_lossy(&o.stderr).is_empty());
            assert!(is_empty(&sb.root), "{bad:?}");
        }
        // A missing value, an unknown option and a bad test root.
        assert_eq!(sb.install(&["--deploy-key"]).status.code(), Some(2));
        assert_eq!(sb.install(&["--bogus"]).status.code(), Some(2));
        let o = sb
            .command(INSTALL)
            .env("NINJA_ADMIN_INSTALL_ROOT", sb.dir.join("missing"))
            .args(["--deploy-key", KEY])
            .run();
        assert_eq!(o.status.code(), Some(2), "{}", text(&o));
        assert!(!sb.log.exists());
    }

    #[test]
    fn github_app_alone_is_not_refused_for_a_missing_key() {
        // No env file: it stops with exit 1 before any prompt, and writes nothing.
        let sb = Sandbox::install_fakes("deploy_github_alone");
        let o = sb.install(&["--github-app"]);
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(text(&o).contains("does not exist"));
        assert!(!sb.etc().exists());
        assert!(!sb.log.exists());
        // But not together with --uninstall.
        let o = sb.install(&["--github-app", "--uninstall"]);
        assert_eq!(o.status.code(), Some(2));
    }

    #[test]
    fn proxmox_setup_refuses_bad_arguments_before_touching_anything() {
        let sb = Sandbox::new("deploy_proxmox_bad", &["pct", "pveam", "pvesh"]);
        let long = "a".repeat(64);
        let cases: Vec<Vec<&str>> = vec![
            vec![],
            vec!["--deploy-key", "ssh-ed25519"],
            vec!["--deploy-key", "command=\"x\" ssh-ed25519 AAAAC3Nza ci"],
            vec!["--deploy-key", KEY, "--hostname", "Bad"],
            vec!["--deploy-key", KEY, "--hostname", &long],
            vec!["--deploy-key", KEY, "--id", "12a"],
            vec!["--deploy-key", KEY, "--memory", "lots"],
            vec!["--deploy-key", KEY, "--disk", ""],
            vec!["--deploy-key", KEY, "--ip", "somewhere"],
            vec!["--deploy-key", KEY, "--bridge", "a b"],
            vec!["--deploy-key", KEY, "--bogus"],
            vec!["--deploy-key"],
            vec!["--deploy-key", KEY, "--domain", ""],
            vec!["--deploy-key", KEY, "--domain", "Admin.example.com"],
            vec!["--deploy-key", KEY, "--domain", "localhost"],
            vec!["--deploy-key", KEY, "--domain", "a.example-tailnet.ts.net"],
            vec!["--deploy-key", KEY, "--domain", "100.64.0.10"],
            vec!["--deploy-key", KEY, "--email", "me@example.com"],
            vec![
                "--deploy-key",
                KEY,
                "--domain",
                "admin.example.com",
                "--email",
                "x y@example.com",
            ],
            vec![
                "--deploy-key",
                KEY,
                "--domain",
                "admin.example.com",
                "--email",
                "-x@example.com",
            ],
            vec![
                "--deploy-key",
                KEY,
                "--domain",
                "admin.example.com",
                "--email",
                "nobody",
            ],
            vec!["--deploy-key", KEY, "--domain"],
        ];
        for args in cases {
            let o = sb.command(PROXMOX).args(&args).run();
            assert_eq!(o.status.code(), Some(2), "{args:?}: {}", text(&o));
            assert!(!String::from_utf8_lossy(&o.stderr).is_empty(), "{args:?}");
            assert!(!sb.log.exists(), "{args:?}");
        }
    }

    #[test]
    fn install_writes_a_config_the_hub_accepts() {
        let sb = Sandbox::install_fakes("deploy_render");
        let o = sb.install(&["--deploy-key", KEY]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let out = String::from_utf8_lossy(&o.stdout);
        assert!(
            out.lines()
                .next()
                .unwrap()
                .contains("NINJA_ADMIN_INSTALL_ROOT"),
            "{out}"
        );
        assert!(out.contains("readyz"));
        assert!(out.contains(&format!("https://{NAME}")));

        let etc = sb.etc();
        let cfg = etc.join("hub.toml");
        let env = etc.join("env");
        assert_eq!(mode(&cfg), 0o640);
        assert_eq!(mode(&env), 0o600);
        assert_eq!(mode(&etc), 0o750);
        for line in fs::read_to_string(&env).unwrap().lines() {
            assert!(line.is_empty() || line.starts_with('#'), "{line}");
        }
        let unit = sb.root.join("etc/systemd/system/ninja-admin-hub.service");
        assert_eq!(
            fs::read_to_string(&unit).unwrap(),
            repo_file("deploy/ninja-admin-hub.service")
        );
        let sshd =
            fs::read_to_string(sb.root.join("etc/ssh/sshd_config.d/ninja-admin.conf")).unwrap();
        assert!(sshd.contains("AllowUsers deploy"));
        assert!(sshd.contains("PasswordAuthentication no"));

        let body = fs::read_to_string(&cfg).unwrap();
        assert!(!body.contains('@'), "{body}");
        for bad in ["0.0.0.0", "\"::", "[::]"] {
            assert!(!body.contains(bad), "{bad}");
        }
        for want in [
            "listen = \"127.0.0.1:8480\"".to_string(),
            "admin_listen = \"100.64.0.10:8481\"".to_string(),
            format!("rp_id = \"{NAME}\""),
            format!("origin = \"https://{NAME}\""),
            format!("hosts = [\"{NAME}\"]"),
        ] {
            assert!(body.contains(&want), "{want}\n{body}");
        }

        // Only tailscale and systemctl ran, and nothing was started.
        assert_eq!(
            sb.log(),
            [
                "tailscale ip -4",
                "tailscale status --json --peers=false",
                "systemctl daemon-reload",
                "systemctl enable ninja-admin-hub.service",
            ]
        );

        let o = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"))
            .env_clear()
            .arg("--check")
            .arg("--config")
            .arg(&cfg)
            .run();
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert!(
            String::from_utf8_lossy(&o.stdout).contains("sign-in configured"),
            "{}",
            text(&o)
        );
    }

    #[test]
    fn a_second_run_keeps_the_edited_config_and_env() {
        let sb = Sandbox::install_fakes("deploy_rerun");
        assert!(sb.install(&["--deploy-key", KEY]).status.success());
        let cfg = sb.etc().join("hub.toml");
        let env = sb.etc().join("env");
        fs::write(&cfg, "# edited by hand\n").unwrap();
        fs::write(&env, "NINJA_ADMIN_HUB_LOG=debug\n").unwrap();
        let o = sb.install(&["--deploy-key", KEY]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert_eq!(fs::read(&cfg).unwrap(), b"# edited by hand\n");
        assert_eq!(fs::read(&env).unwrap(), b"NINJA_ADMIN_HUB_LOG=debug\n");
        assert!(String::from_utf8_lossy(&o.stdout).contains("kept existing"));
    }

    #[test]
    fn a_tailnet_name_that_is_not_ts_net_stops_the_install() {
        for (n, names) in [
            ("a", vec!["ninja-admin.example.com."]),
            ("b", vec!["ninja-admin.ts.net.x."]),
            ("c", vec!["Ninja-Admin.example-tailnet.ts.net."]),
            ("d", vec![".ts.net."]),
            ("e", vec![""]),
            (
                "f",
                vec![
                    "ninja-admin.example-tailnet.ts.net.",
                    "other.example-tailnet.ts.net.",
                ],
            ),
            ("g", vec![]),
        ] {
            let sb = Sandbox::install_fakes(&format!("deploy_bad_name_{n}"));
            sb.set_status(&names);
            let o = sb.install(&["--deploy-key", KEY]);
            assert_eq!(o.status.code(), Some(1), "{names:?}: {}", text(&o));
            assert!(!String::from_utf8_lossy(&o.stderr).is_empty());
            assert!(!sb.etc().exists(), "{names:?}");
            assert_eq!(
                sb.log(),
                ["tailscale ip -4", "tailscale status --json --peers=false"]
            );
        }
    }

    #[test]
    fn a_name_with_a_suffix_is_used_as_read_with_a_warning() {
        let sb = Sandbox::install_fakes("deploy_renamed");
        sb.set_status(&["ninja-admin-1.example-tailnet.ts.net."]);
        let o = sb.install(&["--deploy-key", KEY]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert!(String::from_utf8_lossy(&o.stderr).contains("warning"));
        let body = fs::read_to_string(sb.etc().join("hub.toml")).unwrap();
        assert!(body.contains("rp_id = \"ninja-admin-1.example-tailnet.ts.net\""));
    }

    #[test]
    fn uninstall_keeps_the_config_and_state() {
        let sb = Sandbox::install_fakes("deploy_uninstall");
        assert!(sb.install(&["--deploy-key", KEY]).status.success());
        fs::remove_file(&sb.log).unwrap();
        let o = sb.install(&["--uninstall"]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert!(sb.etc().join("hub.toml").is_file());
        assert!(sb.etc().join("env").is_file());
        assert!(
            !sb.root
                .join("etc/systemd/system/ninja-admin-hub.service")
                .exists()
        );
        assert!(
            !sb.root
                .join("etc/ssh/sshd_config.d/ninja-admin.conf")
                .exists()
        );
        assert_eq!(
            sb.log(),
            [
                "systemctl disable --now ninja-admin-hub.service",
                "systemctl daemon-reload",
            ]
        );
    }

    /// Runs install-hub.sh's `set_env` on a fixture env file.
    fn run_set_env(name: &str, fixture: &str, calls: &[(&str, &str)]) -> (String, u32) {
        let dir = common::test_dir(name);
        let etc = dir.join("etc");
        fs::create_dir_all(&etc).unwrap();
        fs::write(etc.join("env"), fixture).unwrap();
        fs::set_permissions(etc.join("env"), fs::Permissions::from_mode(0o600)).unwrap();
        let script = repo_file(INSTALL);
        let start = script.find("set_env() {").expect("set_env");
        let end = start + script[start..].find("\n}\n").expect("end of set_env") + 3;
        let mut prog = format!(
            "set -eu\netc='{}'\ntmp_files=''\nreal() {{ return 1; }}\n{}\n",
            etc.display(),
            &script[start..end]
        );
        for (k, v) in calls {
            prog.push_str(&format!("set_env {k} \"{v}\"\n"));
        }
        let o = Command::new("sh")
            .arg("-c")
            .arg(&prog)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("TMPDIR", &dir)
            .run();
        assert!(o.status.success(), "{}", text(&o));
        assert!(!String::from_utf8_lossy(&o.stdout).contains("QUJD"));
        let left: Vec<_> = fs::read_dir(&etc)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["env"], "no temporary file is left behind");
        (
            fs::read_to_string(etc.join("env")).unwrap(),
            mode(&etc.join("env")),
        )
    }

    #[test]
    fn set_env_replaces_commented_and_set_lines_and_keeps_the_mode() {
        let fixture = "# header\n# NINJA_ADMIN_HUB_GITHUB_CLIENT_ID=<APP_CLIENT_ID>\nNINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID=1\n# NINJA_ADMIN_HUB_LOG=info\n";
        let (out, m) = run_set_env(
            "deploy_set_env",
            fixture,
            &[
                ("NINJA_ADMIN_HUB_GITHUB_CLIENT_ID", "Iv1.abc"),
                ("NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID", "42"),
                ("NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64", "QUJD+/=="),
            ],
        );
        assert_eq!(m, 0o600);
        assert_eq!(
            out,
            "# header\nNINJA_ADMIN_HUB_GITHUB_CLIENT_ID=Iv1.abc\nNINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID=42\n# NINJA_ADMIN_HUB_LOG=info\nNINJA_ADMIN_HUB_GITHUB_APP_KEY_B64=QUJD+/==\n"
        );
        // A second call replaces the line it wrote rather than adding another.
        let (out, _) = run_set_env(
            "deploy_set_env_twice",
            &out,
            &[("NINJA_ADMIN_HUB_GITHUB_CLIENT_ID", "other")],
        );
        assert_eq!(out.matches("GITHUB_CLIENT_ID=").count(), 1);
        assert!(out.contains("CLIENT_ID=other\n"));
    }

    const DOMAIN: &str = "admin.example.com";
    const CF_TOKEN: &str = "made-up-cloudflare-token-0000000000";

    /// Every regular file under `dir`, with its path.
    fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap() {
            let path = e.unwrap().path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                files_under(&path, out);
            } else if meta.is_file() {
                out.push(path);
            }
        }
    }

    fn assert_token_only_in_the_ini(sb: &Sandbox, token: &str) {
        let mut all = Vec::new();
        files_under(&sb.dir, &mut all);
        assert!(!all.is_empty());
        for f in all {
            let body = fs::read(&f).unwrap();
            let found = body.windows(token.len()).any(|w| w == token.as_bytes());
            if f.ends_with("root/root/.secrets/cloudflare.ini") {
                assert!(found, "{}", f.display());
            } else {
                assert!(!found, "{} holds the token", f.display());
            }
        }
    }

    #[test]
    fn install_with_a_domain_renders_nginx_and_the_secret_files() {
        let sb = Sandbox::domain_fakes("deploy_domain");
        let input = format!("{CF_TOKEN}\n");
        let o = sb.install_with(
            &[
                "--deploy-key",
                KEY,
                "--domain",
                DOMAIN,
                "--email",
                "me@example.com",
            ],
            &input,
        );
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let all = text(&o);
        assert!(!all.contains(CF_TOKEN));
        assert!(all.contains(&format!("https://{DOMAIN}")));
        assert!(all.contains(&format!(
            "Create a DNS record {DOMAIN} A 100.64.0.10, DNS only, before opening it."
        )));
        assert!(!all.contains(NAME));

        let cfg = sb.etc().join("hub.toml");
        let body = fs::read_to_string(&cfg).unwrap();
        for want in [
            format!("rp_id = \"{DOMAIN}\""),
            format!("origin = \"https://{DOMAIN}\""),
            format!("hosts = [\"{DOMAIN}\"]"),
            "admin_listen = \"100.64.0.10:8481\"".to_string(),
        ] {
            assert!(body.contains(&want), "{want}\n{body}");
        }
        let o = Command::new(env!("CARGO_BIN_EXE_ninja-admin-hub"))
            .env_clear()
            .arg("--check")
            .arg("--config")
            .arg(&cfg)
            .run();
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));

        let site_path = sb.root.join("etc/nginx/sites-available/ninja-admin");
        let site = fs::read_to_string(&site_path).unwrap();
        assert_eq!(mode(&site_path), 0o644);
        let lines: Vec<&str> = site.lines().map(str::trim).collect();
        let listens: Vec<&&str> = lines.iter().filter(|l| l.starts_with("listen")).collect();
        assert_eq!(listens.len(), 2);
        assert_eq!(
            lines
                .iter()
                .filter(|l| **l == "listen 100.64.0.10:443 ssl http2 default_server;")
                .count(),
            1
        );
        assert_eq!(
            lines
                .iter()
                .filter(|l| **l == "listen 100.64.0.10:443 ssl http2;")
                .count(),
            1
        );
        for want in [
            "ssl_reject_handshake on;".to_string(),
            format!("server_name {DOMAIN};"),
            format!("ssl_certificate /etc/letsencrypt/live/{DOMAIN}/fullchain.pem;"),
            format!("ssl_certificate_key /etc/letsencrypt/live/{DOMAIN}/privkey.pem;"),
            "ssl_protocols TLSv1.2 TLSv1.3;".to_string(),
            "proxy_pass http://127.0.0.1:8480;".to_string(),
            "proxy_http_version 1.1;".to_string(),
            "proxy_set_header Host $host;".to_string(),
            "proxy_set_header Connection \"\";".to_string(),
            "proxy_buffering off;".to_string(),
            "proxy_read_timeout 1h;".to_string(),
        ] {
            assert!(lines.contains(&want.as_str()), "{want}");
        }
        for bad in [
            "X-Forwarded",
            "Forwarded",
            "X-Real-IP",
            ":80",
            "@",
            "[::]",
            "0.0.0.0",
        ] {
            assert!(!site.contains(bad), "{bad}");
        }
        let link = sb.root.join("etc/nginx/sites-enabled/ninja-admin");
        assert_eq!(
            fs::read_link(&link).unwrap(),
            PathBuf::from("/etc/nginx/sites-available/ninja-admin")
        );
        assert!(!sb.root.join("etc/nginx/sites-enabled/default").exists());

        let sysctl = sb.root.join("etc/sysctl.d/60-ninja-admin.conf");
        assert_eq!(
            fs::read_to_string(&sysctl).unwrap(),
            "net.ipv4.ip_nonlocal_bind = 1\n"
        );
        assert_eq!(mode(&sysctl), 0o644);
        let hook = sb
            .root
            .join("etc/letsencrypt/renewal-hooks/deploy/reload-nginx");
        assert_eq!(
            fs::read_to_string(&hook).unwrap(),
            "#!/bin/sh\nsystemctl reload nginx\n"
        );
        assert_eq!(mode(&hook), 0o755);
        let secrets = sb.root.join("root/.secrets");
        let ini = secrets.join("cloudflare.ini");
        assert_eq!(mode(&secrets), 0o700);
        assert_eq!(mode(&ini), 0o600);
        assert_eq!(
            fs::read_to_string(&ini).unwrap(),
            format!("dns_cloudflare_api_token = {CF_TOKEN}\n")
        );
        let left: Vec<_> = fs::read_dir(&secrets)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(left, ["cloudflare.ini"]);

        // Only what the install already ran: no certbot, nginx, sysctl or serve call.
        assert_eq!(
            sb.log(),
            [
                "tailscale ip -4",
                "systemctl daemon-reload",
                "systemctl enable ninja-admin-hub.service",
            ]
        );
        assert_token_only_in_the_ini(&sb, CF_TOKEN);
    }

    #[test]
    fn a_rerun_keeps_the_token_file_and_does_not_ask() {
        let sb = Sandbox::domain_fakes("deploy_domain_rerun");
        let args = ["--deploy-key", KEY, "--domain", DOMAIN];
        let o = sb.install_with(&args, &format!("{CF_TOKEN}\n"));
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let ini = sb.root.join("root/.secrets/cloudflare.ini");
        let before = fs::read(&ini).unwrap();
        let o = sb.install(&args);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert!(!text(&o).contains("Cloudflare API token (input hidden)"));
        assert!(text(&o).contains("kept existing"));
        assert_eq!(fs::read(&ini).unwrap(), before);

        // A file that is too open is closed again, with the same bytes.
        fs::set_permissions(&ini, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(ini.parent().unwrap(), fs::Permissions::from_mode(0o755)).unwrap();
        let o = sb.install(&args);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert_eq!(mode(&ini), 0o600);
        assert_eq!(mode(ini.parent().unwrap()), 0o700);
        assert_eq!(fs::read(&ini).unwrap(), before);
        assert!(!text(&o).contains(CF_TOKEN));
    }

    #[test]
    fn a_bad_token_stops_before_anything_is_written() {
        for (n, input) in [
            ("short", "tooshort\n".to_string()),
            (
                "space",
                "made-up token with spaces 0000000000\n".to_string(),
            ),
            ("eof", String::new()),
            (
                "symbol",
                "made-up-cloudflare-token-00000$0000\n".to_string(),
            ),
            ("long", format!("{}\n", "a".repeat(201))),
        ] {
            let sb = Sandbox::domain_fakes(&format!("deploy_domain_token_{n}"));
            let o = sb.install_with(&["--deploy-key", KEY, "--domain", DOMAIN], &input);
            assert_eq!(o.status.code(), Some(1), "{n}: {}", text(&o));
            let out = text(&o);
            assert!(out.contains("Cloudflare token"), "{n}: {out}");
            let value = input.trim();
            if !value.is_empty() {
                assert!(!out.contains(value), "{n}");
            }
            assert!(!sb.etc().exists(), "{n}");
            assert!(!sb.root.join("root").exists(), "{n}");
            assert_eq!(sb.log(), ["tailscale ip -4"], "{n}");
        }
    }

    #[test]
    fn an_existing_hub_toml_is_never_edited_for_a_domain() {
        let sb = Sandbox::domain_fakes("deploy_domain_keeps_toml");
        assert!(sb.install(&["--deploy-key", KEY]).status.success());
        let cfg = sb.etc().join("hub.toml");
        let before = fs::read(&cfg).unwrap();
        let o = sb.install_with(
            &["--deploy-key", KEY, "--domain", DOMAIN],
            &format!("{CF_TOKEN}\n"),
        );
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert_eq!(fs::read(&cfg).unwrap(), before);
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        for want in [
            format!("  rp_id = \"{DOMAIN}\""),
            format!("  origin = \"https://{DOMAIN}\""),
            format!("  hosts = [\"{DOMAIN}\"]"),
        ] {
            assert!(out.lines().any(|l| l == want), "{want}\n{out}");
        }
        assert!(out.contains("--forget-passkeys"));
        assert!(out.contains("runuser -u ninja-admin --"));
        assert!(out.contains("--check --config"));
        assert!(
            sb.root
                .join("etc/nginx/sites-available/ninja-admin")
                .is_file()
        );
        assert!(!text(&o).contains(CF_TOKEN));

        // When it already names the domain, only "kept existing" is said.
        fs::write(
            &cfg,
            fs::read_to_string(&cfg).unwrap().replace(NAME, DOMAIN),
        )
        .unwrap();
        let o = sb.install(&["--deploy-key", KEY, "--domain", DOMAIN]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(out.contains("kept existing"));
        assert!(!out.contains("--forget-passkeys"));
    }

    #[test]
    fn domain_alone_needs_an_installed_hub_toml_and_changes_only_nginx() {
        let sb = Sandbox::domain_fakes("deploy_domain_alone_missing");
        let o = sb.install_with(&["--domain", DOMAIN], &format!("{CF_TOKEN}\n"));
        assert_eq!(o.status.code(), Some(1), "{}", text(&o));
        assert!(is_empty(&sb.root));
        assert!(!sb.log.exists());

        let sb = Sandbox::domain_fakes("deploy_domain_alone");
        assert!(sb.install(&["--deploy-key", KEY]).status.success());
        let cfg = sb.etc().join("hub.toml");
        let (toml, env) = (
            fs::read(&cfg).unwrap(),
            fs::read(sb.etc().join("env")).unwrap(),
        );
        fs::remove_file(&sb.log).unwrap();
        let o = sb.install_with(&["--domain", DOMAIN], &format!("{CF_TOKEN}\n"));
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        assert_eq!(fs::read(&cfg).unwrap(), toml);
        assert_eq!(fs::read(sb.etc().join("env")).unwrap(), env);
        assert_eq!(sb.log(), ["tailscale ip -4"]);
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(out.contains(&format!(
            "Create a DNS record {DOMAIN} A 100.64.0.10, DNS only"
        )));
        assert!(out.contains("systemctl restart ninja-admin-hub"));
        assert!(
            sb.root.join("etc/nginx/sites-enabled/ninja-admin").exists()
                || fs::symlink_metadata(sb.root.join("etc/nginx/sites-enabled/ninja-admin"))
                    .is_ok()
        );
        assert_token_only_in_the_ini(&sb, CF_TOKEN);
    }

    #[test]
    fn bad_domains_and_emails_are_usage_errors_that_write_nothing() {
        let sb = Sandbox::domain_fakes("deploy_domain_bad");
        let long_label = format!("{}.example.com", "a".repeat(64));
        let many = format!("{}.com", "a.".repeat(130));
        let cases: Vec<Vec<&str>> = vec![
            vec!["--domain", ""],
            vec!["--domain", "Admin.example.com"],
            vec!["--domain", "localhost"],
            vec!["--domain", "admin.example-tailnet.ts.net"],
            vec!["--domain", "ts.net"],
            vec!["--domain", "a..b"],
            vec!["--domain", "-a.example.com"],
            vec!["--domain", "a-.example.com"],
            vec!["--domain", ".example.com"],
            vec!["--domain", "example.com."],
            vec!["--domain", "100.64.0.10"],
            vec!["--domain", "a_b.example.com"],
            vec!["--domain", &long_label],
            vec!["--domain", &many],
            vec!["--domain"],
            vec!["--email", "me@example.com"],
            vec!["--domain", DOMAIN, "--email", ""],
            vec!["--domain", DOMAIN, "--email", "me example@example.com"],
            vec!["--domain", DOMAIN, "--email", "-me@example.com"],
            vec![
                "--domain",
                DOMAIN,
                "--email",
                "me@example.com\nother@example.com",
            ],
            vec!["--domain", DOMAIN, "--email", "nobody"],
            vec!["--domain", DOMAIN, "--uninstall"],
            vec!["--domain", DOMAIN, "--github-app"],
        ];
        for extra in cases {
            for with_key in [true, false] {
                let mut args = extra.clone();
                if with_key {
                    args.extend(["--deploy-key", KEY]);
                }
                // With the key, --github-app is allowed together with --domain.
                if with_key && args.contains(&"--github-app") {
                    continue;
                }
                let o = sb.install_with(&args, &format!("{CF_TOKEN}\n"));
                assert_eq!(o.status.code(), Some(2), "{args:?}: {}", text(&o));
                assert!(!text(&o).contains(CF_TOKEN));
                assert!(is_empty(&sb.root), "{args:?}");
                assert!(!sb.log.exists(), "{args:?}");
            }
        }
    }

    #[test]
    fn without_a_domain_no_domain_file_is_made() {
        let sb = Sandbox::domain_fakes("deploy_no_domain");
        let o = sb.install(&["--deploy-key", KEY]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        for gone in ["etc/nginx", "etc/sysctl.d", "etc/letsencrypt", "root"] {
            assert!(!sb.root.join(gone).exists(), "{gone}");
        }
        let want = repo_file("deploy/hub.toml.template")
            .replace("@TAILNET_IPV4@", "100.64.0.10")
            .replace("@TAILNET_NAME@", NAME);
        assert_eq!(fs::read_to_string(sb.etc().join("hub.toml")).unwrap(), want);
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(!out.contains("DNS record"));
        assert!(out.contains(&format!("5. open https://{NAME} and register")));
        assert_eq!(
            sb.log(),
            [
                "tailscale ip -4",
                "tailscale status --json --peers=false",
                "systemctl daemon-reload",
                "systemctl enable ninja-admin-hub.service",
            ]
        );
    }

    #[test]
    fn uninstall_names_what_the_domain_setup_left() {
        let sb = Sandbox::domain_fakes("deploy_uninstall_domain");
        let o = sb.install_with(
            &["--deploy-key", KEY, "--domain", DOMAIN],
            &format!("{CF_TOKEN}\n"),
        );
        assert!(o.status.success(), "{}", text(&o));
        // certbot is skipped under a test root, so make what it would have made.
        fs::create_dir_all(sb.root.join("etc/letsencrypt/live").join(DOMAIN)).unwrap();
        let o = sb.install(&["--uninstall"]);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let out = String::from_utf8_lossy(&o.stdout).to_string();
        assert!(out.contains("nginx site"));
        assert!(out.contains("certbot delete"));
        assert!(out.contains(&format!("--cert-name {DOMAIN}")));
        assert!(!out.contains("<DOMAIN>"));
        assert!(out.contains("cloudflare.ini"));
        assert!(!out.contains(CF_TOKEN));
    }

    #[test]
    fn the_installation_id_must_be_greater_than_zero() {
        let t = repo_file(INSTALL);
        assert!(t.contains("*[!0]*) ;;"));
        assert!(t.contains("must be greater than 0"));
    }

    #[test]
    fn uninstall_says_nothing_about_a_certificate_that_is_not_the_sites() {
        let sb = Sandbox::domain_fakes("deploy_uninstall_other_cert");
        let o = sb.install_with(
            &["--deploy-key", KEY, "--domain", DOMAIN],
            &format!("{CF_TOKEN}\n"),
        );
        assert!(o.status.success(), "{}", text(&o));
        // A live directory for another domain only.
        fs::create_dir_all(sb.root.join("etc/letsencrypt/live/other.example.org")).unwrap();
        let quiet = |sb: &Sandbox, why: &str| {
            let o = sb.install(&["--uninstall"]);
            assert_eq!(o.status.code(), Some(0), "{why}: {}", text(&o));
            let out = String::from_utf8_lossy(&o.stdout).to_lowercase();
            assert!(!out.contains("certbot delete"), "{why}: {out}");
            assert!(!out.contains("certificate"), "{why}: {out}");
        };
        quiet(&sb, "another domain's directory");

        // The site file names a domain that fails the domain check.
        let site = sb.root.join("etc/nginx/sites-available/ninja-admin");
        fs::write(&site, "server {\n    server_name ../x;\n}\n").unwrap();
        fs::create_dir_all(sb.root.join("etc/letsencrypt/x")).unwrap();
        quiet(&sb, "a bad server_name");

        // The site file is gone.
        fs::remove_file(&site).unwrap();
        fs::create_dir_all(sb.root.join("etc/letsencrypt/live").join(DOMAIN)).unwrap();
        quiet(&sb, "no site file");
    }

    #[test]
    fn github_app_reads_the_pem_path_at_a_visible_prompt() {
        const CLIENT: &str = "Iv1.testclientid";
        const INSTALLATION: &str = "987654321012";
        let sb = Sandbox::install_fakes("deploy_github_visible_pem");
        let o = sb.install(&["--deploy-key", KEY]);
        assert!(o.status.success(), "{}", text(&o));
        let pem = sb.dir.join("fake-app-key.pem");
        fs::write(&pem, "FAKE PRIVATE KEY for tests\nnot a real key\n").unwrap();
        let input = format!("{CLIENT}\n{INSTALLATION}\n{}\n", pem.display());
        let o = sb.install_with(&["--github-app"], &input);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(err.contains("Path to the App's PEM key file: "), "{err}");
        assert!(!err.contains("PEM key file (input hidden)"), "{err}");
        assert!(
            err.contains("GitHub App client ID (input hidden): "),
            "{err}"
        );
        assert!(
            err.contains("GitHub App installation ID (input hidden): "),
            "{err}"
        );

        let env_path = sb.etc().join("env");
        assert_eq!(mode(&env_path), 0o600);
        let env = fs::read_to_string(&env_path).unwrap();
        let b64 = Command::new("sh")
            .arg("-c")
            .arg("base64 -w0 < \"$1\"")
            .arg("sh")
            .arg(&pem)
            .run();
        let b64 = String::from_utf8_lossy(&b64.stdout).to_string();
        assert!(!b64.is_empty());
        assert!(env.contains(&format!("NINJA_ADMIN_HUB_GITHUB_CLIENT_ID={CLIENT}\n")));
        assert!(env.contains(&format!(
            "NINJA_ADMIN_HUB_GITHUB_INSTALLATION_ID={INSTALLATION}\n"
        )));
        assert!(env.contains(&format!("NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64={b64}\n")));
        let all = text(&o);
        for v in [CLIENT, INSTALLATION, b64.as_str()] {
            assert!(!all.contains(v), "a value was printed: {v}");
        }
    }

    #[test]
    fn github_app_trims_a_pasted_pem_path() {
        const CLIENT: &str = "Iv1.testclientid";
        const INSTALLATION: &str = "987654321012";
        let sb = Sandbox::install_fakes("deploy_github_trim_pem");
        let o = sb.install(&["--deploy-key", KEY]);
        assert!(o.status.success(), "{}", text(&o));
        let pem = sb.dir.join("fake-app-key.pem");
        fs::write(&pem, "FAKE PRIVATE KEY for tests\nnot a real key\n").unwrap();
        let input = format!("{CLIENT}\n{INSTALLATION}\n  {} \t\r\n", pem.display());
        let o = sb.install_with(&["--github-app"], &input);
        assert_eq!(o.status.code(), Some(0), "{}", text(&o));
        let err = String::from_utf8_lossy(&o.stderr).to_string();
        assert!(!err.contains("that is not a readable file"), "{err}");
        let env = fs::read_to_string(sb.etc().join("env")).unwrap();
        let b64 = Command::new("sh")
            .arg("-c")
            .arg("base64 -w0 < \"$1\"")
            .arg("sh")
            .arg(&pem)
            .run();
        let b64 = String::from_utf8_lossy(&b64.stdout).to_string();
        assert!(!b64.is_empty());
        assert!(env.contains(&format!("NINJA_ADMIN_HUB_GITHUB_APP_KEY_B64={b64}\n")));
    }
}
