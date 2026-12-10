//! `server.cfg` loader.
//!
//! Format: `[section]` headers, `key = value` lines, `#` comments (full line
//! or after a value), values are numbers, booleans, `"strings"` or
//! `[ "lists", ... ]` (may span lines). Unknown keys are an error so typos
//! never silently fall back to defaults.

use std::path::Path;

use thiserror::Error;

/// Configuration errors, with the offending key or line.
#[derive(Debug, Error)]
pub enum ConfigError {
    /// File could not be read.
    #[error("cannot read config: {0}")]
    Io(#[from] std::io::Error),
    /// Line is not `key = value`, `[section]` or a comment.
    #[error("line {0}: syntax error")]
    Syntax(usize),
    /// Key not recognised.
    #[error("unknown key `{0}`")]
    UnknownKey(String),
    /// Value has the wrong type or is out of range.
    #[error("invalid value for `{key}`: {why}")]
    Invalid {
        /// Fully qualified key (`section.key`).
        key: String,
        /// What is wrong.
        why: &'static str,
    },
}

/// Every server setting. Defaults match the shipped `server.cfg`.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerConfig {
    /// Display name.
    pub name: String,
    /// Free-form game mode label.
    pub game_mode: String,
    /// Ticks per second (1..=240).
    pub tick_rate_hz: u32,
    /// UDP port.
    pub udp_port: u16,
    /// TCP port (may equal `udp_port`).
    pub tcp_port: u16,
    /// Maximum simultaneous players.
    pub max_players: usize,
    /// SQLite database path.
    pub db_path: String,
    /// World object budget.
    pub max_objects: usize,
    /// Active vehicle budget.
    pub max_vehicles: usize,
    /// Players receive only entities within this distance, metres; 0 = all.
    pub interest_radius: f32,
    /// Players closer than this are refreshed every tick, metres.
    pub near_radius: f32,
    /// At most this many of the closest players get the full rate.
    pub near_max_players: usize,
    /// Players closer than this get `mid_rate_hz`, further ones `far_rate_hz`.
    pub mid_radius: f32,
    /// At most this many players, after the near ones, get `mid_rate_hz`.
    pub mid_max_players: usize,
    /// Refreshes per second at middle distance.
    pub mid_rate_hz: u32,
    /// Refreshes per second far away.
    pub far_rate_hz: u32,
    /// Logins processed per tick; the rest wait for the next one.
    pub max_logins_per_tick: usize,
    /// Send datagrams from a dedicated thread.
    pub send_thread: bool,
    /// Maximum UDP datagram size in bytes.
    pub udp_broadcast_size: usize,
    /// Drop a silent player after this many ms.
    pub disconnect_timeout_ms: u64,
    /// Script events per second per player.
    pub max_events_per_second: u32,
    /// File holding the server identity key; empty = new key at every start.
    pub identity_key_path: String,
    /// Simultaneous sessions allowed from one IP address.
    pub max_sessions_per_ip: usize,
    /// Connection requests per second accepted from one IP address.
    pub max_handshakes_per_ip: u32,
    /// Maximum speed in m/s.
    pub max_vehicle_speed: f32,
    /// Maximum heading change in rad/s.
    pub max_turn_rate: f32,
    /// Horizontal radius around spawn players must stay within, metres.
    pub world_radius: f32,
    /// Spawn point (x, y, z), metres.
    pub spawn: [f32; 3],
    /// Log verbosity: off, error, warn, info, debug.
    pub log_level: log::LevelFilter,
    /// Seconds between performance summaries; 0 = never.
    pub stats_interval_s: u64,
    /// Warn when one tick's work exceeds this many ms.
    pub watchdog_ms: u64,
    /// Lua resources to load.
    pub enabled_resources: Vec<String>,
    /// Directory holding one sub-directory per resource.
    pub resources_dir: String,
    /// Wall-clock budget per Lua handler call, ms.
    pub lua_call_budget_ms: u64,
    /// Memory cap per resource Lua state, MiB.
    pub lua_memory_limit_mb: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            name: "Relay dev server".into(),
            game_mode: "sandbox".into(),
            tick_rate_hz: 30,
            udp_port: 41_760,
            tcp_port: 41_760,
            max_players: 128,
            db_path: "server.db".into(),
            max_objects: 500,
            max_vehicles: 200,
            udp_broadcast_size: 1200,
            interest_radius: 150.0,
            send_thread: true,
            max_logins_per_tick: 2,
            near_radius: 50.0,
            near_max_players: 24,
            mid_radius: 100.0,
            mid_max_players: 32,
            mid_rate_hz: 10,
            far_rate_hz: 3,
            disconnect_timeout_ms: 5000,
            max_events_per_second: 100,
            identity_key_path: String::new(),
            max_sessions_per_ip: 16,
            max_handshakes_per_ip: 50,
            max_vehicle_speed: 44.7,
            max_turn_rate: 6.0,
            world_radius: 200.0,
            spawn: [0.0, 0.0, 16.0],
            log_level: log::LevelFilter::Info,
            stats_interval_s: 60,
            watchdog_ms: 50,
            enabled_resources: Vec::new(),
            resources_dir: "resources".into(),
            lua_call_budget_ms: 10,
            lua_memory_limit_mb: 32,
        }
    }
}

