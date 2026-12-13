//! Runtime tests: an end-to-end run against an embedded broker, a temp SQLite file and the
//! real HTTP listener, plus failure paths.

use std::net::TcpListener as StdListener;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use energybrain_core::clock::SimClock;
use energybrain_core::engine::PersistedState;
use energybrain_core::mode::Mode;
use energybrain_core::units::Celsius;
use rumqttc::{AsyncClient, Event, MqttOptions, Packet, QoS};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::*;

const NOW: &str = "2026-11-15T17:30:00Z";
const SETPOINT: &str = "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1";

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn free_port() -> u16 {
    StdListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// An embedded rumqttd broker on a free port requiring `user`/`pass`.
fn broker() -> u16 {
    let port = free_port();
    broker_on(port);
    port
}

/// An embedded rumqttd broker on `port` requiring `user`/`pass`.
fn broker_on(port: u16) {
    let toml = format!(
        r#"
        id = 0
        [router]
        id = 0
        max_connections = 100
        max_outgoing_packet_count = 200
        max_segment_size = 1048576
        max_segment_count = 10
        [v4.1]
        name = "v4-1"
        listen = "127.0.0.1:{port}"
        next_connection_delay_ms = 1
        [v4.1.connections]
        connection_timeout_ms = 5000
        max_payload_size = 65536
        max_inflight_count = 100
        dynamic_filters = true
        [v4.1.connections.auth]
        user = "pass"
        "#
    );
    let config: rumqttd::Config = toml::from_str(&toml).unwrap();
    std::thread::spawn(move || {
        let _ = rumqttd::Broker::new(config).start();
    });
}

fn config(mqtt_port: u16, store: &Path) -> Config {
    let text = format!(
        r#"
        [mqtt]
        host = "127.0.0.1"
        port = {mqtt_port}
        username = "user"
        password = "pass"
        [store]
        path = "{}"
        [meter]
        topic = "tibber"
        [tariff]
        tiers = [{{ to_kw = 5, price = 233 }}, {{ price = 397 }}]
        target_kw = 5
        [[device]]
        id = "bathroom"
        name = "Bathroom"
        kind = "floor"
        priority = 1
        [device.setpoint]
        get = "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1"
        set = "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set"
        [device.power]
        get = "zwave/Bathroom/Floor_bathroom/50/1/value/66049"
        unit = "W"
        [device.energy]
        get = "zwave/Bathroom/Floor_bathroom/50/1/value/65537"
        unit = "kWh"
        "#,
        store.display()
    );
    energybrain_config::parse(&text, &|_| None).unwrap()
}

async fn runtime(cfg: Config, store: Box<dyn Store>, events: EventQuery) -> (Runtime, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let rt = Runtime {
        history: sqlite_history(cfg.store_path.clone()),
        plans: sqlite_plans(cfg.store_path.clone()),
        config: cfg,
        clock: Arc::new(SimClock::new(ts(NOW))),
        store,
        events,
        listener,
        tick: Duration::from_millis(50),
        retry_delay: Duration::from_millis(50),
        charger: None,
        site_root: "target/site".into(),
        house: None,
    };
    (rt, port)
}

async fn http_get(port: u16, path: &str) -> String {
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = format!("GET {path} HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n");
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

/// Posts an MCP `initialize` to `/mcp`.
async fn mcp_initialize(port: u16) -> String {
    let body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}"#;
    let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = format!(
        "POST /mcp HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\
         Content-Type: application/json\r\nAccept: application/json, text/event-stream\r\n\
         Content-Length: {}\r\n\r\n{body}",
        body.len()
    );
    s.write_all(req.as_bytes()).await.unwrap();
    let mut out = String::new();
    s.read_to_string(&mut out).await.unwrap();
    out
}

fn fixture(name: &str) -> Vec<u8> {
    let path = format!(
        "{}/../../tests/fixtures/han/{name}.hex",
        env!("CARGO_MANIFEST_DIR")
    );
    let hex = std::fs::read_to_string(path).unwrap();
    let hex = hex.trim();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

/// A plain MQTT client standing in for the Pulse, the thermostats and HomeKit.
struct World {
    client: AsyncClient,
    seen: mpsc::UnboundedReceiver<(String, String)>,
}

impl World {
    async fn connect(port: u16) -> Self {
        let mut opts = MqttOptions::new("world", "127.0.0.1", port);
        opts.set_credentials("user", "pass");
        let (client, mut eventloop) = AsyncClient::new(opts, 64);
        client.subscribe("zwave/#", QoS::AtLeastOnce).await.unwrap();
        client.subscribe("cmnd/#", QoS::AtLeastOnce).await.unwrap();
        client.subscribe("ev/#", QoS::AtLeastOnce).await.unwrap();
        client
            .subscribe("energybrain/#", QoS::AtLeastOnce)
            .await
            .unwrap();
        let (tx, seen) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                match eventloop.poll().await {
                    Ok(Event::Incoming(Packet::Publish(p))) => {
                        let payload = String::from_utf8_lossy(&p.payload).into_owned();
                        let _ = tx.send((p.topic, payload));
                    }
                    Ok(_) => {}
                    Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
                }
            }
        });
        Self { client, seen }
    }

    async fn send(&self, topic: &str, payload: impl Into<Vec<u8>>) {
        self.client
            .publish(topic, QoS::AtLeastOnce, false, payload.into())
            .await
            .unwrap();
    }

    async fn expect(&mut self, topic: &str, payload: &str) {
        timeout(Duration::from_secs(10), async {
            while let Some((t, p)) = self.seen.recv().await {
                if t == topic && p == payload {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never saw {topic} = {payload}"));
    }

    /// Waits until every pair has been seen, in any order. Use it for retained state: if
    /// this client subscribes after energybrain published it, the broker delivers the
    /// retained topics in no particular order, and a chain of `expect`s would skip some.
    async fn expect_all(&mut self, wanted: &[(&str, &str)]) {
        let mut missing = wanted.to_vec();
        timeout(Duration::from_secs(10), async {
            while let Some((t, p)) = self.seen.recv().await {
                missing.retain(|&(topic, payload)| (topic, payload) != (t.as_str(), p.as_str()));
                if missing.is_empty() {
                    return;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("never saw {missing:?}"));
    }
}

#[test]
fn version_is_the_package_version() {
    assert_eq!(version(), "0.1.0");
}

#[test]
fn system_clock_reads_the_real_time() {
    assert!(SystemClock.now() > ts("2026-01-01T00:00:00Z"));
}

#[test]
fn event_lookup_reports_store_errors() {
    let dir = tempfile::tempdir().unwrap();
    let query = sqlite_events(dir.path().to_owned());
    assert!(query(None, 10).unwrap_err().starts_with("sqlite: "));
}

#[test]
fn history_reads_what_each_view_needs() {
    use energybrain_core::energy::{HourEnergy, Quality};
    use energybrain_core::io::{Event, EventKind};
    use energybrain_core::time::HourStart;
    use energybrain_core::units::Kwh;

    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("h.db");
    let hour = HourStart::containing(ts("2026-11-15T17:00:00Z"));
    SqliteStore::open(&db)
        .unwrap()
        .apply(&[
            Output::PersistHour(HourEnergy {
                hour,
                kwh: Kwh::new(4.2),
                quality: Quality::Measured,
            }),
            Output::PersistDeviceHour {
                device: energybrain_core::ids::DeviceId::new("bathroom").unwrap(),
                hour,
                kwh: Kwh::new(1.1),
            },
            Output::PersistEvent(Event {
                at: ts("2026-11-15T17:20:00Z"),
                mode: Mode::Observe,
                kind: EventKind::ModeChanged {
                    from: Mode::Observe,
                    to: Mode::Active,
                },
            }),
        ])
        .unwrap();
    let query = sqlite_history(db);
    let (from, to) = (ts("2026-11-15T00:00:00Z"), ts("2026-11-16T00:00:00Z"));
    let full = query(from, to, Detail::Full).unwrap();
    assert_eq!(
        (full.hours.len(), full.device_hours.len(), full.events.len()),
        (1, 1, 1)
    );
    assert_eq!(
        query(from, to, Detail::Hours).unwrap(),
        History {
            hours: full.hours,
            device_hours: full.device_hours,
            ..History::default()
        }
    );
    assert_eq!(query(from, to, Detail::Shed).unwrap(), History::default());
    let events = |kinds, device: Option<&str>| {
        let filter = energybrain_http::EventFilter {
            kinds,
            device: device.map(|d| DeviceId::new(d).unwrap()),
            limit: 10,
        };
        query(from, to, Detail::Events(filter)).unwrap()
    };
    assert_eq!(
        events(Some(&["mode_changed"]), None),
        History {
            events: full.events.clone(),
            ..History::default()
        }
    );
    assert_eq!(events(None, Some("bathroom")), History::default());
    let broken = sqlite_history(dir.path().to_owned());
    assert!(
        broken(from, to, Detail::Hours)
            .unwrap_err()
            .starts_with("sqlite: ")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_shed_report_and_restore_on_shutdown() {
    let mqtt_port = broker();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("eb.db");
    let cfg = config(mqtt_port, &db);
    let store = Box::new(SqliteStore::open(&db).unwrap());
    let (rt, http_port) = runtime(cfg, store, sqlite_events(db.clone())).await;
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(rt, async {
        let _ = stopped.await;
    }));

    let mut world = World::connect(mqtt_port).await;
    // First start: observe mode, announced retained.
    world.expect("energybrain/mode", "observe").await;

    world.send(SETPOINT, "26.5").await;
    world
        .send("zwave/Bathroom/Floor_bathroom/50/1/value/66049", "1500")
        .await;
    world
        .send(
            "zwave/Bathroom/Floor_bathroom/50/1/value/65537",
            "not a number",
        )
        .await;
    world
        .send("tibber", br#"{"status":{"rssi":-57}}"#.to_vec())
        .await;
    // The meter reports 6.4 kW: far above the 4.7 kWh limit. In observe mode the guard
    // sheds Bathroom on paper only (status topics, no write).
    world.send("tibber", fixture("kaifa_ma304h3e_list1")).await;
    world.expect("energybrain/peakguard/active", "1").await;
    world.expect("energybrain/device/bathroom/shed", "1").await;
    // Going active makes it real.
    // (The write comes before the status publish within one tick.)
    world.send("energybrain/mode/set", "active").await;
    world.expect(&format!("{SETPOINT}/set"), "22.5").await;
    world.expect("energybrain/mode", "active").await;
    world.send(SETPOINT, "22.5").await; // the thermostat's echo

    let health = http_get(http_port, "/healthz").await;
    assert!(health.starts_with("HTTP/1.1 200"), "{health}");
    let events = http_get(http_port, "/api/events").await;
    assert!(events.contains(r#""type":"shed""#), "{events}");
    // The MCP endpoint is mounted next to them.
    let mcp = mcp_initialize(http_port).await;
    assert!(mcp.contains(r#""name":"energybrain""#), "{mcp}");
    // The web app's pages render from the status and the store. The clock stands still, so
    // the sample log holds the first status only (17:30Z, embedded in the page's resolved
    // data).
    let dashboard = http_get(http_port, "/").await;
    assert!(dashboard.starts_with("HTTP/1.1 200"), "{dashboard}");
    assert!(dashboard.contains("This month"), "{dashboard}");
    // Installable on a phone's home screen.
    assert!(
        dashboard.contains(r#"<link rel="manifest" href="/manifest.webmanifest">"#),
        "{dashboard}"
    );
    let day = http_get(http_port, "/energy").await;
    assert!(day.contains("Sunday 15 November 2026"), "{day}");
    assert!(day.contains("[1794763800]"), "{day}");
    let month = http_get(http_port, "/energy/month").await;
    assert!(month.contains("November 2026"), "{month}");
    let events = http_get(http_port, "/events?kind=shed").await;
    assert!(events.contains("Would shed"), "{events}");
    let device = http_get(http_port, "/devices/bathroom").await;
    assert!(device.contains("Setpoint"), "{device}");

    // Stopping restores Bathroom and keeps everything for the next start.
    stop.send(()).unwrap();
    world.expect(&format!("{SETPOINT}/set"), "26.5").await;
    timeout(Duration::from_secs(10), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let state = SqliteStore::open(&db)
        .unwrap()
        .load(ts("2026-11-01T00:00:00Z"))
        .unwrap();
    assert_eq!(state.mode, Some(Mode::Active));
    let bathroom = &state.devices[&energybrain_core::ids::DeviceId::new("bathroom").unwrap()];
    assert_eq!(bathroom.base, Some(Celsius::new(26.5)));
    assert_eq!(
        bathroom.last_write.map(|(v, _)| v),
        Some(Celsius::new(26.5))
    );
    assert_eq!(
        bathroom.heating_kw,
        Some(energybrain_core::units::Kw::new(1.5))
    );
}

#[tokio::test]
async fn a_heat_pump_is_set_back_over_ir_and_its_restore_repeated_on_shutdown() {
    let mqtt_port = broker();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("eb.db");
    let mut cfg = config(mqtt_port, &db);
    let hp = energybrain_config::parse(
        r#"
        [mqtt]
        host = "x"
        [meter]
        topic = "tibber"
        [tariff]
        tiers = [{ to_kw = 5, price = 233 }, { price = 397 }]
        target_kw = 5
        [[device]]
        id = "hp"
        kind = "heat_pump"
        priority = 1
        setpoint = 24
        repeat_after_secs = 1
        resend_minutes = 1
        [device.command]
        set = "cmnd/hp/IRhvac"
        template = '{"Vendor":"MITSUBISHI_AC","Power":"On","Mode":"Heat","Temp":{value}}'
        [device.remote]
        get = "tele/hp/RESULT"
        json = "IrReceived.IRHVAC.Temp"
        match = { "IrReceived.IRHVAC.Vendor" = "MITSUBISHI_AC" }
        heating = { "IrReceived.IRHVAC.Power" = "On", "IrReceived.IRHVAC.Mode" = "Heat" }
        "#,
        &|_| None,
    )
    .unwrap();
    cfg.engine.devices = hp.engine.devices;
    cfg.topics.reads = hp.topics.reads;
    cfg.topics.setpoints = Vec::new();
    cfg.topics.commands = hp.topics.commands;
    cfg.topics.sheddable = hp.topics.sheddable;
    let store = Box::new(SqliteStore::open(&db).unwrap());
    let (rt, _) = runtime(cfg, store, sqlite_events(db.clone())).await;
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(rt, async {
        let _ = stopped.await;
    }));

    let mut world = World::connect(mqtt_port).await;
    world.expect("energybrain/mode", "observe").await;
    // The blaster saw the remote set 23 °C: the new base.
    let remote = std::fs::read(
        env!("CARGO_MANIFEST_DIR").to_owned()
            + "/../../tests/fixtures/tasmota/mitsubishi_heat_23.json",
    )
    .unwrap();
    world.send("tele/hp/RESULT", remote).await;
    world.send("tibber", fixture("kaifa_ma304h3e_list1")).await;
    world.expect("energybrain/device/hp/shed", "1").await;
    world.send("energybrain/mode/set", "active").await;
    let command =
        |t: u8| format!(r#"{{"Vendor":"MITSUBISHI_AC","Power":"On","Mode":"Heat","Temp":{t}}}"#);
    world.expect("cmnd/hp/IRhvac", &command(19)).await;

    // Stopping restores the base, and sends it again a second later.
    stop.send(()).unwrap();
    world.expect("cmnd/hp/IRhvac", &command(23)).await;
    world.expect("cmnd/hp/IRhvac", &command(23)).await;
    timeout(Duration::from_secs(10), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let state = SqliteStore::open(&db)
        .unwrap()
        .load(ts("2026-11-01T00:00:00Z"))
        .unwrap();
    let hp = &state.devices[&energybrain_core::ids::DeviceId::new("hp").unwrap()];
    assert_eq!(
        hp.heat_pump_base,
        Some((
            energybrain_core::heat_pump::HeatPumpState::Heating(Celsius::new(23.0)),
            Celsius::new(24.0)
        ))
    );
}

/// A store that can fail on demand.
struct FailingStore {
    load_fails: bool,
}

impl Store for FailingStore {
    fn load(&self, _: Timestamp) -> Result<PersistedState, StoreError> {
        if self.load_fails {
            Err(StoreError::Corrupt("disk on fire".to_owned()))
        } else {
            Ok(PersistedState::default())
        }
    }

    fn apply(&mut self, _: &[Output]) -> Result<(), StoreError> {
        Err(StoreError::Corrupt("read-only".to_owned()))
    }
}

fn no_events() -> EventQuery {
    Arc::new(|_, _| Ok(vec![]))
}

#[tokio::test]
async fn a_failing_load_stops_startup() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = config(free_port(), &dir.path().join("x.db"));
    let (rt, _) = runtime(
        cfg,
        Box::new(FailingStore { load_fails: true }),
        no_events(),
    )
    .await;
    let err = run(rt, std::future::pending()).await.unwrap_err();
    assert_eq!(err.to_string(), "corrupt store: disk on fire");
    assert_eq!(
        no_events()(None, 1).unwrap(),
        Vec::<serde_json::Value>::new()
    );
}

/// Also the only deterministic test of `Sink::republish` with something to send: statuses
/// published while the broker is down are retained and re-sent once it comes up. (In the
/// end-to-end test the `ConnAck` usually beats the first tick, leaving nothing to republish.)
#[tokio::test]
async fn dead_broker_and_failing_writes_keep_running_and_stop_cleanly() {
    let dir = tempfile::tempdir().unwrap();
    let mqtt_port = free_port();
    let cfg = config(mqtt_port, &dir.path().join("x.db"));
    let (rt, http_port) = runtime(
        cfg,
        Box::new(FailingStore { load_fails: false }),
        no_events(),
    )
    .await;
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(rt, async {
        let _ = stopped.await;
    }));
    tokio::time::sleep(Duration::from_millis(300)).await;
    let health = http_get(http_port, "/healthz").await;
    assert!(health.starts_with("HTTP/1.1 503"), "{health}");
    assert!(health.contains("mqtt disconnected"), "{health}");

    // The broker comes up late: energybrain connects and republishes its retained state.
    broker_on(mqtt_port);
    let mut world = World::connect(mqtt_port).await;
    world.expect("energybrain/mode", "observe").await;
    timeout(Duration::from_secs(10), async {
        while http_get(http_port, "/healthz")
            .await
            .contains("mqtt disconnected")
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    stop.send(()).unwrap();
    timeout(Duration::from_secs(10), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn flushing_skips_events_until_the_disconnect() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    tx.send(TransportEvent::Message {
        topic: "t".to_owned(),
        payload: vec![],
    })
    .unwrap();
    tx.send(TransportEvent::Disconnected("bye".to_owned()))
        .unwrap();
    tx.send(TransportEvent::Connected).unwrap();
    until_disconnected(&mut rx).await;
    assert_eq!(rx.recv().await, Some(TransportEvent::Connected));
    drop(tx);
    until_disconnected(&mut rx).await;
}

/// docs/architecture/system.d2 is hand-written: every workspace crate must have a box there,
/// labelled with its package name (`"energybrain-core\n…` or `"energybrain (app)\n…`).
#[test]
fn architecture_diagram_names_every_crate() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let diagram = std::fs::read_to_string(root.join("docs/architecture/system.d2")).unwrap();
    let mut missing = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let manifest = std::fs::read_to_string(entry.unwrap().path().join("Cargo.toml")).unwrap();
        let name = manifest
            .lines()
            .find_map(|l| l.strip_prefix("name = \""))
            .and_then(|l| l.strip_suffix('"'))
            .unwrap()
            .to_owned();
        if !diagram.contains(&format!("\"{name}\\n")) && !diagram.contains(&format!("\"{name} (")) {
            missing.push(name);
        }
    }
    assert_eq!(
        missing,
        Vec::<String>::new(),
        "add these crates to system.d2"
    );
}

/// The web app's manifest is a static file in `crates/web/public`, outside the
/// gate: it must parse, and every icon it names must exist with its stated size. iOS reads
/// `apple-touch-icon.png` (180 px) instead.
#[test]
fn web_manifest_names_existing_icons_of_the_right_size() {
    let public = Path::new(env!("CARGO_MANIFEST_DIR")).join("../web/public");
    let manifest: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(public.join("manifest.webmanifest")).unwrap(),
    )
    .unwrap();
    assert_eq!(manifest["start_url"], "/");
    assert_eq!(manifest["display"], "standalone");
    let png_size = |file: &str| {
        let bytes = std::fs::read(public.join(file)).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n", "{file} is not a PNG");
        let be = |at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap());
        format!("{}x{}", be(16), be(20))
    };
    for icon in manifest["icons"].as_array().unwrap() {
        let file = icon["src"].as_str().unwrap().trim_start_matches('/');
        let sizes = icon["sizes"].as_str().unwrap();
        if icon["type"] == "image/png" {
            assert_eq!(png_size(file), sizes, "{file}");
        } else {
            assert!(public.join(file).is_file(), "{file}");
        }
    }
    assert_eq!(png_size("apple-touch-icon.png"), "180x180");
}

/// A minimal Easee cloud: a car charging at 15 A, recording every command it gets.
async fn fake_easee() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    use axum::Json;
    use axum::routing::{get, post};
    use serde_json::{Value, json};

    let commands = Arc::new(Mutex::new(Vec::new()));
    let recorded = commands.clone();
    let app = axum::Router::new()
        .route(
            "/api/accounts/login",
            post(|| async {
                Json(json!({"accessToken": "a", "expiresIn": 3600, "refreshToken": "r"}))
            }),
        )
        .route(
            "/state/{serial}/observations",
            get(|| async {
                Json(json!({"observations": [
                    {"id": 109, "value": 3},
                    {"id": 120, "value": 3.45},
                    {"id": 47, "value": 16},
                    {"id": 114, "value": 15},
                ]}))
            }),
        )
        .route(
            "/api/chargers/{serial}/commands/set_dynamic_charger_current",
            post(move |Json(body): Json<Value>| async move {
                recorded.lock().unwrap().push(body);
                Json(json!({"status": 0}))
            }),
        );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (url, commands)
}

#[tokio::test(flavor = "multi_thread")]
async fn the_charger_is_limited_through_easee_and_released_from_homekit() {
    let mqtt_port = broker();
    let (easee_url, commands) = fake_easee().await;
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("eb.db");
    let mut cfg = config(mqtt_port, &db);
    // The same configuration with an [ev] section pointing at the fake.
    let ev = energybrain_config::parse(
        &format!(
            "{}\n[[device]]\nid = \"car\"\nkind = \"ev_charger\"\npriority = 0\n[device.easee]\nserial = \"EH123456\"\nusername = \"u\"\npassword = \"p\"\napi_url = \"{easee_url}\"\n",
            std::fs::read_to_string(env!("CARGO_MANIFEST_DIR").to_owned() + "/../../docs/config.example.toml").unwrap()
        ),
        &|_| None,
    )
    .unwrap();
    // The charger alone: the example's other devices are not on this broker.
    cfg.engine.devices = ev
        .engine
        .devices
        .iter()
        .filter(|d| d.as_charger().is_some())
        .cloned()
        .collect();
    cfg.topics.sheddable = vec![energybrain_core::ids::DeviceId::new("car").unwrap()];
    let link = energybrain_easee::Link::with_timing(
        ev.easee.unwrap(),
        energybrain_easee::Timing {
            poll_interval: Duration::from_millis(100),
            backoff_min: Duration::from_millis(100),
            backoff_max: Duration::from_millis(100),
        },
    )
    .unwrap();
    let store = Box::new(SqliteStore::open(&db).unwrap());
    let (mut rt, _) = runtime(cfg, store, sqlite_events(db.clone())).await;
    rt.charger = Some(link);
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(rt, async {
        let _ = stopped.await;
    }));

    let mut world = World::connect(mqtt_port).await;
    world
        .expect_all(&[
            ("energybrain/mode", "observe"),
            ("energybrain/device/car/shed_allowed", "1"),
        ])
        .await;
    // 6.4 kW from the meter with the car at 15 A: observe mode limits the charger on paper.
    world.send("tibber", fixture("kaifa_ma304h3e_list1")).await;
    world.expect("energybrain/device/car/shed", "1").await;
    assert!(
        commands.lock().unwrap().is_empty(),
        "observe writes nothing"
    );
    // Active: the limit goes to Easee for real.
    world.send("energybrain/mode/set", "active").await;
    world.expect("energybrain/mode", "active").await;
    timeout(Duration::from_secs(10), async {
        while commands.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        commands.lock().unwrap()[0],
        serde_json::json!({"amps": 6, "minutes": 10})
    );

    // Switching limiting off in HomeKit releases it; stopping then writes nothing more.
    world
        .send("energybrain/device/car/shed_allowed/set", "0")
        .await;
    world
        .expect("energybrain/device/car/shed_allowed", "0")
        .await;
    stop.send(()).unwrap();
    timeout(Duration::from_secs(15), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let sent = commands.lock().unwrap().clone();
    assert_eq!(
        sent.last(),
        Some(&serde_json::json!({"amps": 32, "minutes": 1})),
        "{sent:?}"
    );
    let state = SqliteStore::open(&db)
        .unwrap()
        .load(ts("2026-11-01T00:00:00Z"))
        .unwrap();
    let car = &state.devices[&energybrain_core::ids::DeviceId::new("car").unwrap()];
    assert_eq!(car.shed_allowed, Some(false));
    assert_eq!(car.charger_write, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_mapped_charger_is_read_and_limited_over_mqtt() {
    let mqtt_port = broker();
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("eb.db");
    let cfg = config(mqtt_port, &db);
    let text = r#"
[[device]]
id = "car"
kind = "ev_charger"
priority = 0
[device.reading]
get = "ev/car"
state = { json = "s", map = { "3" = "charging", "1" = "no_car" } }
power = { json = "p", unit = "W" }
limit = { json = "l", unit = "A" }
ceiling = { json = "c", unit = "A" }
[device.limit]
set = "ev/car/limit/set"
template = '{"current":{value},"until":"{until}"}'
[device.availability]
get = "ev/car/availability"
online = "online"
offline = "offline"
"#;
    let ev = energybrain_config::parse(
        &format!(
            "[mqtt]\nhost = \"h\"\n[meter]\ntopic = \"tibber\"\n[tariff]\ntiers = [{{ to_kw = 5, price = 233 }}, {{ price = 397 }}]\ntarget_kw = 5\n{text}"
        ),
        &|_| None,
    )
    .unwrap();
    // The charger alone, so only it can be shed.
    let mut cfg = cfg;
    cfg.engine.devices = ev.engine.devices;
    cfg.topics.chargers = ev.topics.chargers;
    cfg.topics.sheddable = ev.topics.sheddable;
    let store = Box::new(SqliteStore::open(&db).unwrap());
    let (rt, _) = runtime(cfg, store, sqlite_events(db.clone())).await;
    let (stop, stopped) = oneshot::channel::<()>();
    let service = tokio::spawn(run(rt, async {
        let _ = stopped.await;
    }));

    let mut world = World::connect(mqtt_port).await;
    world.expect("energybrain/mode", "observe").await;
    world.send("energybrain/mode/set", "active").await;
    world.expect("energybrain/mode", "active").await;
    // The car draws 3.4 kW at 16 A, and the meter shows 6.4 kW: the car is limited to 6 A.
    world
        .send("ev/car", r#"{"s":3,"p":3400,"l":null,"c":16}"#)
        .await;
    world.send("tibber", fixture("kaifa_ma304h3e_list1")).await;
    let until = |mins| (ts(NOW) + jiff::SignedDuration::from_mins(mins)).to_string();
    world
        .expect(
            "ev/car/limit/set",
            &format!(r#"{{"current":6,"until":"{}"}}"#, until(10)),
        )
        .await;
    world.expect("energybrain/device/car/shed", "1").await;
    // Its bridge going away makes it unavailable at once: the guard lets go of it.
    world.send("ev/car/availability", "offline").await;
    world.expect("energybrain/device/car/shed", "0").await;
    world.send("ev/car/availability", "online").await;
    world.expect("energybrain/device/car/shed", "1").await;

    // Stopping releases it with the charger's maximum, for a minute.
    stop.send(()).unwrap();
    world
        .expect(
            "ev/car/limit/set",
            &format!(r#"{{"current":32,"until":"{}"}}"#, until(1)),
        )
        .await;
    timeout(Duration::from_secs(15), service)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[test]
fn the_stored_house_plan_is_used_only_if_it_parses() {
    let store = SqliteStore::open_in_memory().unwrap();
    assert_eq!(stored_house(store.latest_plan()), None);
    store.save_plan(ts(NOW), "[[storey]]").unwrap();
    assert_eq!(stored_house(store.latest_plan()), None);
    let example = include_str!("../../../docs/house.example.toml");
    store.save_plan(ts(NOW), example).unwrap();
    let house = stored_house(store.latest_plan()).unwrap();
    assert_eq!(house, energybrain_house::parse(example).unwrap());
    assert_eq!(
        stored_house(Err(StoreError::Corrupt("unreadable".to_owned()))),
        None
    );
}

#[test]
fn plans_are_stored_in_the_sqlite_file() {
    let dir = tempfile::tempdir().unwrap();
    let plans = sqlite_plans(dir.path().join("eb.db"));
    assert_eq!((plans.latest)().unwrap(), None);
    let saved = (plans.save)(ts(NOW), "version = 1".to_owned()).unwrap();
    assert_eq!(saved.text, "version = 1");
    assert_eq!((plans.latest)().unwrap(), Some(saved));
    // A directory is no database: both calls report it.
    let broken = sqlite_plans(dir.path().to_owned());
    assert!((broken.latest)().unwrap_err().starts_with("sqlite: "));
    assert!((broken.save)(ts(NOW), String::new()).is_err());
}
