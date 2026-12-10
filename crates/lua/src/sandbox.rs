//! Restricted Lua state and per-call time budget.

use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use mlua::{HookTriggers, Lua, LuaOptions, StdLib, VmState};

/// Instructions between two deadline checks. Lower = tighter, slower.
const INSTRUCTIONS_PER_CHECK: u32 = 1000;

/// Globals removed from the base library: they load code or touch files.
const FORBIDDEN_GLOBALS: [&str; 5] = ["load", "loadfile", "dofile", "require", "collectgarbage"];

/// Error text raised when a call exceeds its budget.
pub const TIMEOUT_MESSAGE: &str = "script timeout";

/// Shared deadline checked by the instruction hook. `None` = no call running.
#[derive(Debug, Clone, Default)]
pub struct Deadline(Rc<Cell<Option<Instant>>>);

impl Deadline {
    /// Runs `f` with a deadline `budget` from now, clearing it afterwards
    /// (even on error). Nested calls keep the outer, earlier deadline.
    pub fn run<R>(&self, budget: Duration, f: impl FnOnce() -> mlua::Result<R>) -> mlua::Result<R> {
        let outer = self.0.get();
        let mine = Instant::now() + budget;
        self.0.set(Some(outer.map_or(mine, |o| o.min(mine))));
        let result = f();
        self.0.set(outer);
        result
    }

    fn expired(&self) -> bool {
        self.0.get().is_some_and(|d| Instant::now() >= d)
    }
}

/// Creates a Lua state with only `table`, `string`, `math`, `utf8` and a
/// minimal `os` (`time`, `clock`), a memory cap, and the budget hook.
pub fn new_state(memory_limit: usize, deadline: &Deadline) -> mlua::Result<Lua> {
    let libs = StdLib::TABLE | StdLib::STRING | StdLib::MATH | StdLib::UTF8;
    let lua = Lua::new_with(libs, LuaOptions::default())?;
    lua.set_memory_limit(memory_limit)?;

    let globals = lua.globals();
    for name in FORBIDDEN_GLOBALS {
        globals.raw_set(name, mlua::Nil)?;
    }
    globals.raw_set("os", safe_os(&lua)?)?;

    let d = deadline.clone();
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(INSTRUCTIONS_PER_CHECK),
        move |_, _| {
            if d.expired() {
                Err(mlua::Error::runtime(TIMEOUT_MESSAGE))
            } else {
                Ok(VmState::Continue)
            }
        },
    );
    Ok(lua)
}

fn safe_os(lua: &Lua) -> mlua::Result<mlua::Table> {
    let os = lua.create_table()?;
    os.set(
        "time",
        lua.create_function(|_, ()| {
            let secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            Ok(secs as i64)
        })?,
    )?;
    let start = Instant::now();
    os.set(
        "clock",
        lua.create_function(move |_, ()| Ok(start.elapsed().as_secs_f64()))?,
    )?;
    Ok(os)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state() -> (Lua, Deadline) {
        let d = Deadline::default();
        (new_state(8 * 1024 * 1024, &d).unwrap(), d)
    }

    #[test]
    fn dangerous_libraries_are_absent() {
        let (lua, _) = state();
        for expr in ["io", "debug", "package", "load", "dofile", "require", "os.execute", "os.remove"] {
            let v: mlua::Value = lua.load(expr).eval().unwrap();
            assert!(v.is_nil(), "{expr} must be nil");
        }
        let t: i64 = lua.load("os.time()").eval().unwrap();
        assert!(t > 1_600_000_000);
    }

    #[test]
    fn infinite_loop_is_interrupted() {
        let (lua, d) = state();
        let started = Instant::now();
        let err = d
            .run(Duration::from_millis(10), || lua.load("while true do end").exec())
            .unwrap_err();
        assert!(err.to_string().contains(TIMEOUT_MESSAGE), "{err}");
        assert!(started.elapsed() < Duration::from_millis(500));
        // State stays usable and the deadline is cleared.
        let x: i64 = lua.load("local s = 0 for i = 1, 100000 do s = s + i end return s").eval().unwrap();
        assert_eq!(x, 5_000_050_000);
    }

    #[test]
    fn memory_cap_is_enforced() {
        let (lua, _) = state();
        let err = lua.load("local t = {} for i = 1, 1e8 do t[i] = ('x'):rep(100) .. i end").exec();
        assert!(err.is_err());
    }
}
