//! Lua values <-> network [`EventArg`]s.

use mlua::{Lua, Value};
use relay_protocol::EventArg;

/// Deepest table nesting accepted from scripts.
pub const MAX_DEPTH: usize = 8;
/// Longest sequence accepted from scripts.
pub const MAX_LIST_LEN: usize = 256;

/// Converts a Lua value to an [`EventArg`].
///
/// Accepts nil, booleans, numbers, UTF-8 strings and sequence tables (up to
/// [`MAX_DEPTH`] deep, [`MAX_LIST_LEN`] long). Functions, userdata and keyed
/// tables are rejected: they cannot cross the network.
pub fn to_arg(v: &Value) -> mlua::Result<EventArg> {
    to_arg_depth(v, 0)
}

fn to_arg_depth(v: &Value, depth: usize) -> mlua::Result<EventArg> {
    Ok(match v {
        Value::Nil => EventArg::Nil,
        Value::Boolean(b) => EventArg::Bool(*b),
        Value::Integer(i) => EventArg::Int(*i),
        Value::Number(n) => EventArg::Float(*n),
        Value::String(s) => EventArg::Str(s.to_str()?.to_string()),
        Value::Table(t) => {
            if depth >= MAX_DEPTH {
                return Err(mlua::Error::runtime("event argument nested too deeply"));
            }
            let len = t.raw_len();
            if len > MAX_LIST_LEN || t.clone().pairs::<Value, Value>().count() != len {
                return Err(mlua::Error::runtime(
                    "event argument tables must be sequences of at most 256 items",
                ));
            }
            let items = t
                .clone()
                .sequence_values::<Value>()
                .map(|item| to_arg_depth(&item?, depth + 1))
                .collect::<mlua::Result<Vec<_>>>()?;
            EventArg::List(items)
        }
        other => {
            return Err(mlua::Error::runtime(format!(
                "cannot send a {} as an event argument",
                other.type_name()
            )));
        }
    })
}

/// Converts an [`EventArg`] to a Lua value.
pub fn from_arg(lua: &Lua, a: &EventArg) -> mlua::Result<Value> {
    Ok(match a {
        EventArg::Nil => Value::Nil,
        EventArg::Bool(b) => Value::Boolean(*b),
        EventArg::Int(i) => Value::Integer(*i),
        EventArg::Float(f) => Value::Number(*f),
        EventArg::Str(s) => Value::String(lua.create_string(s)?),
        EventArg::List(items) => {
            let t = lua.create_table_with_capacity(items.len(), 0)?;
            for item in items {
                t.raw_push(from_arg(lua, item)?)?;
            }
            Value::Table(t)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_through_lua() {
        let lua = Lua::new();
        let arg = EventArg::List(vec![
            EventArg::Int(1),
            EventArg::Float(2.5),
            EventArg::Str("é".into()),
            EventArg::Bool(true),
            EventArg::List(vec![]),
        ]);
        let v = from_arg(&lua, &arg).unwrap();
        assert_eq!(to_arg(&v).unwrap(), arg);
    }

    #[test]
    fn rejects_functions_keyed_tables_and_deep_nesting() {
        let lua = Lua::new();
        for src in ["function() end", "{a = 1}", "{{{{{{{{{{}}}}}}}}}}"] {
            let v: Value = lua.load(src).eval().unwrap();
            assert!(to_arg(&v).is_err(), "{src}");
        }
    }
}
