use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use hub::build_info::{COMMIT, VERSION, version_line};
use hub::config::Config;
use hub::secrets::Secrets;

const DEFAULT_CONFIG: &str = "/etc/ninja-admin/hub.toml";
const USAGE: &str =
    "usage: ninja-admin-hub [--config <path>] [--check] [--forget-passkeys] [--version] [--help]";

struct Args {
    config: PathBuf,
    check: bool,
    forget_passkeys: bool,
}

enum Parsed {
    Run(Args),
    Version,
    Help,
}

fn parse_args(args: impl Iterator<Item = String>) -> Result<Parsed, String> {
    let mut config = PathBuf::from(DEFAULT_CONFIG);
    let mut check = false;
    let mut forget_passkeys = false;
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--version" | "-V" => return Ok(Parsed::Version),
            "--help" | "-h" => return Ok(Parsed::Help),
            "--check" => check = true,
            "--forget-passkeys" => forget_passkeys = true,
            "--config" => {
                config = PathBuf::from(args.next().ok_or("--config needs a path")?);
            }
            other => match other.strip_prefix("--config=") {
                Some(path) => config = PathBuf::from(path),
                None => return Err(unknown_argument(other)),
            },
        }
    }
    Ok(Parsed::Run(Args {
        config,
        check,
        forget_passkeys,
    }))
}

/// The refusal for an argument that is not known. Only a flag's name is
/// echoed, never a value: a token passed by mistake must not reach the log.
fn unknown_argument(arg: &str) -> String {
    if arg.starts_with('-') {
        let name = arg.split_once('=').map_or(arg, |(name, _)| name);
        format!("unknown argument `{name}`")
    } else {
        "unexpected argument (not shown)".to_string()
    }
}

fn fail(message: &str) -> ExitCode {
    eprintln!("ninja-admin-hub: {message}");
    ExitCode::from(2)
}

fn init_logging() {
    let level = std::env::var("NINJA_ADMIN_HUB_LOG")
        .ok()
        .and_then(|v| v.parse::<tracing::Level>().ok())
        .unwrap_or(tracing::Level::INFO);
    tracing_subscriber::fmt()
        .with_max_level(level)
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .without_time()
        .init();
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(Parsed::Version) => {
            println!("{}", version_line(VERSION, COMMIT));
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Run(a)) => a,
        Err(e) => return fail(&format!("{e}\n{USAGE}")),
    };
    let config = match Config::load(&args.config) {
        Ok(c) => c,
        Err(e) => return fail(&e),
    };
    if args.forget_passkeys {
        return forget_passkeys(&config);
    }
    let mut secrets = match Secrets::from_env() {
        Ok(s) => s,
        Err(e) => return fail(&e.to_string()),
    };
    if let Err(e) = secrets.read_service_tokens_from_env(&config.services) {
        return fail(&e.to_string());
    }
    if args.check {
        let token = if secrets.read_token_set() {
            "set"
        } else {
            "unset"
        };
        let app = if secrets.github_app_set() {
            "set"
        } else {
            "unset"
        };
        let with_contract = config
            .services
            .iter()
            .filter(|s| s.admin_url.is_some())
            .count();
        let sign_in = if config.auth.is_some() {
            "configured"
        } else {
            "not configured"
        };
        let setup = if secrets.setup_code_set() {
            "set"
        } else {
            "unset"
        };
        let discord = if secrets.discord_webhook_set() {
            "set"
        } else {
            "unset"
        };
        let cloudflare_token = if secrets.cloudflare_token_set() {
            "set"
        } else {
            "unset"
        };
        let cloudflare_account = if config.cloudflare.is_some() {
            "set"
        } else {
            "unset"
        };
        let cloudflare_zones = config.cloudflare.as_ref().map_or(0, |c| c.zones.len());
        let signing_key = match secrets.signing_key() {
            Some(k) => format!("set ({})", k.fingerprint()),
            None => "unset".to_string(),
        };
        let tagger = if config.release_signing.is_some() {
            "set"
        } else {
            "unset"
        };
        println!(
            "config ok; admin read token {token}; GitHub App {app}; sign-in {sign_in}; setup code {setup}; {} services, {with_contract} with a contract; Discord webhook {discord}; Cloudflare token {cloudflare_token}; Cloudflare account {cloudflare_account}; Cloudflare zones {cloudflare_zones}; release signing key {signing_key}; release tagger {tagger}",
            config.services.len()
        );
        return ExitCode::SUCCESS;
    }
    init_logging();
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => return fail(&format!("cannot start the runtime: {e}")),
    };
    match runtime.block_on(run(config, secrets)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => fail(&e),
    }
}

/// Lost passkey: deletes every session and every passkey. It starts no
/// listener and prints counts only.
fn forget_passkeys(config: &Config) -> ExitCode {
    let db = match hub::db::Db::open(&config.storage.database) {
        Ok(d) => d,
        Err(e) => return fail(&e),
    };
    match db.forget_passkeys() {
        Ok((passkeys, sessions)) => {
            println!("removed {passkeys} passkeys and {sessions} sessions");
            ExitCode::SUCCESS
        }
        Err(e) => fail(&e),
    }
}

async fn shutdown_signal() {
    let ctrl_c = async {
        if tokio::signal::ctrl_c().await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    #[cfg(unix)]
    let term = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut s) => {
                s.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let term = std::future::pending::<()>();
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}

async fn bind(addr: SocketAddr) -> Result<tokio::net::TcpListener, String> {
    tokio::net::TcpListener::bind(addr)
        .await
        .map_err(|e| format!("cannot bind {addr}: {e}"))
}

async fn run(config: Config, secrets: Secrets) -> Result<(), String> {
    let mut hub = hub::startup(&config, &secrets)?;
    let (tx, rx) = tokio::sync::watch::channel(false);
    hub.start_background(rx.clone());
    let feed = hub.feed.clone();
    let public = bind(config.server.listen).await?;
    let admin = bind(config.server.admin_listen).await?;
    tokio::spawn(async move {
        shutdown_signal().await;
        feed.close();
        let _ = tx.send(true);
    });
    let serve = |listener, router, mut rx: tokio::sync::watch::Receiver<bool>| async move {
        axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                let _ = rx.wait_for(|stop| *stop).await;
            })
            .await
    };
    let (a, b) = tokio::join!(
        serve(public, hub.public, rx.clone()),
        serve(admin, hub.admin, rx)
    );
    a.map_err(|e| format!("main listener: {e}"))?;
    b.map_err(|e| format!("admin listener: {e}"))?;
    Ok(())
}