#[derive(Debug, Clone)]
enum Value {
    Scalar(String),
    List(Vec<String>),
}

impl ServerConfig {
    /// Reads and parses a config file.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        Self::parse(&std::fs::read_to_string(path)?)
    }

    /// Parses config text. Missing keys keep their defaults.
    pub fn parse(text: &str) -> Result<Self, ConfigError> {
        let mut cfg = Self::default();
        for (key, value) in parse_entries(text)? {
            cfg.apply(&key, value)?;
        }
        cfg.check()?;
        Ok(cfg)
    }

    fn apply(&mut self, key: &str, v: Value) -> Result<(), ConfigError> {
        match key {
            "server.name" => self.name = string(key, v)?,
            "server.game_mode" => self.game_mode = string(key, v)?,
            "server.tick_rate_hz" => self.tick_rate_hz = num(key, v)?,
            "server.udp_port" => self.udp_port = num(key, v)?,
            "server.tcp_port" => self.tcp_port = num(key, v)?,
            "server.max_players" => self.max_players = num(key, v)?,
            "server.db_path" => self.db_path = string(key, v)?,
            "server.log_level" => self.log_level = num(key, v)?,
            "server.stats_interval_s" => self.stats_interval_s = num(key, v)?,
            "server.watchdog_ms" => self.watchdog_ms = num(key, v)?,
            "performance.max_objects" => self.max_objects = num(key, v)?,
            "performance.max_vehicles" => self.max_vehicles = num(key, v)?,
            "performance.interest_radius" => self.interest_radius = num(key, v)?,
            "performance.near_radius" => self.near_radius = num(key, v)?,
            "performance.near_max_players" => self.near_max_players = num(key, v)?,
            "performance.mid_radius" => self.mid_radius = num(key, v)?,
            "performance.mid_max_players" => self.mid_max_players = num(key, v)?,
            "performance.mid_rate_hz" => self.mid_rate_hz = num(key, v)?,
            "performance.far_rate_hz" => self.far_rate_hz = num(key, v)?,
            "performance.max_logins_per_tick" => self.max_logins_per_tick = num(key, v)?,
            "performance.send_thread" => self.send_thread = num(key, v)?,
            "performance.udp_broadcast_size" => self.udp_broadcast_size = num(key, v)?,
            "security.disconnect_timeout_ms" => self.disconnect_timeout_ms = num(key, v)?,
            "security.max_events_per_second" => self.max_events_per_second = num(key, v)?,
            "security.identity_key_path" => self.identity_key_path = string(key, v)?,
            "security.max_sessions_per_ip" => self.max_sessions_per_ip = num(key, v)?,
            "security.max_handshakes_per_ip" => self.max_handshakes_per_ip = num(key, v)?,
            "security.max_vehicle_speed" => self.max_vehicle_speed = num(key, v)?,
            "security.max_turn_rate" => self.max_turn_rate = num(key, v)?,
            "world.radius" => self.world_radius = num(key, v)?,
            "world.spawn_x" => self.spawn[0] = num(key, v)?,
            "world.spawn_y" => self.spawn[1] = num(key, v)?,
            "world.spawn_z" => self.spawn[2] = num(key, v)?,
            "resources.enabled_resources" => match v {
                Value::List(items) => self.enabled_resources = items,
                Value::Scalar(_) => return Err(invalid(key, "expected a list")),
            },
            "resources.resources_dir" => self.resources_dir = string(key, v)?,
            "resources.lua_call_budget_ms" => self.lua_call_budget_ms = num(key, v)?,
            "resources.lua_memory_limit_mb" => self.lua_memory_limit_mb = num(key, v)?,
            _ => return Err(ConfigError::UnknownKey(key.into())),
        }
        Ok(())
    }

    fn check(&self) -> Result<(), ConfigError> {
        if !(1..=240).contains(&self.tick_rate_hz) {
            return Err(invalid("server.tick_rate_hz", "must be 1..=240"));
        }
        if !(64..=65_507).contains(&self.udp_broadcast_size) {
            return Err(invalid("performance.udp_broadcast_size", "must be 64..=65507"));
        }
        for (k, v) in [
            ("security.max_vehicle_speed", self.max_vehicle_speed),
            ("security.max_turn_rate", self.max_turn_rate),
            ("world.radius", self.world_radius),
        ] {
            if !(v.is_finite() && v > 0.0) {
                return Err(invalid(k, "must be a positive number"));
            }
        }
        if self.lua_call_budget_ms == 0 || self.lua_memory_limit_mb == 0 {
            return Err(invalid("resources.lua_*", "must be at least 1"));
        }
        if !(self.interest_radius.is_finite() && self.interest_radius >= 0.0) {
            return Err(invalid("performance.interest_radius", "must be 0 or more"));
        }
        if !(self.near_radius >= 0.0 && self.mid_radius >= self.near_radius) {
            return Err(invalid("performance.mid_radius", "need 0 <= near_radius <= mid_radius"));
        }
        if self.mid_rate_hz == 0 || self.far_rate_hz == 0 {
            return Err(invalid("performance.*_rate_hz", "must be at least 1"));
        }
        if self.max_sessions_per_ip == 0 || self.max_handshakes_per_ip == 0 {
            return Err(invalid("security.max_*_per_ip", "must be at least 1"));
        }
        if self.max_logins_per_tick == 0 {
            return Err(invalid("performance.max_logins_per_tick", "must be at least 1"));
        }
        if self.max_players == 0 {
            return Err(invalid("server.max_players", "must be at least 1"));
        }
        Ok(())
    }
}

