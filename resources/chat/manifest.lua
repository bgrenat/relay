-- chat — text chat with SQLite log (metadata only, not executed yet).
return {
    name = "chat",
    version = "1.0.0",
    description = "Server-authoritative text chat with persistent log.",
    server_script = "server.lua",
    client_script = "client.lua",
    tags = { "social" },
}
