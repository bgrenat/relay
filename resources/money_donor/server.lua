-- money_donor/server.lua — player-to-player money transfer, server-authoritative.
--
-- Client → server : "relay:money:give"    (target_uid, amount)
--                   "relay:money:balance" ()
-- Server → client : "relay:money:sent"     (target_uid, amount, new_balance)  to donor
--                   "relay:money:received" (donor_uid, amount, new_balance)   to receiver
--                   "relay:money:balance"  (balance)
--                   "relay:money:error"    (reason)
--
-- Amounts are whole dollars (integers, never floats). The donor is always the
-- server-provided `source`. Debit, credit and log happen in one transaction,
-- and the debit only succeeds if the balance covers it, so two concurrent
-- gifts can never overdraw an account.
--
-- Balances belong to the persistent account (not the session uid), so money
-- survives reconnects. Targets are given by uid of an online player.

local config = {
    starting_balance = 5000,
    min_amount = 1,
    max_amount = 500000,
    cooldown_seconds = 3,
}

local last_gift = {}  -- donor uid -> os.clock()
local account_of = {} -- online uid -> account id

local function init_db()
    DB.execute([[
        CREATE TABLE IF NOT EXISTS balances (
            account_id INTEGER PRIMARY KEY,
            balance    INTEGER NOT NULL CHECK (balance >= 0),
            updated_at INTEGER NOT NULL
        )
    ]])
    DB.execute([[
        CREATE TABLE IF NOT EXISTS donations (
            id               INTEGER PRIMARY KEY AUTOINCREMENT,
            donor_account    INTEGER NOT NULL,
            receiver_account INTEGER NOT NULL,
            amount       INTEGER NOT NULL CHECK (amount > 0),
            created_at   INTEGER NOT NULL
        )
    ]])
end

local function balance_of(uid)
    local account = account_of[uid]
    if not account then return nil end
    local rows = DB.query("SELECT balance FROM balances WHERE account_id = ?", account)
    return rows[1] and rows[1].balance
end

local function fail(uid, reason)
    TriggerClientEvent("relay:money:error", uid, reason)
end

-- Returns nil if the request is acceptable, otherwise the reason.
local function check_request(donor, target, amount, now)
    if math.type(target) ~= "integer" or math.type(amount) ~= "integer" then
        return "target and amount must be integers"
    end
    if target == donor then
        return "cannot give money to yourself"
    end
    if amount < config.min_amount or amount > config.max_amount then
        return ("amount must be between %d and %d"):format(config.min_amount, config.max_amount)
    end
    if last_gift[donor] and now - last_gift[donor] < config.cooldown_seconds then
        return "wait before giving again"
    end
    if account_of[target] == nil then
        return "unknown player"
    end
    return nil
end

-- Moves money atomically. Errors (and rolls back) if the donor cannot pay.
local function transfer(donor, target, amount)
    local t = os.time()
    local from, to = account_of[donor], account_of[target]
    DB.transaction(function()
        local debited = DB.execute(
            "UPDATE balances SET balance = balance - ?, updated_at = ? WHERE account_id = ? AND balance >= ?",
            amount, t, from, amount)
        if debited ~= 1 then
            error("insufficient funds", 0)
        end
        DB.execute("UPDATE balances SET balance = balance + ?, updated_at = ? WHERE account_id = ?",
                   amount, t, to)
        DB.execute("INSERT INTO donations (donor_account, receiver_account, amount, created_at) VALUES (?, ?, ?, ?)",
                   from, to, amount, t)
    end)
end

RegisterNetEvent("relay:money:give", function(target, amount)
    local donor = source
    local now = os.clock()
    local why = check_request(donor, target, amount, now)
    if why then
        return fail(donor, why)
    end

    local ok, err = pcall(transfer, donor, target, amount)
    if not ok then
        return fail(donor, tostring(err):find("insufficient funds") and "insufficient funds" or "transfer failed")
    end

    last_gift[donor] = now
    TriggerClientEvent("relay:money:sent", donor, target, amount, balance_of(donor))
    TriggerClientEvent("relay:money:received", target, donor, amount, balance_of(target))
end)

RegisterNetEvent("relay:money:balance", function()
    TriggerClientEvent("relay:money:balance", source, balance_of(source) or 0)
end)

-- First login ever: open the account with the starting balance.
AddEventHandler("relay:player_joined", function(uid, account)
    account_of[uid] = account
    DB.execute("INSERT OR IGNORE INTO balances (account_id, balance, updated_at) VALUES (?, ?, ?)",
               account, config.starting_balance, os.time())
end)

AddEventHandler("relay:player_left", function(uid)
    last_gift[uid] = nil
    account_of[uid] = nil
end)

AddEventHandler("relay:server_started", function()
    init_db()
    print("money_donor ready")
end)
