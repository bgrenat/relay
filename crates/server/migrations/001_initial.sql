-- Adopt the existing unversioned schema without replacing any table or row.
CREATE TABLE IF NOT EXISTS accounts (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE,
    token_hash BLOB NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS chat_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    sender_uid INTEGER NOT NULL,
    message    TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS balances (
    account_id INTEGER PRIMARY KEY,
    balance    INTEGER NOT NULL CHECK (balance >= 0),
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS donations (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    donor_account    INTEGER NOT NULL,
    receiver_account INTEGER NOT NULL,
    amount           INTEGER NOT NULL CHECK (amount > 0),
    created_at       INTEGER NOT NULL
);
