use super::*;

fn runtime() -> LuaRuntime {
    LuaRuntime::new(LuaConfig::default(), ":memory:").unwrap()
}

fn event(name: &str, args: Vec<EventArg>) -> NetEvent {
    NetEvent { source: 0, name: name.into(), args }
}

const ECHO: &str = r#"
RegisterNetEvent("t:echo", function(msg)
    TriggerClientEvent("t:echoed", -1, source, msg)
end)
"#;

#[test]
fn client_event_reaches_handler_with_source() {
    let mut rt = runtime();
    rt.load_source("echo", ECHO).unwrap();
    let rep = rt
        .dispatch_client_event(7, &event("t:echo", vec![EventArg::Str("hi".into())]), Instant::now())
        .unwrap();
    assert_eq!(rep, DispatchReport { handlers_run: 1, errors: vec![] });
    let out = rt.take_outgoing();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].target, Target::All);
    assert_eq!(out[0].event.args, vec![EventArg::Int(7), EventArg::Str("hi".into())]);
    assert!(rt.take_outgoing().is_empty());
}

#[test]
fn unregistered_events_cannot_come_from_clients() {
    let mut rt = runtime();
    rt.load_source("r", "AddEventHandler('t:internal', function() end)").unwrap();
    let err = rt
        .dispatch_client_event(1, &event("t:internal", vec![]), Instant::now())
        .unwrap_err();
    assert!(matches!(err, LuaRuntimeError::NotNetEvent(_)));
    assert!(matches!(
        rt.dispatch_client_event(1, &event("bad name", vec![]), Instant::now()),
        Err(LuaRuntimeError::InvalidEventName(_))
    ));
}

#[test]
fn rate_limit_per_player_and_event() {
    let mut rt = LuaRuntime::new(
        LuaConfig { max_events_per_second: 3, ..LuaConfig::default() },
        ":memory:",
    )
    .unwrap();
    rt.load_source("echo", ECHO).unwrap();
    let t = Instant::now();
    let ev = event("t:echo", vec![]);
    let ok = (0..10).filter(|_| rt.dispatch_client_event(1, &ev, t).is_ok()).count();
    assert_eq!(ok, 3);
    assert!(rt.dispatch_client_event(2, &ev, t).is_ok(), "other player unaffected");
}

#[test]
fn runaway_handler_times_out_without_killing_others() {
    let mut rt = runtime();
    rt.load_source("bad", "RegisterNetEvent('t:x', function() while true do end end)")
        .unwrap();
    rt.load_source("good", "AddEventHandler('t:x', function() TriggerClientEvent('t:ok', 1) end)")
        .unwrap();
    let started = Instant::now();
    let rep = rt.dispatch_client_event(1, &event("t:x", vec![]), started).unwrap();
    assert!(started.elapsed() < Duration::from_millis(500));
    assert_eq!(rep.handlers_run, 2);
    assert_eq!(rep.errors.len(), 1);
    assert!(rep.errors[0].contains(sandbox::TIMEOUT_MESSAGE), "{:?}", rep.errors);
    assert_eq!(rt.take_outgoing().len(), 1);
}

#[test]
fn runaway_top_level_fails_load() {
    let mut rt = runtime();
    assert!(rt.load_source("loop", "while true do end").is_err());
    assert_eq!(rt.resource_names().count(), 0);
}

#[test]
fn resources_do_not_share_globals_but_share_db() {
    let mut rt = runtime();
    rt.load_source("a", "secret = 1 DB.execute('CREATE TABLE t (v INTEGER)') DB.execute('INSERT INTO t VALUES (?)', 42)")
        .unwrap();
    rt.load_source(
        "b",
        "RegisterNetEvent('t:peek', function()
            TriggerClientEvent('t:seen', -1, secret, DB.query('SELECT v FROM t')[1].v)
        end)",
    )
    .unwrap();
    rt.dispatch_client_event(1, &event("t:peek", vec![]), Instant::now()).unwrap();
    assert_eq!(rt.take_outgoing()[0].event.args, vec![EventArg::Nil, EventArg::Int(42)]);
}

#[test]
fn trigger_server_event_is_local_and_loop_guarded() {
    let mut rt = runtime();
    rt.load_source(
        "r",
        "AddEventHandler('t:start', function() TriggerServerEvent('t:next', 5) end)
         AddEventHandler('t:next', function(n) TriggerClientEvent('t:got', -1, n, source) end)
         AddEventHandler('t:loop', function() TriggerServerEvent('t:loop') end)",
    )
    .unwrap();
    let rep = rt.trigger_server_event("t:start", &[]);
    assert!(rep.errors.is_empty());
    assert_eq!(rt.take_outgoing()[0].event.args, vec![EventArg::Int(5), EventArg::Int(-1)]);

    let rep = rt.trigger_server_event("t:loop", &[]);
    assert_eq!(rep.errors.len(), 1, "infinite chain is cut");
}

#[test]
fn shipped_resources_load() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources");
    let mut rt = runtime();
    for name in ["chat", "money_donor"] {
        if let Err(e) = rt.load_resource(name, &root.join(name)) {
            panic!("{name}: {e}");
        }
    }
}

#[test]
fn endless_sql_query_is_interrupted_by_the_call_budget() {
    let mut rt = LuaRuntime::new(LuaConfig::default(), ":memory:").unwrap();
    rt.load_source(
        "slow",
        "AddEventHandler('t:slow', function()
            DB.query('WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c) SELECT count(*) FROM c')
        end)",
    )
    .unwrap();
    let started = std::time::Instant::now();
    let report = rt.trigger_server_event("t:slow", &[]);
    assert_eq!(report.errors.len(), 1, "{report:?}");
    assert!(started.elapsed() < std::time::Duration::from_secs(1));
    // The connection is usable afterwards.
    assert!(rt.database().query("SELECT 1", &[]).is_ok());
}

#[test]
fn client_script_reacts_to_events_and_has_no_database() {
    let mut rt = LuaRuntime::new(LuaConfig::default(), ":memory:").unwrap();
    rt.load_client_script(
        "c",
        "assert(DB == nil and TriggerClientEvent == nil)
         AddEventHandler('t:ping', function(n) TriggerServerEvent('t:pong', n + 1) end)",
    )
    .unwrap();
    let report = rt.trigger_server_event("t:ping", &[relay_protocol::EventArg::Int(1)]);
    assert!(report.errors.is_empty(), "{report:?}");
    let out = rt.take_outgoing();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].event.name, "t:pong");
    assert_eq!(out[0].event.args, vec![relay_protocol::EventArg::Int(2)]);
}
