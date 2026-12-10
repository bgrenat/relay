//! SQLite access for resources: `DB.query`, `DB.execute`, `DB.transaction`.

use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use mlua::{Function, Lua, MultiValue, Table, Value};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Transaction, TransactionBehavior, limits::Limit, params_from_iter};

/// SQLite VM instructions between two deadline checks.
const SQL_OPS_PER_CHECK: i32 = 1000;

/// One result row: `(column name, value)` in column order.
pub type Row = Vec<(String, SqlValue)>;

/// Shared SQLite connection. Every statement uses bound parameters; a call
/// holds exactly one statement (SQLite rejects trailing statements).
#[derive(Debug)]
pub struct Database {
    conn: Connection,
    deadline: Arc<Mutex<Option<Instant>>>,
}

impl Database {
    /// Applies trusted, append-only SQL migrations before loading resources.
    /// Each slice entry advances the schema by one version. Unversioned DBs
    /// start at zero; all pending steps and their version updates commit
    /// together or roll back. Newer schemas are refused. Never expose to Lua.
    pub fn migrate(&self, migrations: &[&str]) -> rusqlite::Result<()> {
        self.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        let result = (|| {
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS schema_version (
                    id INTEGER PRIMARY KEY CHECK (id = 1),
                    version INTEGER NOT NULL CHECK (version >= 0)
                );
                INSERT OR IGNORE INTO schema_version (id, version) VALUES (1, 0);",
            )?;
            let version: i64 = tx.query_row(
                "SELECT version FROM schema_version WHERE id = 1", [], |r| r.get(0),
            )?;
            if version < 0 || version > migrations.len() as i64 {
                return Err(sql_error(&format!(
                    "unsupported database schema version {version}; this server supports up to {}",
                    migrations.len(),
                )));
            }
            for (index, sql) in migrations.iter().enumerate().skip(version as usize) {
                tx.execute_batch(sql)?;
                tx.execute("UPDATE schema_version SET version = ? WHERE id = 1", [index as i64 + 1])?;
            }
            tx.commit()
        })();
        self.conn.authorizer(Some(authorize_script));
        result
    }

    /// Opens (or creates) `path`; `":memory:"` gives a private in-memory DB.
    pub fn open(path: &str) -> rusqlite::Result<Self> {
        let conn = if path == ":memory:" {
            Connection::open_in_memory()?
        } else {
            Connection::open(path)?
        };
        conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0);
        conn.authorizer(Some(authorize_script));
        let deadline = Arc::new(Mutex::new(None::<Instant>));
        let watched = deadline.clone();
        conn.progress_handler(
            SQL_OPS_PER_CHECK,
            Some(move || {
                let d = *watched.lock().unwrap_or_else(PoisonError::into_inner);
                d.is_some_and(|d| Instant::now() >= d) // true interrupts the statement
            }),
        );
        Ok(Self { conn, deadline })
    }

    /// Interrupts any statement still running after `deadline`; `None` lifts
    /// the limit. Returns the previous value.
    pub fn set_deadline(&self, deadline: Option<Instant>) -> Option<Instant> {
        std::mem::replace(
            &mut *self.deadline.lock().unwrap_or_else(PoisonError::into_inner),
            deadline,
        )
    }

    /// Runs a read statement and returns every row.
    pub fn query(&self, sql: &str, params: &[SqlValue]) -> rusqlite::Result<Vec<Row>> {
        let mut stmt = self.conn.prepare(sql)?;
        let names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let rows = stmt.query_map(params_from_iter(params), |r| {
            names
                .iter()
                .enumerate()
                .map(|(i, n)| Ok((n.clone(), r.get::<_, SqlValue>(i)?)))
                .collect::<rusqlite::Result<Row>>()
        })?;
        rows.collect()
    }

    /// Runs a write statement and returns the number of rows changed.
    pub fn execute(&self, sql: &str, params: &[SqlValue]) -> rusqlite::Result<usize> {
        self.conn.execute(sql, params_from_iter(params))
    }

    /// Writes a consistent copy of the database to `path`, which must not
    /// exist. Admin only: scripts cannot reach this.
    pub fn backup(&self, path: &str) -> rusqlite::Result<()> {
        // VACUUM INTO attaches the target internally; allow it just for this.
        self.conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 1);
        self.conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        let result = self.conn.execute("VACUUM INTO ?", [path]).map(|_| ());
        self.conn.authorizer(Some(authorize_script));
        self.conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0);
        result
    }

    /// Runs `f` inside `BEGIN IMMEDIATE … COMMIT`, rolling back if it fails.
    /// Nested transactions are an error.
    pub fn transaction<R>(&self, f: impl FnOnce() -> mlua::Result<R>) -> mlua::Result<R> {
        let sql = |e: rusqlite::Error| mlua::Error::external(e);
        if !self.conn.is_autocommit() {
            return Err(sql(sql_error("nested transactions are not supported")));
        }
        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(sql)?;
        match f() {
            Ok(r) => {
                self.conn.execute_batch("COMMIT").map_err(sql)?;
                Ok(r)
            }
            Err(e) => {
                // The rollback must run even if the call is out of time.
                let previous = self.set_deadline(None);
                // SQLite already rolls back by itself when a write is interrupted.
                let rolled_back = if self.conn.is_autocommit() {
                    Ok(())
                } else {
                    self.conn.execute_batch("ROLLBACK")
                };
                self.set_deadline(previous);
                rolled_back.map_err(sql)?;
                Err(e)
            }
        }
    }
}

