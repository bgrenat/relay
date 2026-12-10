//! Event API exposed to scripts and the per-state bookkeeping behind it.
//!
//! - `RegisterNetEvent(name [, fn])`: clients may trigger `name`; optional handler.
//! - `AddEventHandler(name, fn)`: handler for `name` (client or server origin).
//! - `TriggerClientEvent(name, target, ...)`: send to player uid, or `-1` for all.
//! - `TriggerServerEvent(name, ...)`: queue a server-local event (source `-1`),
//!   dispatched to every resource after the current handler returns.
//!
//! Handlers read the sender from the global `source` (`-1` = server).

use std::collections::{HashMap, HashSet};

use mlua::{Function, Lua, MultiValue, Value};
use relay_protocol::{EventArg, NetEvent};

use crate::convert::to_arg;

/// Longest accepted event name.
pub const MAX_EVENT_NAME_LEN: usize = 64;

/// Who receives an outgoing event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// Every connected player.
    All,
    /// One player by uid.
    Player(u32),
}

/// Event a script wants sent to clients.
#[derive(Debug, Clone, PartialEq)]
pub struct Outgoing {
    /// Recipient(s).
    pub target: Target,
    /// Event (source is always `-1`, the server).
    pub event: NetEvent,
}

/// Per-Lua-state event bookkeeping, stored as mlua app data.
#[derive(Default)]
pub(crate) struct EventState {
    handlers: HashMap<String, Vec<Function>>,
    net_events: HashSet<String>,
    pub outbox: Vec<Outgoing>,
    pub local_queue: Vec<(String, Vec<EventArg>)>,
}

/// True if `name` is 1..=64 chars of `[A-Za-z0-9_:.-]`.
pub fn valid_event_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_EVENT_NAME_LEN
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "_:.-".contains(c))
}

fn checked(name: String) -> mlua::Result<String> {
    if valid_event_name(&name) {
        Ok(name)
    } else {
        Err(mlua::Error::runtime(format!("invalid event name {name:?}")))
    }
}

fn args_to_event(args: MultiValue) -> mlua::Result<Vec<EventArg>> {
    args.iter().map(to_arg).collect()
}

fn with_state<R>(lua: &Lua, f: impl FnOnce(&mut EventState) -> R) -> R {
    let mut state = lua.app_data_mut::<EventState>().expect("EventState installed");
    f(&mut state)
}

/// Installs the event globals and empty bookkeeping into `lua`.
pub(crate) fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(EventState::default());
    let g = lua.globals();

    g.set(
        "RegisterNetEvent",
        lua.create_function(|lua, (name, handler): (String, Option<Function>)| {
            let name = checked(name)?;
            with_state(lua, |s| {
                s.net_events.insert(name.clone());
                if let Some(h) = handler {
                    s.handlers.entry(name).or_default().push(h);
                }
            });
            Ok(())
        })?,
    )?;
    g.set(
        "AddEventHandler",
        lua.create_function(|lua, (name, handler): (String, Function)| {
            let name = checked(name)?;
            with_state(lua, |s| s.handlers.entry(name).or_default().push(handler));
            Ok(())
        })?,
    )?;
    g.set(
        "TriggerClientEvent",
        lua.create_function(|lua, (name, target, args): (String, i64, MultiValue)| {
            let target = match target {
                -1 => Target::All,
                uid => Target::Player(
                    u32::try_from(uid).map_err(|_| mlua::Error::runtime("invalid target uid"))?,
                ),
            };
            let event = NetEvent { source: -1, name: checked(name)?, args: args_to_event(args)? };
            with_state(lua, |s| s.outbox.push(Outgoing { target, event }));
            Ok(())
        })?,
    )?;
    g.set(
        "TriggerServerEvent",
        lua.create_function(|lua, (name, args): (String, MultiValue)| {
            let entry = (checked(name)?, args_to_event(args)?);
            with_state(lua, |s| s.local_queue.push(entry));
            Ok(())
        })?,
    )?;
    g.set("source", Value::Integer(-1))
}

/// Handlers registered for `name` (cloned so handlers may register more).
pub(crate) fn handlers(lua: &Lua, name: &str) -> Vec<Function> {
    with_state(lua, |s| s.handlers.get(name).cloned().unwrap_or_default())
}

/// Whether a script called `RegisterNetEvent(name)`.
pub(crate) fn is_net_event(lua: &Lua, name: &str) -> bool {
    with_state(lua, |s| s.net_events.contains(name))
}

/// Drains events queued by `TriggerClientEvent`.
pub(crate) fn take_outbox(lua: &Lua) -> Vec<Outgoing> {
    with_state(lua, |s| std::mem::take(&mut s.outbox))
}

/// Drains events queued by `TriggerServerEvent`.
pub(crate) fn take_local(lua: &Lua) -> Vec<(String, Vec<EventArg>)> {
    with_state(lua, |s| std::mem::take(&mut s.local_queue))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_validated() {
        assert!(valid_event_name("relay:chat:message"));
        assert!(!valid_event_name(""));
        assert!(!valid_event_name("bad name"));
        assert!(!valid_event_name(&"x".repeat(65)));
    }

    #[test]
    fn script_api_records_registrations_and_outbox() {
        let lua = Lua::new();
        install(&lua).unwrap();
        lua.load(
            "RegisterNetEvent('a', function() end)
             AddEventHandler('b', function() end)
             TriggerClientEvent('c', -1, 'hi', 2)
             TriggerClientEvent('d', 7)
             TriggerServerEvent('e', true)",
        )
        .exec()
        .unwrap();
        assert!(is_net_event(&lua, "a"));
        assert!(!is_net_event(&lua, "b"), "AddEventHandler does not open to clients");
        assert_eq!(handlers(&lua, "b").len(), 1);
        let out = take_outbox(&lua);
        assert_eq!(out[0].target, Target::All);
        assert_eq!(out[0].event.args, vec![EventArg::Str("hi".into()), EventArg::Int(2)]);
        assert_eq!(out[1].target, Target::Player(7));
        assert_eq!(take_local(&lua), vec![("e".to_string(), vec![EventArg::Bool(true)])]);
    }

    #[test]
    fn bad_calls_raise_lua_errors() {
        let lua = Lua::new();
        install(&lua).unwrap();
        for src in [
            "RegisterNetEvent('has space')",
            "TriggerClientEvent('x', -5)",
            "TriggerClientEvent('x', 1, function() end)",
        ] {
            assert!(lua.load(src).exec().is_err(), "{src}");
        }
    }
}
