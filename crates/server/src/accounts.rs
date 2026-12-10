//! Persistent player accounts: name + secret token, only the token's hash stored.
//!
//! First login with a new name creates the account and returns a random token
//! the client must keep; later logins present that token. Tokens travel in
//! clear over UDP in this prototype: fine on a LAN, not on the internet.

use relay_lua::db::Database;
use rusqlite::types::Value as SqlValue;
use sha2::{Digest, Sha256};
use thiserror::Error;

/// Bytes of randomness in a token (hex-encoded to twice this length).
const TOKEN_BYTES: usize = 32;
/// Account name length bounds.
const NAME_LEN: std::ops::RangeInclusive<usize> = 3..=24;

/// Why a login was refused. Messages are safe to send to clients.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum LoginError {
    /// Name has the wrong length or characters.
    #[error("name must be 3-24 characters of A-Z a-z 0-9 _ -")]
    InvalidName,
    /// Creating an account whose name exists.
    #[error("name already taken")]
    NameTaken,
    /// Unknown name or wrong token (deliberately indistinguishable).
    #[error("invalid credentials")]
    InvalidCredentials,
    /// Storage failure (details logged server-side only).
    #[error("server error")]
    Storage,
}

/// Successful login.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Login {
    /// Stable account id.
    pub account_id: i64,
    /// Account name.
    pub name: String,
    /// Freshly created token, only on account creation. The client must save it.
    pub new_token: Option<String>,
}

/// Upgrades the server schema, including `accounts`, before any account access.
pub fn init(db: &Database) -> rusqlite::Result<()> {
    crate::schema::migrate(db)
}

/// Logs in `name` with `token`, or creates the account when `token` is `None`.
pub fn login(db: &Database, name: &str, token: Option<&str>) -> Result<Login, LoginError> {
    if !valid_name(name) {
        return Err(LoginError::InvalidName);
    }
    match token {
        None => create(db, name),
        Some(t) => verify(db, name, t),
    }
}

/// Admin: replaces the token of account `name` and returns the new one.
/// The old token stops working immediately.
pub fn reset_token(db: &Database, name: &str) -> Result<String, LoginError> {
    if !valid_name(name) {
        return Err(LoginError::InvalidName);
    }
    let token = new_token()?;
    let params = [SqlValue::Blob(hash(&token)), SqlValue::Text(name.into())];
    match db.execute("UPDATE accounts SET token_hash = ? WHERE name = ?", &params).map_err(storage)? {
        0 => Err(LoginError::InvalidCredentials),
        _ => Ok(token),
    }
}

/// Name of account `id`, if it exists.
pub fn name_of(db: &Database, id: i64) -> Option<String> {
    let rows = db.query("SELECT name FROM accounts WHERE id = ?", &[SqlValue::Integer(id)]).ok()?;
    match rows.into_iter().next()?.into_iter().next()?.1 {
        SqlValue::Text(name) => Some(name),
        _ => None,
    }
}

/// True if `name` is 3..=24 chars of `[A-Za-z0-9_-]`.
pub fn valid_name(name: &str) -> bool {
    NAME_LEN.contains(&name.len()) && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn create(db: &Database, name: &str) -> Result<Login, LoginError> {
    let token = new_token()?;
    let now = unix_now();
    let params = [SqlValue::Text(name.into()), SqlValue::Blob(hash(&token)), SqlValue::Integer(now)];
    match db.execute("INSERT INTO accounts (name, token_hash, created_at) VALUES (?, ?, ?)", &params) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == rusqlite::ErrorCode::ConstraintViolation => {
            return Err(LoginError::NameTaken);
        }
        Err(e) => return Err(storage(e)),
    }
    let (account_id, _) = lookup(db, name)?.ok_or(LoginError::Storage)?;
    Ok(Login { account_id, name: name.into(), new_token: Some(token) })
}

fn verify(db: &Database, name: &str, token: &str) -> Result<Login, LoginError> {
    let (account_id, stored) = lookup(db, name)?.ok_or(LoginError::InvalidCredentials)?;
    if !constant_time_eq(&stored, &hash(token)) {
        return Err(LoginError::InvalidCredentials);
    }
    Ok(Login { account_id, name: name.into(), new_token: None })
}

fn lookup(db: &Database, name: &str) -> Result<Option<(i64, Vec<u8>)>, LoginError> {
    let rows = db
        .query("SELECT id, token_hash FROM accounts WHERE name = ?", &[SqlValue::Text(name.into())])
        .map_err(storage)?;
    Ok(rows.into_iter().next().and_then(|row| match (&row[0].1, &row[1].1) {
        (SqlValue::Integer(id), SqlValue::Blob(h)) => Some((*id, h.clone())),
        _ => None,
    }))
}

fn new_token() -> Result<String, LoginError> {
    let mut bytes = [0u8; TOKEN_BYTES];
    getrandom::getrandom(&mut bytes).map_err(|e| {
        log::error!("accounts: OS randomness failed: {e}");
        LoginError::Storage
    })?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

fn hash(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn storage(e: rusqlite::Error) -> LoginError {
    log::error!("accounts: {e}");
    LoginError::Storage
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Database {
        let db = Database::open(":memory:").unwrap();
        init(&db).unwrap();
        db
    }

    #[test]
    fn create_then_login_with_token() {
        let db = db();
        let created = login(&db, "alice", None).unwrap();
        let token = created.new_token.clone().unwrap();
        assert_eq!(token.len(), TOKEN_BYTES * 2);
        let again = login(&db, "alice", Some(&token)).unwrap();
        assert_eq!(again.account_id, created.account_id);
        assert_eq!(again.new_token, None);
    }

    #[test]
    fn wrong_token_unknown_name_and_taken_name() {
        let db = db();
        login(&db, "alice", None).unwrap();
        assert_eq!(login(&db, "alice", Some("nope")), Err(LoginError::InvalidCredentials));
        assert_eq!(login(&db, "bob", Some("nope")), Err(LoginError::InvalidCredentials));
        assert_eq!(login(&db, "alice", None), Err(LoginError::NameTaken));
    }

    #[test]
    fn reset_token_replaces_old_one() {
        let db = db();
        let created = login(&db, "alice", None).unwrap();
        let old = created.new_token.unwrap();
        let new = reset_token(&db, "alice").unwrap();
        assert_ne!(old, new);
        assert_eq!(login(&db, "alice", Some(&old)), Err(LoginError::InvalidCredentials));
        assert_eq!(login(&db, "alice", Some(&new)).unwrap().account_id, created.account_id);
        assert_eq!(reset_token(&db, "nobody"), Err(LoginError::InvalidCredentials));
        assert_eq!(reset_token(&db, "x"), Err(LoginError::InvalidName));
    }

    #[test]
    fn names_are_validated() {
        let db = db();
        for bad in ["ab", "has space", "x".repeat(25).as_str(), "é_accent", "a;DROP"] {
            assert_eq!(login(&db, bad, None), Err(LoginError::InvalidName), "{bad}");
        }
        assert!(valid_name("Player_01-x"));
    }

    #[test]
    fn tokens_are_unique_and_only_hash_is_stored() {
        let db = db();
        let a = login(&db, "alice", None).unwrap().new_token.unwrap();
        let b = login(&db, "bob", None).unwrap().new_token.unwrap();
        assert_ne!(a, b);
        let rows = db.query("SELECT token_hash FROM accounts", &[]).unwrap();
        for row in rows {
            match &row[0].1 {
                SqlValue::Blob(h) => assert_eq!(h.len(), 32),
                other => panic!("{other:?}"),
            }
        }
    }
}