fn authorize_script(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        // VACUUM also attaches a database internally. SQLite parses comments,
        // whitespace and table-valued PRAGMAs before consulting this hook.
        AuthAction::Attach { .. } | AuthAction::Detach { .. } | AuthAction::Pragma { .. } => {
            Authorization::Deny
        }
        AuthAction::Insert { table_name }
        | AuthAction::Update { table_name, .. }
        | AuthAction::Delete { table_name }
        | AuthAction::CreateTable { table_name }
        | AuthAction::CreateTempTable { table_name }
        | AuthAction::DropTable { table_name }
        | AuthAction::AlterTable { table_name, .. }
            if table_name.eq_ignore_ascii_case("schema_version") => Authorization::Deny,
        AuthAction::CreateView { view_name } | AuthAction::CreateTempView { view_name }
            if view_name.eq_ignore_ascii_case("schema_version") => Authorization::Deny,
        _ => Authorization::Allow,
    }
}

fn sql_error(msg: &str) -> rusqlite::Error {
    rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_MISUSE), Some(msg.into()))
}

/// Installs the global `DB` table in `lua`, backed by `db`.
pub fn install(lua: &Lua, db: Rc<Database>) -> mlua::Result<()> {
    let t = lua.create_table()?;
    let d = db.clone();
    t.set(
        "query",
        lua.create_function(move |lua, (sql, args): (String, MultiValue)| {
            let rows = d.query(&sql, &to_sql_params(args)?).map_err(mlua::Error::external)?;
            rows_to_lua(lua, rows)
        })?,
    )?;
    let d = db.clone();
    t.set(
        "execute",
        lua.create_function(move |_, (sql, args): (String, MultiValue)| {
            d.execute(&sql, &to_sql_params(args)?).map_err(mlua::Error::external)
        })?,
    )?;
    t.set(
        "transaction",
        lua.create_function(move |_, f: Function| {
            db.transaction(|| f.call::<MultiValue>(()))
        })?,
    )?;
    lua.globals().set("DB", t)
}

fn to_sql_params(args: MultiValue) -> mlua::Result<Vec<SqlValue>> {
    args.into_iter()
        .map(|v| {
            Ok(match v {
                Value::Nil => SqlValue::Null,
                Value::Boolean(b) => SqlValue::Integer(i64::from(b)),
                Value::Integer(i) => SqlValue::Integer(i),
                Value::Number(n) => SqlValue::Real(n),
                Value::String(s) => SqlValue::Text(s.to_str()?.to_string()),
                other => {
                    return Err(mlua::Error::runtime(format!(
                        "cannot bind a {} as SQL parameter",
                        other.type_name()
                    )));
                }
            })
        })
        .collect()
}

