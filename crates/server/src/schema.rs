//! Append-only server database migrations, run before resource loading.

use relay_lua::db::Database;

const MIGRATIONS: &[&str] = &[include_str!("../migrations/001_initial.sql")];

/// Upgrades a fresh or legacy database atomically; refuses newer schemas.
/// Custom resource tables and the unmappable legacy `player_balances` table
/// are preserved. Add a new SQL file and append it; never edit applied steps.
pub fn migrate(db: &Database) -> rusqlite::Result<()> {
    db.migrate(MIGRATIONS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{accounts, config::ServerConfig, server::Server};
    use rusqlite::{Connection, types::Value};
    use sha2::{Digest, Sha256};

    #[test]
    fn legacy_database_starts_twice_with_accounts_and_resource_data_intact() {
        let unique = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("relay-legacy-{}-{unique}.db", std::process::id()));
        // This fixed fixture is the schema before versioning, not migration output.
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(include_str!("../migrations/fixtures/legacy.sql")).unwrap();
        conn.execute("UPDATE accounts SET token_hash = ?", [Sha256::digest(b"saved-token").to_vec()]).unwrap();
        drop(conn);

        for _ in 0..2 {
            let cfg = ServerConfig {
                db_path: path.to_string_lossy().into_owned(),
                resources_dir: concat!(env!("CARGO_MANIFEST_DIR"), "/../../resources").into(),
                enabled_resources: vec!["chat".into(), "money_donor".into()],
                ..ServerConfig::default()
            };
            let server = Server::with_bind_addr(&cfg, "127.0.0.1:0".parse().unwrap()).unwrap();
            // Inspect the same file through a separate connection after startup.
            let db = Database::open(&cfg.db_path).unwrap();
            let login = accounts::login(&db, "old_player", Some("saved-token")).unwrap();
            assert_eq!(login.account_id, 41);
            assert_eq!(login.new_token, None);
            for (sql, expected) in [
                ("SELECT version FROM schema_version", Value::Integer(1)),
                ("SELECT balance FROM balances WHERE account_id = 41", Value::Integer(4321)),
                ("SELECT amount FROM donations WHERE id = 12", Value::Integer(679)),
                ("SELECT message FROM chat_log WHERE id = 8", Value::Text("saved chat".into())),
                ("SELECT value FROM custom_resource", Value::Text("saved custom data".into())),
                ("SELECT balance FROM player_balances WHERE uid = 9", Value::Integer(999)),
            ] {
                assert_eq!(db.query(sql, &[]).unwrap()[0][0].1, expected, "{sql}");
            }
            drop(db);
            drop(server);
        }
        std::fs::remove_file(path).unwrap();
    }
}
