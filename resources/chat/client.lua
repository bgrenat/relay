-- chat/client.lua — sent to each player at login and run in the client sandbox.
--
-- Event contract:
--
--   send    "relay:chat:send"    (text)              -- reliable NetEvent
--   receive "relay:chat:message" (sender_uid, text)  -- display it
--   receive "relay:chat:error"   (reason)            -- show to the sender

AddEventHandler("relay:chat:message", function(uid, text)
    print(("chat <%s> %s"):format(uid, text))
end)