fn rows_to_lua(lua: &Lua, rows: Vec<Row>) -> mlua::Result<Table> {
    let out = lua.create_table_with_capacity(rows.len(), 0)?;
    for row in rows {
        let t = lua.create_table()?;
        for (name, v) in row {
            let v = match v {
                SqlValue::Null => Value::Nil,
                SqlValue::Integer(i) => Value::Integer(i),
                SqlValue::Real(r) => Value::Number(r),
                SqlValue::Text(s) => Value::String(lua.create_string(&s)?),
                SqlValue::Blob(b) => Value::String(lua.create_string(&b)?),
            };
            t.set(name, v)?;
        }
        out.raw_push(t)?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(db: &Database) -> i64 {
        db.conn.query_row("SELECT version FROM schema_version", [], |r| r.get(0)).unwrap()
    }

    #[test]
    fn migrations_are_ordered_and_not_reapplied() {
        let db = Database::open(":memory:").unwrap();
        let first = "CREATE TABLE items (value INTEGER); INSERT INTO items VALUES (7);";
        let second = "ALTER TABLE items ADD COLUMN label TEXT DEFAULT 'kept';";
        db.migrate(&[first]).unwrap();
        assert_eq!(version(&db), 1);
        db.migrate(&[first, second]).unwrap();
        db.migrate(&[first, second]).unwrap();
        assert_eq!(version(&db), 2);
        let rows = db.query("SELECT value, label FROM items", &[]).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0][0].1, SqlValue::Integer(7));
        assert_eq!(rows[0][1].1, SqlValue::Text("kept".into()));
    }

    #[test]
    fn failed_upgrade_rolls_back_all_pending_steps_and_version() {
        let db = Database::open(":memory:").unwrap();
        let first = "CREATE TABLE items (value); INSERT INTO items VALUES (7);";
        db.migrate(&[first]).unwrap();
        assert!(db.migrate(&[
            first,
            "UPDATE items SET value = 99; CREATE TABLE partial (value);",
            "INSERT INTO missing_table VALUES (1);",
        ]).is_err());
        assert_eq!(version(&db), 1);
        assert_eq!(db.query("SELECT value FROM items", &[]).unwrap()[0][0].1, SqlValue::Integer(7));
        assert!(db.query("SELECT * FROM partial", &[]).is_err());
        // A corrected migration can run after rollback.
        db.migrate(&[first, "ALTER TABLE items ADD COLUMN label TEXT;"]).unwrap();
        assert_eq!(version(&db), 2);
    }

    #[test]
    fn failed_initial_migration_leaves_no_version_table() {
        let db = Database::open(":memory:").unwrap();
        assert!(db.migrate(&["CREATE TABLE partial (value); INSERT INTO absent VALUES (1);"]).is_err());
        assert!(db.query("SELECT * FROM schema_version", &[]).is_err());
        assert!(db.query("SELECT * FROM partial", &[]).is_err());
    }

    #[test]
    fn newer_database_is_refused_without_changes() {
        let db = Database::open(":memory:").unwrap();
        let first = "CREATE TABLE items (value); INSERT INTO items VALUES (7);";
        db.migrate(&[first, "UPDATE items SET value = 9;"]).unwrap();
        let error = db.migrate(&[first]).unwrap_err();
        assert!(error.to_string().contains("schema version 2"));
        assert_eq!(version(&db), 2);
        assert_eq!(db.query("SELECT value FROM items", &[]).unwrap()[0][0].1, SqlValue::Integer(9));
    }

    #[test]
    fn scripts_cannot_modify_migration_metadata_even_after_errors() {
        let db = Database::open(":memory:").unwrap();
        db.migrate(&["CREATE TABLE items (value);"]).unwrap();
        assert!(db.migrate(&[]).is_err());
        for sql in [
            "UPDATE schema_version SET version = 0",
            "DELETE FROM SCHEMA_VERSION",
            "INSERT OR REPLACE INTO schema_version VALUES (1, 0)",
            "DROP TABLE schema_version",
            "ALTER TABLE schema_version RENAME TO old_version",
            "CREATE TEMP TABLE schema_version (id, version)",
            "CREATE TEMP VIEW schema_version AS SELECT 1 AS id, 0 AS version",
        ] {
            assert!(db.execute(sql, &[]).is_err(), "accepted {sql}");
        }
        assert_eq!(version(&db), 1);
        assert!(db.query("PRAGMA user_version", &[]).is_err());
    }

    fn lua_with_db() -> Lua {
        let lua = Lua::new();
        install(&lua, Rc::new(Database::open(":memory:").unwrap())).unwrap();
        lua.load("DB.execute('CREATE TABLE acc (name TEXT PRIMARY KEY, bal INTEGER NOT NULL)')")
            .exec()
            .unwrap();
        lua
    }

    #[test]
    fn query_and_execute_with_bound_params() {
        let lua = lua_with_db();
        let n: i64 = lua
            .load("return DB.execute('INSERT INTO acc VALUES (?, ?)', \"o'brien\", 10)")
            .eval()
            .unwrap();
        assert_eq!(n, 1);
        let bal: i64 = lua
            .load("return DB.query('SELECT bal FROM acc WHERE name = ?', \"o'brien\")[1].bal")
            .eval()
            .unwrap();
        assert_eq!(bal, 10);
    }

    #[test]
    fn multiple_statements_and_forbidden_keywords_rejected() {
        let lua = lua_with_db();
        for sql in [
            "SELECT 1; DROP TABLE acc",
            "ATTACH DATABASE 'x.db' AS x",
            "  pragma writable_schema = 1",
            "VACUUM INTO 'copy.db'",
        ] {
            let r = lua.load(format!("DB.execute([[{sql}]])")).exec();
            assert!(r.is_err(), "{sql}");
        }
        let n: i64 = lua.load("return #DB.query('SELECT * FROM acc')").eval().unwrap();
        assert_eq!(n, 0, "table still exists");
    }

    #[test]
    fn commented_and_table_valued_pragmas_are_denied() {
        let db = Database::open(":memory:").unwrap();
        for sql in [
            "/* comment */ PRAGMA writable_schema=ON",
            "-- comment\nPRAGMA user_version=123",
            "PRAGMA/**/user_version=123",
            "; PRAGMA user_version=123",
            "SELECT * FROM pragma_table_info('accounts')",
            "/* comment */ ATTACH ':memory:' AS other",
            "/* comment */ DETACH main",
            "/* comment */ VACUUM",
        ] {
            assert!(db.query(sql, &[]).is_err(), "query accepted {sql}");
            assert!(db.execute(sql, &[]).is_err(), "execute accepted {sql}");
        }
        assert_eq!(db.conn.query_row("SELECT 1", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
    }

    #[test]
    fn backup_writes_a_copy_and_attach_stays_forbidden() {
        let db = Database::open(":memory:").unwrap();
        db.migrate(&["CREATE TABLE t (x)"]).unwrap();
        let path = std::env::temp_dir().join(format!("relay-backup-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        db.backup(path.to_str().unwrap()).unwrap();
        // The script policy is restored after both successful and failed backups.
        assert!(db.query("/* comment */ PRAGMA user_version", &[]).is_err());
        assert!(db.execute("UPDATE schema_version SET version = 0", &[]).is_err());
        assert!(db.backup(path.to_str().unwrap()).is_err());
        assert!(db.query("/* comment */ PRAGMA user_version", &[]).is_err());
        let copy = Database::open(path.to_str().unwrap()).unwrap();
        assert!(copy.query("SELECT * FROM t", &[]).is_ok());
        assert_eq!(version(&copy), 1);
        assert!(db.execute("ATTACH ':memory:' AS other", &[]).is_err());
        drop(copy);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn transaction_rolls_back_on_error() {
        let lua = lua_with_db();
        let r = lua
            .load(
                "DB.transaction(function()
                    DB.execute('INSERT INTO acc VALUES (?, ?)', 'a', 5)
                    error('boom')
                end)",
            )
            .exec();
        assert!(r.is_err());
        let n: i64 = lua.load("return #DB.query('SELECT * FROM acc')").eval().unwrap();
        assert_eq!(n, 0);
    }

    #[test]
    fn transaction_commits_and_nesting_fails() {
        let lua = lua_with_db();
        lua.load("DB.transaction(function() DB.execute('INSERT INTO acc VALUES (?, ?)', 'a', 5) end)")
            .exec()
            .unwrap();
        let nested = lua
            .load("DB.transaction(function() DB.transaction(function() end) end)")
            .exec();
        assert!(nested.is_err());
        let n: i64 = lua.load("return #DB.query('SELECT * FROM acc')").eval().unwrap();
        assert_eq!(n, 1);
    }
}
