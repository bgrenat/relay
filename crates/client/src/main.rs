//! `relay-client` — headless players for testing the server without the game.
//!
//! ```text
//! relay-client [--server ADDR] [--players N] [--seconds S]
//!              [--name NAME] [--profile DIR] [--server-key HEX]
//!              [--say TEXT] [--give UID AMOUNT] [--demo] [--spread METRES]
//! ```
//! `--spread` places players on circles of radius up to METRES, evenly over
//! the disc, instead of all on the same 20 m circle (load testing).
//! `--say` / `--give` are sent once by player 0 after it has logged in.
//! `--demo` runs 2 players: chat "Bonjour" from one to the other, then a
//! 1000 $ gift, and exits 0 on success, 1 on failure.
//!
//! Each player logs into account NAME (NAME_i with several players). The first
//! login creates the account and saves its token to DIR/NAME.token
//! (default .relay-client/); later runs with the same NAME reuse it, so the
//! account and its money persist. Without --name, a per-process name is used.

mod player;
mod walker;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use player::HeadlessPlayer;
use relay_protocol::EventArg;
use walker::Walker;

const DEFAULT_SERVER: &str = "127.0.0.1:41760";
const TICK_HZ: u32 = 30;
const DEMO_TIMEOUT: Duration = Duration::from_secs(10);
/// Spawn and walking circle; must stay inside the server's world radius.
const SPAWN: [f32; 3] = [0.0, 0.0, 16.0];
const WALK_RADIUS_M: f32 = 20.0;
const WALK_SPEED_MS: f32 = 3.0;
const DEFAULT_PROFILE_DIR: &str = ".relay-client";

#[derive(Debug, Default)]
struct Args {
    server: Option<SocketAddr>,
    players: usize,
    seconds: Option<u64>,
    say: Option<String>,
    give: Option<(i64, i64)>,
    demo: bool,
    /// Largest walking circle; 0 = everyone on the default one.
    spread: f32,
    name: Option<String>,
    profile: Option<PathBuf>,
    /// Refuse a server whose identity key differs.
    server_key: Option<[u8; 32]>,
}

/// Parses 64 hex digits.
fn parse_key(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut key = [0u8; 32];
    for (i, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(key)
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        players: 1,
        ..Args::default()
    };
    let mut it = std::env::args().skip(1);
    let bad = |what: &str| format!("invalid {what}");
    while let Some(flag) = it.next() {
        let mut val = || it.next().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--server" => a.server = Some(val()?.parse().map_err(|_| bad("--server"))?),
            "--players" => a.players = val()?.parse().map_err(|_| bad("--players"))?,
            "--seconds" => a.seconds = Some(val()?.parse().map_err(|_| bad("--seconds"))?),
            "--say" => a.say = Some(val()?),
            "--give" => {
                let uid = val()?.parse().map_err(|_| bad("--give UID"))?;
                let amount = val()?.parse().map_err(|_| bad("--give AMOUNT"))?;
                a.give = Some((uid, amount));
            }
            "--server-key" => a.server_key = Some(parse_key(&val()?).ok_or(bad("--server-key"))?),
            "--demo" => a.demo = true,
            "--spread" => a.spread = val()?.parse().map_err(|_| bad("--spread"))?,
            "--name" => a.name = Some(val()?),
            "--profile" => a.profile = Some(PathBuf::from(val()?)),
            other => return Err(format!("unknown argument {other}")),
        }
    }
    if a.demo {
        a.players = 2;
    }
    Ok(a)
}

/// Walking radius of player `i` out of `n`: uniform density over the disc
/// when `spread` exceeds the default radius.
fn walk_radius(i: usize, n: usize, spread: f32) -> f32 {
    let share = ((i as f32 + 0.5) / n.max(1) as f32).sqrt();
    WALK_RADIUS_M + (spread - WALK_RADIUS_M).max(0.0) * share
}

/// Account name of player `i` out of `n`.
fn account_name(base: Option<&str>, demo: bool, i: usize, n: usize) -> String {
    match base {
        Some(b) if n == 1 => b.to_string(),
        Some(b) => format!("{b}_{i}"),
        None if demo => format!("demo{}_{i}", std::process::id()),
        None => format!("player{}_{i}", std::process::id()),
    }
}

