//! `relay-server` binary.
//!
//! ```text
//! relay-server [-c server.cfg]                    run the server
//! relay-server [-c server.cfg] reset-token NAME   print a new token for NAME
//! ```
//! Ctrl-C stops the tick loop, tells scripts, and disconnects every player.
//! `reset-token` only touches the database (the server may be running).

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::mpsc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

use relay_lua::db::Database;
use relay_server::accounts;
use relay_server::config::ServerConfig;
use relay_server::identity;
use relay_server::logging;
use relay_server::server::Server;

const DEFAULT_CONFIG: &str = "server.cfg";

const USAGE: &str = "usage: relay-server [-c <server.cfg>] [reset-token <name>]";

enum Command {
    Run,
    ResetToken(String),
}

fn parse_args() -> Result<(PathBuf, Command), String> {
    let mut config = PathBuf::from(DEFAULT_CONFIG);
    let mut command = Command::Run;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => config = PathBuf::from(args.next().ok_or(USAGE)?),
            "reset-token" => command = Command::ResetToken(args.next().ok_or(USAGE)?),
            _ => return Err(USAGE.into()),
        }
    }
    Ok((config, command))
}

fn reset_token(cfg: &ServerConfig, name: &str) -> Result<(), String> {
    let db = Database::open(&cfg.db_path).map_err(|e| format!("{}: {e}", cfg.db_path))?;
    accounts::init(&db).map_err(|e| e.to_string())?;
    let token = accounts::reset_token(&db, name).map_err(|e| match e {
        accounts::LoginError::InvalidCredentials => format!("no account named {name}"),
        other => other.to_string(),
    })?;
    println!("new token for {name} (old one revoked; give it to the player for {name}.token):");
    println!("{token}");
    Ok(())
}

/// Operator commands typed on stdin, read on a thread so the tick never blocks.
fn console_lines() -> mpsc::Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::stdin().lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

fn serve(cfg: &ServerConfig) -> Result<(), String> {
    let mut server = Server::bind(cfg).map_err(|e| format!("bind failed: {e}"))?;
    println!(
        "{} - udp://{} - {} Hz, max {} players",
        cfg.name,
        server.local_addr().map_err(|e| e.to_string())?,
        cfg.tick_rate_hz,
        cfg.max_players
    );
    println!("server key: {}", identity::to_hex(&server.public_key()));
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed))
        .map_err(|e| format!("cannot install Ctrl-C handler: {e}"))?;
    relay_server::run(cfg, &mut server, &stop, &console_lines()).map_err(|e| e.to_string())?;
    println!("stopping: notifying players");
    server.shutdown(Instant::now());
    println!("stopped after {} ticks", server.tick_count());
    Ok(())
}

/// Relative `resources_dir` and `db_path` are taken relative to the config file.
fn resolve_paths(cfg: &mut ServerConfig, config_path: &std::path::Path) {
    let base = config_path.parent().unwrap_or(std::path::Path::new("."));
    for p in [&mut cfg.resources_dir, &mut cfg.db_path, &mut cfg.identity_key_path] {
        if !p.is_empty() && p.as_str() != ":memory:" && std::path::Path::new(p.as_str()).is_relative() {
            *p = base.join(p.as_str()).to_string_lossy().into_owned();
        }
    }
}

fn main() -> ExitCode {
    let result = parse_args().and_then(|(path, command)| {
        let mut cfg = ServerConfig::load(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        resolve_paths(&mut cfg, &path);
        logging::init(cfg.log_level);
        match command {
            Command::Run => serve(&cfg),
            Command::ResetToken(name) => reset_token(&cfg, &name),
        }
    });
    log::logger().flush();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}