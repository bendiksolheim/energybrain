//! The energybrain service: the runtime loop wiring the engine to MQTT, SQLite and HTTP.
//!
//! [`run`] owns the [`Engine`]. It multiplexes MQTT events (from a forwarding task, so
//! `select!` stays cancellation-safe), EV charger readings (from the Easee link's task), a
//! tick interval and the shutdown signal, and fans the engine's outputs out to MQTT, the
//! Easee link, the store thread, the HTTP state and the logs.

use energybrain_house::House;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use energybrain_config::Config;
use energybrain_core::charger::ChargerWrite;
use energybrain_core::clock::Clock;
use energybrain_core::engine::Engine;
use energybrain_core::ids::DeviceId;
use energybrain_core::io::{Input, Output, Status};
use energybrain_http::{
    AppState, Detail, DeviceKind, EventQuery, History, HistoryQuery, MAX_DAY_EVENTS, PlanStore,
    ShedHour, Site, SiteDevice, Upload,
};
use energybrain_mqtt::{Decoded, Link, Publisher, Translator, TransportEvent, connect};
use energybrain_store::{SqliteStore, Store, StoreError, StoredPlan};
use jiff::{SignedDuration, Timestamp};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{error, info, warn};

/// Crate version, as reported at startup.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// The real clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    // The one place allowed to read the system clock; everything else gets `now` passed in.
    #[allow(clippy::disallowed_methods)]
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// Stored events from the `SQLite` file at `path`, for `/api/events`. Opens its own
/// connection per query so it never contends with the writer thread's connection.
pub fn sqlite_events(path: PathBuf) -> EventQuery {
    Arc::new(move |since, limit| {
        SqliteStore::open(&path)
            .and_then(|s| s.events(since, limit))
            .map_err(|e| e.to_string())
    })
}

/// The stored house plans in the `SQLite` file at `path` (one connection per call, like
/// [`sqlite_events`]).
pub fn sqlite_plans(path: PathBuf) -> PlanStore {
    let save_path = path.clone();
    PlanStore {
        latest: Arc::new(move || {
            SqliteStore::open(&path)
                .and_then(|s| s.latest_plan())
                .map(|p| p.map(upload))
                .map_err(|e| e.to_string())
        }),
        save: Arc::new(move |at, text| {
            SqliteStore::open(&save_path)
                .and_then(|s| s.save_plan(at, &text))
                .inspect(|p| info!(id = p.id, "house plan saved"))
                .map(upload)
                .map_err(|e| e.to_string())
        }),
    }
}

fn upload(p: StoredPlan) -> Upload {
    Upload {
        id: p.id,
        at: p.at,
        text: p.text,
    }
}

/// The history behind the web app's pages and MCP, from the `SQLite` file at `path` (one
/// connection per query, like [`sqlite_events`]).
pub fn sqlite_history(path: PathBuf) -> HistoryQuery {
    Arc::new(move |from, to, detail| {
        SqliteStore::open(&path)
            .and_then(|s| read_history(&s, from, to, detail))
            .map_err(|e| e.to_string())
    })
}

fn read_history(
    store: &SqliteStore,
    from: Timestamp,
    to: Timestamp,
    detail: Detail,
) -> Result<History, StoreError> {
    let hours = store.hours(from, to)?;
    Ok(match detail {
        Detail::Hours => History {
            hours,
            device_hours: store.device_hours(from, to)?,
            ..History::default()
        },
        Detail::Full => History {
            hours,
            samples: store.samples(from, to)?,
            device_hours: store.device_hours(from, to)?,
            events: store.events_between(from, to, MAX_DAY_EVENTS)?,
            shed: vec![],
        },
        Detail::Events(filter) => History {
            events: store.events_matching(
                from,
                to,
                filter.kinds,
                filter.device.as_ref().map(DeviceId::as_str),
                filter.limit,
            )?,
            ..History::default()
        },
        Detail::Shed => History {
            shed: store
                .shed_minutes(from, to)?
                .into_iter()
                .map(ShedHour::from)
                .collect(),
            ..History::default()
        },
    })
}

/// What the history views need from the configuration.
fn site(config: &Config) -> Site {
    let e = &config.engine;
    Site {
        calendar: e.calendar.clone(),
        tariff: e.tariff.clone(),
        target: e.target,
        devices: e
            .devices
            .iter()
            .map(|d| SiteDevice {
                id: d.id().clone(),
                name: d.name().to_owned(),
                kind: DeviceKind::of(d),
            })
            .collect(),
        placements: config.placements.clone(),
    }
}

