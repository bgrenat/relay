//! `relay-server` — dedicated logic server. Needs no game files.
//!
//! - [`config`]: `server.cfg` loader.
//! - [`validate`]: authoritative checks on client state.
//! - [`world`]: player registry with server-assigned ids.
//! - [`server`]: one tick (network in, validation, Lua scripts, broadcast),
//!   login and operator console.
//! - [`accounts`], [`identity`]: player accounts and server key.
//! - [`vehicles`], [`interest`]: vehicle ownership and area of interest.
//! - [`stats`], [`logging`]: performance summary and logs.
//! - [`tick`]: fixed-rate scheduler and watchdog.

pub mod accounts;
pub mod config;
pub mod identity;
pub mod interest;
pub mod logging;
pub mod profile;
pub mod schema;
pub mod stats;
pub mod vehicles;
pub mod server;
pub mod tick;
pub mod validate;
pub mod world;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use config::ServerConfig;
use server::Server;
use stats::Stats;
use tick::{TickClock, Watchdog};

/// Runs the tick loop until `stop` becomes true.
///
/// Each iteration sleeps until the next deadline, runs one [`Server::tick`],
/// and reports ticks whose work exceeded `cfg.watchdog_ms`.
pub fn run(
    cfg: &ServerConfig,
    server: &mut Server,
    stop: &AtomicBool,
    console: &Receiver<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut clock = TickClock::new(cfg.tick_rate_hz, Instant::now());
    let watchdog = Watchdog::new(cfg.watchdog_ms);
    let mut stats = Stats::new(Duration::from_secs(cfg.stats_interval_s), Instant::now());
    while !stop.load(Ordering::Relaxed) {
        std::thread::sleep(clock.until_next(Instant::now()));
        let started = Instant::now();
        for line in console.try_iter() {
            println!("{}", server.admin(&line, Instant::now()));
        }
        server.tick(started)?;
        if let Some(warning) = watchdog.check(server.tick_count(), started.elapsed()) {
            log::warn!("{warning}");
        }
        let spent = started.elapsed();
        if let Some(line) = stats.record(spent, Instant::now(), server.player_count(), server.bytes_sent()) {
            log::info!("{line}");
            log::info!("{}", server.take_profile().summary());
        }
        let skipped = clock.advance(Instant::now());
        if skipped > 0 {
            log::warn!("WATCHDOG: fell behind, skipped {skipped} ticks");
        }
    }
    Ok(())
}
