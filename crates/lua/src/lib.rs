//! `relay-lua` — sandboxed Lua 5.4 runtime for server resources.
//!
//! Each resource gets its own Lua state (no shared globals) with a reduced
//! standard library ([`sandbox`]), a per-call time budget, a memory cap, the
//! event API ([`events`]) and a shared SQLite `DB` ([`db`]). Client events are
//! accepted only if a resource called `RegisterNetEvent` for them, and are
//! rate limited per player and event ([`ratelimit`]).
//!
//! Single-threaded by design: the server tick owns the runtime.

pub mod convert;
pub mod db;
pub mod events;
pub mod ratelimit;
pub mod sandbox;

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use mlua::{Lua, MultiValue, Value};
use relay_protocol::{EventArg, NetEvent};
use thiserror::Error;

use db::Database;
pub use events::{Outgoing, Target};
use ratelimit::RateLimiter;
use sandbox::Deadline;

/// Server-local `TriggerServerEvent` chains longer than this are cut (loop guard).
const MAX_LOCAL_CHAIN: usize = 64;

/// Runtime errors.
#[derive(Debug, Error)]
pub enum LuaRuntimeError {
    /// Script error (syntax, runtime, timeout, memory).
    #[error("lua: {0}")]
    Lua(#[from] mlua::Error),
    /// Database could not be opened.
    #[error("database: {0}")]
    Database(#[from] rusqlite::Error),
    /// Resource file missing or unreadable.
    #[error("resource {name}: {source}")]
    Io {
        /// Resource name.
        name: String,
        /// Cause.
        source: std::io::Error,
    },
    /// Event name malformed.
    #[error("invalid event name {0:?}")]
    InvalidEventName(String),
    /// No resource registered this event for clients.
    #[error("event {0:?} is not a registered net event")]
    NotNetEvent(String),
    /// Player exceeded the per-event rate.
    #[error("rate limit exceeded for {event:?} by player {player}")]
    RateLimited {
        /// Player uid.
        player: u32,
        /// Event name.
        event: String,
    },
}

/// Runtime limits. Values come from `server.cfg`.
#[derive(Debug, Clone)]
pub struct LuaConfig {
    /// Wall-clock budget for one handler call.
    pub call_budget: Duration,
    /// Budget for running a resource's top-level chunk.
    pub load_budget: Duration,
    /// Memory cap per resource state, bytes.
    pub memory_limit: usize,
    /// Client events per second per (player, event).
    pub max_events_per_second: u32,
}

impl Default for LuaConfig {
    fn default() -> Self {
        Self {
            call_budget: Duration::from_millis(10),
            load_budget: Duration::from_millis(200),
            memory_limit: 32 * 1024 * 1024,
            max_events_per_second: 100,
        }
    }
}

/// Outcome of dispatching one event.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct DispatchReport {
    /// Handlers that ran (including failed ones).
    pub handlers_run: usize,
    /// One message per failed handler, prefixed with the resource name.
    pub errors: Vec<String>,
}

struct Resource {
    name: String,
    lua: Lua,
    deadline: Deadline,
}

/// All loaded resources plus the shared database and rate limiter.
pub struct LuaRuntime {
    config: LuaConfig,
    db: Rc<Database>,
    resources: Vec<Resource>,
    limiter: RateLimiter,
}

impl LuaRuntime {
    /// Opens the database at `db_path` (`":memory:"` allowed). No resources yet.
    pub fn new(config: LuaConfig, db_path: &str) -> Result<Self, LuaRuntimeError> {
        Ok(Self {
            limiter: RateLimiter::new(config.max_events_per_second),
            db: Rc::new(Database::open(db_path)?),
            resources: Vec::new(),
            config,
        })
    }

    /// Loads `<dir>/server.lua` as resource `name` and runs its top level.
    /// `client.lua` is for clients and is never executed here.
    pub fn load_resource(&mut self, name: &str, dir: &Path) -> Result<(), LuaRuntimeError> {
        let path = dir.join("server.lua");
        let code = std::fs::read_to_string(&path).map_err(|source| LuaRuntimeError::Io {
            name: name.to_string(),
            source,
        })?;
        self.load_source(name, &code)
    }

    /// Same as [`LuaRuntime::load_resource`] with the source given directly.
    pub fn load_source(&mut self, name: &str, code: &str) -> Result<(), LuaRuntimeError> {
        self.load_with_prelude(name, "", code)
    }

    fn load_with_prelude(
        &mut self,
        name: &str,
        prelude: &str,
        code: &str,
    ) -> Result<(), LuaRuntimeError> {
        let deadline = Deadline::default();
        let lua = sandbox::new_state(self.config.memory_limit, &deadline)?;
        events::install(&lua)?;
        db::install(&lua, self.db.clone())?;

        install_print(&lua, name)?;
        deadline.run(self.config.load_budget, || {
            lua.load(prelude).exec()?;
            lua.load(code).set_name(format!("@{name}")).exec()
        })?;
        self.resources.push(Resource { name: name.to_string(), lua, deadline });
        Ok(())
    }

    /// Shared database (inspection, admin tools, tests).
    pub fn database(&self) -> &Database {
        &self.db
    }

