-- Test-only, unversioned schema and data from the prototype.
CREATE TABLE accounts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL UNIQUE,
    token_hash BLOB NOT NULL,
    created_at INTEGER NOT NULL
);
INSERT INTO accounts VALUES (41, 'old_player', X'00', 123);
CREATE TABLE balances (
    account_id INTEGER PRIMARY KEY,
    balance INTEGER NOT NULL CHECK (balance >= 0),
    updated_at INTEGER NOT NULL
);
INSERT INTO balances VALUES (41, 4321, 123);
CREATE TABLE donations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    donor_account INTEGER NOT NULL,
    receiver_account INTEGER NOT NULL,
    amount INTEGER NOT NULL CHECK (amount > 0),
    created_at INTEGER NOT NULL
);
INSERT INTO donations VALUES (12, 41, 42, 679, 123);
CREATE TABLE chat_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sender_uid INTEGER NOT NULL,
    message TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
INSERT INTO chat_log VALUES (8, 9, 'saved chat', 123);
CREATE TABLE custom_resource (value TEXT);
INSERT INTO custom_resource VALUES ('saved custom data');
CREATE TABLE player_balances (uid INTEGER PRIMARY KEY, balance INTEGER);
INSERT INTO player_balances VALUES (9, 999);