fn parse_entries(text: &str) -> Result<Vec<(String, Value)>, ConfigError> {
    let mut out = Vec::new();
    let mut section = String::new();
    let mut lines = text.lines().enumerate();
    while let Some((i, raw)) = lines.next() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = name.trim().to_string();
            continue;
        }
        let (k, v) = line.split_once('=').ok_or(ConfigError::Syntax(i + 1))?;
        let key = format!("{section}.{}", k.trim());
        let mut v = v.trim().to_string();
        if v.starts_with('[') {
            while !v.ends_with(']') {
                let (_, more) = lines.next().ok_or(ConfigError::Syntax(i + 1))?;
                v.push_str(strip_comment(more).trim());
            }
            out.push((key, Value::List(parse_list(&v))));
        } else {
            out.push((key, Value::Scalar(unquote(&v).to_string())));
        }
    }
    Ok(out)
}

fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_str = !in_str,
            '#' if !in_str => return &line[..i],
            _ => {}
        }
    }
    line
}

fn parse_list(v: &str) -> Vec<String> {
    v[1..v.len() - 1]
        .split(',')
        .map(|s| unquote(s.trim()).to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s)
}

fn string(key: &str, v: Value) -> Result<String, ConfigError> {
    match v {
        Value::Scalar(s) => Ok(s),
        Value::List(_) => Err(invalid(key, "expected a string")),
    }
}

fn num<T: std::str::FromStr>(key: &str, v: Value) -> Result<T, ConfigError> {
    match v {
        Value::Scalar(s) => s.parse().map_err(|_| invalid(key, "not a valid value")),
        Value::List(_) => Err(invalid(key, "expected a number")),
    }
}

fn invalid(key: &str, why: &'static str) -> ConfigError {
    ConfigError::Invalid { key: key.into(), why }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shipped_server_cfg_parses() {
        let text = include_str!("../../../server.cfg");
        let cfg = ServerConfig::parse(text).unwrap();
        assert_eq!(cfg.tick_rate_hz, 30);
        assert_eq!(cfg.enabled_resources, vec!["chat", "money_donor"]);
    }

    #[test]
    fn inline_comments_lists_and_quotes() {
        let cfg = ServerConfig::parse(
            "[server]\ntick_rate_hz = 60  # fast\nname = \"A # not comment\"\n\
             [resources]\nenabled_resources = [\n \"a\",\n \"b\", # x\n]\n",
        )
        .unwrap();
        assert_eq!(cfg.tick_rate_hz, 60);
        assert_eq!(cfg.name, "A # not comment");
        assert_eq!(cfg.enabled_resources, vec!["a", "b"]);
    }

    #[test]
    fn unknown_key_and_bad_values_rejected() {
        assert!(matches!(
            ServerConfig::parse("[server]\ntick_rate = 30"),
            Err(ConfigError::UnknownKey(_))
        ));
        assert!(ServerConfig::parse("[server]\ntick_rate_hz = fast").is_err());
        assert!(ServerConfig::parse("[server]\ntick_rate_hz = 0").is_err());
        assert!(ServerConfig::parse("[world]\nradius = -1").is_err());
        assert!(matches!(ServerConfig::parse("garbage"), Err(ConfigError::Syntax(1))));
    }

    #[test]
    fn empty_text_gives_defaults() {
        assert_eq!(ServerConfig::parse("").unwrap(), ServerConfig::default());
    }
}