    /// Loads a `client.lua` received from a server, replacing any previous
    /// version. Same sandbox as server scripts, but with no `DB` and no
    /// `TriggerClientEvent`: `TriggerServerEvent(name, ...)` queues an event
    /// for the server, returned by [`LuaRuntime::take_outgoing`].
    pub fn load_client_script(&mut self, name: &str, code: &str) -> Result<(), LuaRuntimeError> {
        const CLIENT_API: &str = "
            local send = TriggerClientEvent
            TriggerClientEvent, DB = nil, nil
            function TriggerServerEvent(name, ...) send(name, -1, ...) end
        ";
        self.resources.retain(|r| r.name != name);
        self.load_with_prelude(name, CLIENT_API, code)
    }

    /// Replaces resource `name` with the code now in `dir`, keeping its place
    /// in the load order. If the new code fails to load, the old one keeps running.
    pub fn reload_resource(&mut self, name: &str, dir: &Path) -> Result<(), LuaRuntimeError> {
        let index = self.resources.iter().position(|r| r.name == name);
        self.load_resource(name, dir)?;
        if let Some(i) = index {
            // The new instance was pushed last: move it into the old slot.
            self.resources.swap_remove(i);
        }
        Ok(())
    }

    /// Runs the handlers of one resource only (e.g. replaying joins after a reload).
    pub fn trigger_in(&mut self, resource: &str, name: &str, args: &[EventArg]) -> DispatchReport {
        let mut report = DispatchReport::default();
        for r in self.resources.iter().filter(|r| r.name == resource) {
            self.run_resource_handlers(r, name, -1, args, &mut report);
        }
        report
    }

    /// Names of loaded resources, in load order.
    pub fn resource_names(&self) -> impl Iterator<Item = &str> {
        self.resources.iter().map(|r| r.name.as_str())
    }

    /// Dispatches a client event after checking name, registration and rate.
    /// `player` becomes the handlers' `source`.
    pub fn dispatch_client_event(
        &mut self,
        player: u32,
        event: &NetEvent,
        now: Instant,
    ) -> Result<DispatchReport, LuaRuntimeError> {
        if !events::valid_event_name(&event.name) {
            return Err(LuaRuntimeError::InvalidEventName(event.name.clone()));
        }
        if !self.resources.iter().any(|r| events::is_net_event(&r.lua, &event.name)) {
            return Err(LuaRuntimeError::NotNetEvent(event.name.clone()));
        }
        if !self.limiter.allow(player, &event.name, now) {
            return Err(LuaRuntimeError::RateLimited { player, event: event.name.clone() });
        }
        Ok(self.trigger(&event.name, i64::from(player), &event.args))
    }

    /// Dispatches a server-side event (`source = -1`) to every resource, e.g.
    /// `relay:server_started`. No registration or rate check.
    pub fn trigger_server_event(&mut self, name: &str, args: &[EventArg]) -> DispatchReport {
        self.trigger(name, -1, args)
    }

    /// Forgets rate-limit state of a departed player.
    pub fn player_left(&mut self, player: u32) {
        self.limiter.forget(player);
    }

    /// Events scripts sent with `TriggerClientEvent` since the last call.
    pub fn take_outgoing(&mut self) -> Vec<Outgoing> {
        self.resources.iter().flat_map(|r| events::take_outbox(&r.lua)).collect()
    }

    fn trigger(&mut self, name: &str, source: i64, args: &[EventArg]) -> DispatchReport {
        let mut report = DispatchReport::default();
        self.run_handlers(name, source, args, &mut report);
        for _ in 0..MAX_LOCAL_CHAIN {
            let queued: Vec<_> = self.resources.iter().flat_map(|r| events::take_local(&r.lua)).collect();
            if queued.is_empty() {
                return report;
            }
            for (n, a) in queued {
                self.run_handlers(&n, -1, &a, &mut report);
            }
        }
        report.errors.push(format!("TriggerServerEvent chain longer than {MAX_LOCAL_CHAIN}, dropped"));
        report
    }

    fn run_handlers(&self, name: &str, source: i64, args: &[EventArg], report: &mut DispatchReport) {
        for r in &self.resources {
            self.run_resource_handlers(r, name, source, args, report);
        }
    }

    fn run_resource_handlers(
        &self,
        r: &Resource,
        name: &str,
        source: i64,
        args: &[EventArg],
        report: &mut DispatchReport,
    ) {
        for handler in events::handlers(&r.lua, name) {
            report.handlers_run += 1;
            self.db.set_deadline(Some(Instant::now() + self.config.call_budget));
            let result = r.deadline.run(self.config.call_budget, || {
                r.lua.globals().set("source", source)?;
                let lua_args = args
                    .iter()
                    .map(|a| convert::from_arg(&r.lua, a))
                    .collect::<mlua::Result<MultiValue>>()?;
                handler.call::<()>(lua_args)
            });
            self.db.set_deadline(None);
            if let Err(e) = result {
                report.errors.push(format!("[{}] {name}: {e}", r.name));
            }
            let _ = r.lua.globals().set("source", Value::Integer(-1));
        }
    }
}

fn install_print(lua: &Lua, resource: &str) -> mlua::Result<()> {
    let prefix = format!("[{resource}]");
    let print = lua.create_function(move |_, args: MultiValue| {
        let parts: Vec<String> = args.iter().map(|v| v.to_string().unwrap_or_default()).collect();
        println!("{prefix} {}", parts.join("\t"));
        Ok(())
    })?;
    lua.globals().set("print", print)
}

#[cfg(test)]
mod tests;
