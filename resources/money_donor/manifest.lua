-- money_donor — player-to-player money transfer (metadata only, not executed yet).
return {
    name = "money_donor",
    version = "1.0.0",
    description = "Atomic money transfer between players, validated by the server.",
    server_script = "server.lua",
    client_script = "client.lua",
    tags = { "economy" },
}