/// Everything [`run`] needs.
pub struct Runtime {
    /// Validated configuration.
    pub config: Config,
    /// Time source.
    pub clock: Arc<dyn Clock>,
    /// Persistence (moved to its own thread).
    pub store: Box<dyn Store>,
    /// Stored-event lookup for HTTP.
    pub events: EventQuery,
    /// History lookup for HTTP.
    pub history: HistoryQuery,
    /// Bound HTTP listener.
    pub listener: TcpListener,
    /// Evaluation interval (10 s in production).
    pub tick: Duration,
    /// Pause between MQTT reconnect attempts.
    pub retry_delay: Duration,
    /// The EV charger's Easee link, if `[ev]` is configured (built by the caller, since
    /// creating its HTTP client can fail).
    pub charger: Option<energybrain_easee::Link>,
    /// The web app's browser bundle (`pkg/`), built by `cargo leptos build`.
    pub site_root: std::path::PathBuf,
    /// The house plan at startup ([`stored_house`]).
    pub house: Option<House>,
    /// Stored house plans for the plan editor ([`sqlite_plans`]).
    pub plans: PlanStore,
}

/// The house plan from [`SqliteStore::latest_plan`], if there is one and it parses.
/// A plan that doesn't parse (e.g. written for a newer format) or can't be read is
/// logged and left out: the front page then shows no plan.
pub fn stored_house(latest: Result<Option<StoredPlan>, StoreError>) -> Option<House> {
    let plan = latest
        .inspect_err(|e| warn!(error = %e, "cannot read the house plan"))
        .ok()??;
    energybrain_house::parse(&plan.text)
        .inspect_err(|e| warn!(id = plan.id, error = %e, "the stored house plan does not parse"))
        .ok()
}

/// Hours older than this are not loaded; the ledger only needs the current month.
const HISTORY: SignedDuration = SignedDuration::from_hours(32 * 24);

/// Runs the service until `shutdown` completes.
pub async fn run(
    rt: Runtime,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), StoreError> {
    // One non-generic body: a generic one is instantiated once per caller's future type, and
    // llvm-cov's summary counts each instance's lines separately (CLAUDE.md, coverage gotcha).
    serve(rt, Box::pin(shutdown)).await
}

async fn serve(
    rt: Runtime,
    mut shutdown: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>,
) -> Result<(), StoreError> {
    let Runtime {
        config,
        clock,
        store,
        events,
        history,
        listener,
        tick,
        retry_delay,
        charger,
        site_root,
        house,
        plans,
    } = rt;
    let now = clock.now();
    let persisted = store.load(now - HISTORY)?;
    let mut engine = Engine::new(config.engine.clone(), persisted, now);
    info!(version = version(), mode = %engine.mode(), devices = config.engine.devices.len(), "starting");

    let translator = Translator::new(&config.topics, config.engine.calendar.time_zone().clone());
    let (link, publisher) = connect(&config.mqtt, translator.subscriptions(), retry_delay);
    let (mut mqtt_events, link_task) = spawn_link(link);

    let (status_tx, status_rx) = watch::channel(None);
    let (mqtt_tx, mqtt_rx) = watch::channel(false);
    let state = AppState {
        status: status_rx,
        mqtt_connected: mqtt_rx,
        clock: clock.clone(),
        events,
        history,
        site: Arc::new(site(&config)),
        max_status_age: SignedDuration::from_secs(30)
            .max(SignedDuration::try_from(tick * 3).unwrap_or_default()),
        house: Arc::new(watch::channel(house.map(Arc::new)).0),
        plans,
    };
    let mcp = energybrain_mcp::router(
        state.clone(),
        energybrain_mcp::setup(&config),
        &config.mcp_allowed_hosts,
    );
    let app = energybrain_web::router(state, &site_root).merge(mcp);
    let (http_stop, http_stopped) = oneshot::channel::<()>();
    let http = tokio::spawn(async move {
        // `serve` only returns once shutdown is requested; accept errors are retried inside.
        let _ = axum::serve(listener, app)
            .with_graceful_shutdown(async {
                let _ = http_stopped.await;
            })
            .await;
    });

    // Readings come in through `charger_inputs`; the sender is kept alive here, so without a
    // charger the branch below just never fires.
    let (charger_in_tx, mut charger_inputs) = mpsc::channel(16);
    let (charger_tx, charger_task) = charger
        .map(|link| {
            let (tx, rx) = mpsc::channel(16);
            let device = link.device().clone();
            let task = tokio::spawn(link.run(clock.clone(), charger_in_tx.clone(), rx));
            ((device, tx), task)
        })
        .unzip();

    let (store_tx, store_thread) = spawn_store(store);
    let mut sink = Sink {
        translator,
        publisher,
        charger: charger_tx,
        store_tx,
        status_tx,
    };

    let mut ticker = tokio::time::interval(tick);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            _ = ticker.tick() => {
                let out = engine.handle(Input::Tick { at: clock.now() });
                sink.emit(out).await;
            }
            Some(event) = mqtt_events.recv() => {
                on_mqtt(event, &mut engine, &mut sink, &mqtt_tx, clock.as_ref()).await;
            }
            Some(input) = charger_inputs.recv() => {
                let out = engine.handle(input);
                sink.emit(out).await;
            }
        }
    }

    info!("shutting down");
    restore(&mut engine, &mut sink, clock.as_ref()).await;
    // Closing the write channel lets the link send what is queued (the release) and stop.
    sink.charger = None;
    if let Some(task) = charger_task {
        let _ = tokio::time::timeout(Duration::from_secs(10), task).await;
    }
    drop(charger_inputs);
    finish(sink, mqtt_events, link_task, store_thread, http_stop, http).await;
    info!("stopped");
    Ok(())
}

