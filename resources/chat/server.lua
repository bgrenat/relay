-- chat/server.lua — text chat, server-authoritative.
--
-- Client → server : "relay:chat:send" (text)
-- Server → all    : "relay:chat:message" (sender_uid, text)
-- Server → sender : "relay:chat:error" (reason)
--
-- Messages are stored in SQLite table chat_log. The sender is always the
-- server-provided `source`, never a client argument.

local config = {
    max_message_length = 256,  -- bytes after trimming
    cooldown_seconds = 0.5,    -- per sender, on top of the runtime rate limit
}

local last_sent = {}  -- uid -> os.clock() of last accepted message

local function init_db()
    DB.execute([[
        CREATE TABLE IF NOT EXISTS chat_log (
            id         INTEGER PRIMARY KEY AUTOINCREMENT,
            sender_uid INTEGER NOT NULL,
            message    TEXT    NOT NULL,
            created_at INTEGER NOT NULL
        )
    ]])
end

-- Trims, strips control characters, enforces length. Returns text or nil, reason.
local function clean(text)
    if type(text) ~= "string" then
        return nil, "message must be text"
    end
    text = text:gsub("%c", ""):match("^%s*(.-)%s*$")
    if #text == 0 then
        return nil, "empty message"
    end
    if #text > config.max_message_length then
        return nil, "message too long (max " .. config.max_message_length .. ")"
    end
    if not utf8.len(text) then
        return nil, "message is not valid UTF-8"
    end
    return text
end

RegisterNetEvent("relay:chat:send", function(text)
    local sender = source
    local now = os.clock()
    if last_sent[sender] and now - last_sent[sender] < config.cooldown_seconds then
        TriggerClientEvent("relay:chat:error", sender, "slow down")
        return
    end

    local message, why = clean(text)
    if not message then
        TriggerClientEvent("relay:chat:error", sender, why)
        return
    end

    last_sent[sender] = now
    DB.execute("INSERT INTO chat_log (sender_uid, message, created_at) VALUES (?, ?, ?)",
               sender, message, os.time())
    TriggerClientEvent("relay:chat:message", -1, sender, message)
end)

AddEventHandler("relay:player_left", function(uid)
    last_sent[uid] = nil
end)

AddEventHandler("relay:server_started", function()
    init_db()
    print("chat ready")
end)