fn spawn_players(
    args: &Args,
    server: SocketAddr,
    now: Instant,
) -> Result<Vec<HeadlessPlayer>, String> {
    let n = args.players;
    let profile = args
        .profile
        .clone()
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PROFILE_DIR));
    (0..n)
        .map(|i| {
            let phase = i as f32 * std::f32::consts::TAU / n.max(1) as f32;
            let walker = Walker::new(SPAWN, walk_radius(i, n, args.spread), WALK_SPEED_MS, phase);
            let name = account_name(args.name.as_deref(), args.demo, i, n);
            HeadlessPlayer::connect(
                name,
                Path::new(&profile),
                server,
                args.server_key,
                walker,
                now,
            )
            .map_err(|e| e.to_string())
        })
        .collect()
}

fn has_event(p: &HeadlessPlayer, name: &str, pred: impl Fn(&[EventArg]) -> bool) -> bool {
    p.inbox().iter().any(|e| e.name == name && pred(&e.args))
}

/// Demo progress, advanced once per tick.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    /// Waiting for both uids.
    Uids,
    /// Waiting for the chat message.
    Chat,
    /// Waiting for the money.
    Money,
}

fn demo_step(
    stage: &mut Stage,
    ps: &mut [HeadlessPlayer],
    now: Instant,
) -> Result<Option<bool>, String> {
    let err = |e: relay_sdk::ClientError| e.to_string();
    match *stage {
        Stage::Uids if ps.iter().all(|p| p.uid().is_some()) => {
            ps[0]
                .trigger(
                    "relay:chat:send",
                    vec![EventArg::Str("Bonjour".into())],
                    now,
                )
                .map_err(err)?;
            *stage = Stage::Chat;
        }
        Stage::Chat
            if has_event(&ps[1], "relay:chat:message", |a| {
                a.get(1) == Some(&EventArg::Str("Bonjour".into()))
            }) =>
        {
            println!("CHECK chat: p1 received \"Bonjour\" from p0");
            let target = i64::from(ps[1].uid().unwrap_or_default());
            ps[0]
                .trigger(
                    "relay:money:give",
                    vec![EventArg::Int(target), EventArg::Int(1000)],
                    now,
                )
                .map_err(err)?;
            *stage = Stage::Money;
        }
        Stage::Money
            if has_event(&ps[1], "relay:money:received", |a| {
                a.get(1) == Some(&EventArg::Int(1000))
            }) =>
        {
            println!("CHECK money: p1 received 1000 $ from p0");
            return Ok(Some(true));
        }
        _ if ps
            .iter()
            .any(|p| has_event(p, "relay:money:error", |_| true)) =>
        {
            return Ok(Some(false));
        }
        _ => {}
    }
    Ok(None)
}

fn run(args: Args) -> Result<bool, String> {
    let server = args
        .server
        .unwrap_or_else(|| DEFAULT_SERVER.parse().expect("valid default"));
    let start = Instant::now();
    let mut players = spawn_players(&args, server, start)?;
    let interval = Duration::from_secs(1) / TICK_HZ;
    let dt = interval.as_secs_f32();
    let mut stage = Stage::Uids;
    let mut once_done = false;
    println!("{} player(s) -> udp://{server}", players.len());

    loop {
        let now = Instant::now();
        for p in &mut players {
            if !p.tick(now, dt).map_err(|e| e.to_string())? {
                return Ok(false);
            }
        }
        if args.demo {
            if let Some(ok) = demo_step(&mut stage, &mut players, now)? {
                return Ok(ok);
            }
            if now.duration_since(start) > DEMO_TIMEOUT {
                println!("demo timed out at stage {stage:?}");
                return Ok(false);
            }
        } else if !once_done && players.first().and_then(|p| p.uid()).is_some() {
            once_done = true;
            if let Some(text) = &args.say {
                players[0]
                    .trigger("relay:chat:send", vec![EventArg::Str(text.clone())], now)
                    .map_err(|e| e.to_string())?;
            }
            if let Some((uid, amount)) = args.give {
                let a = vec![EventArg::Int(uid), EventArg::Int(amount)];
                players[0]
                    .trigger("relay:money:give", a, now)
                    .map_err(|e| e.to_string())?;
            }
        }
        if args
            .seconds
            .is_some_and(|s| now.duration_since(start).as_secs() >= s)
        {
            return Ok(true);
        }
        std::thread::sleep(interval);
    }
}

fn main() -> ExitCode {
    match parse_args().and_then(run) {
        Ok(true) => {
            println!("OK");
            ExitCode::SUCCESS
        }
        Ok(false) => {
            println!("FAILED");
            ExitCode::FAILURE
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