/// The last act of Active: restores every device we changed. A heat pump's restore is sent
/// once more, as every heat pump command is, since IR may miss.
async fn restore(engine: &mut Engine, sink: &mut Sink, clock: &dyn Clock) {
    let out = engine.shutdown(clock.now());
    sink.emit(out).await;
    if let Some(due) = engine.pending_repeat() {
        // Already due (a negative wait) means no wait.
        let wait = Duration::try_from(due.duration_since(clock.now())).unwrap_or_default();
        info!(?wait, "waiting to repeat the last heat pump command");
        tokio::time::sleep(wait).await;
        let out = engine.final_repeat(clock.now());
        sink.emit(out).await;
    }
}

/// Handles one MQTT transport event.
async fn on_mqtt(
    event: TransportEvent,
    engine: &mut Engine,
    sink: &mut Sink,
    mqtt_tx: &watch::Sender<bool>,
    clock: &dyn Clock,
) {
    match event {
        TransportEvent::Connected => {
            info!("mqtt connected");
            mqtt_tx.send_replace(true);
            sink.republish().await;
        }
        TransportEvent::Disconnected(reason) => {
            warn!(%reason, "mqtt disconnected; retrying");
            mqtt_tx.send_replace(false);
        }
        TransportEvent::Message { topic, payload } => {
            let Decoded { inputs, invalid } = sink.translator.decode(&topic, &payload, clock.now());
            for reason in invalid {
                warn!(%topic, %reason, "ignoring malformed message");
            }
            for input in inputs {
                let out = engine.handle(input);
                sink.emit(out).await;
            }
        }
    }
}

/// Waits until the link reports a disconnect (or ends).
async fn until_disconnected(events: &mut mpsc::UnboundedReceiver<TransportEvent>) {
    let mut next = events.recv().await;
    while next
        .as_ref()
        .is_some_and(|e| !matches!(e, TransportEvent::Disconnected(_)))
    {
        next = events.recv().await;
    }
}

/// Flushes MQTT, then stops the link, the store thread and the HTTP server.
async fn finish(
    sink: Sink,
    mut mqtt_events: mpsc::UnboundedReceiver<TransportEvent>,
    link_task: tokio::task::JoinHandle<()>,
    store_thread: std::thread::JoinHandle<()>,
    http_stop: oneshot::Sender<()>,
    http: tokio::task::JoinHandle<()>,
) {
    // Let the event loop flush what is queued, then stop it.
    let _ = sink.publisher.disconnect().await;
    let _ =
        tokio::time::timeout(Duration::from_secs(2), until_disconnected(&mut mqtt_events)).await;
    link_task.abort();
    drop(sink);
    let _ = tokio::task::spawn_blocking(move || store_thread.join()).await;
    let _ = http_stop.send(());
    let _ = http.await;
}

/// Runs the MQTT link in its own task and forwards its events.
fn spawn_link(
    mut link: Link,
) -> (
    mpsc::UnboundedReceiver<TransportEvent>,
    tokio::task::JoinHandle<()>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let task = tokio::spawn(async move { while tx.send(link.next().await).is_ok() {} });
    (rx, task)
}

/// Runs the store on its own thread; batches of outputs arrive over a channel.
fn spawn_store(
    mut store: Box<dyn Store>,
) -> (
    std::sync::mpsc::Sender<Vec<Output>>,
    std::thread::JoinHandle<()>,
) {
    let (tx, rx) = std::sync::mpsc::channel::<Vec<Output>>();
    let thread = std::thread::spawn(move || {
        for batch in rx {
            if let Err(e) = store.apply(&batch) {
                error!(error = %e, "persisting failed");
            }
        }
    });
    (tx, thread)
}

/// Where engine outputs go.
struct Sink {
    translator: Translator,
    publisher: Publisher,
    /// The charger on the Easee link, and where its writes go.
    charger: Option<(DeviceId, mpsc::Sender<ChargerWrite>)>,
    store_tx: std::sync::mpsc::Sender<Vec<Output>>,
    status_tx: watch::Sender<Option<Arc<Status>>>,
}

impl Sink {
    async fn emit(&mut self, outputs: Vec<Output>) {
        for o in &outputs {
            log(o);
            if let Output::PublishStatus(s) = o {
                self.status_tx
                    .send_replace(Some(Arc::new(s.as_ref().clone())));
            }
            if let (Output::WriteCharger { device, write, .. }, Some((easee, tx))) =
                (o, &self.charger)
                && device == easee
            {
                // Full only while Easee hangs; the engine retries an unconfirmed write.
                let _ = tx.try_send(*write);
            }
            for p in self.translator.encode(o) {
                // Fails only once the link task is gone, i.e. during shutdown.
                let _ = self.publisher.publish(&p).await;
            }
        }
        // Fails only if the store thread is gone, i.e. during shutdown.
        let _ = self.store_tx.send(outputs);
    }

    async fn republish(&mut self) {
        for p in self.translator.retained() {
            let _ = self.publisher.publish(&p).await;
        }
    }
}

/// Logs setpoint decisions (with their reasons) and events.
fn log(o: &Output) {
    match o {
        Output::WriteSetpoint {
            device,
            value,
            reasons,
        } => {
            let reasons: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            info!(%device, %value, reasons = reasons.join("; "), "write setpoint");
        }
        Output::WouldWriteSetpoint {
            device,
            value,
            reasons,
        } => {
            let reasons: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            info!(%device, %value, reasons = reasons.join("; "), "would write setpoint (observe)");
        }
        Output::WriteHeatPump {
            device,
            setpoint,
            reasons,
        } => {
            let reasons: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            info!(%device, %setpoint, reasons = reasons.join("; "), "write heat pump");
        }
        Output::WouldWriteHeatPump {
            device,
            setpoint,
            reasons,
        } => {
            let reasons: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            info!(%device, %setpoint, reasons = reasons.join("; "), "would write heat pump (observe)");
        }
        Output::WriteCharger {
            device,
            write,
            reason,
        } => {
            info!(%device, current = %write.current, until = %write.until, %reason, "write charger limit");
        }
        Output::WouldWriteCharger {
            device,
            write,
            reason,
        } => {
            info!(%device, current = %write.current, until = %write.until, %reason, "would write charger limit (observe)");
        }
        Output::PersistEvent(e) => {
            // Serializing plain data structs to a String cannot fail.
            #[allow(clippy::expect_used)]
            let json = serde_json::to_string(e).expect("event serializes");
            info!(event = json, "event");
        }
        Output::PersistChargerWrite { .. }
        | Output::PublishStatus(_)
        | Output::PersistHour(_)
        | Output::PersistSetpointWrite { .. }
        | Output::PersistFloorBase { .. }
        | Output::PersistHeatPumpBase { .. }
        | Output::PersistOverride { .. }
        | Output::PersistDeviceHour { .. }
        | Output::PersistFloorStats { .. }
        | Output::PersistMode(_)
        | Output::PersistShedAllowed { .. } => {}
    }
}

#[cfg(test)]
mod tests;
