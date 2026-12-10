//! An [`AppState`] for tests, here and in the crates built on this one (`test-support`).

use std::sync::{Arc, Mutex};

use energybrain_core::clock::SimClock;
use energybrain_core::io::Status;
use energybrain_view::history;
use jiff::SignedDuration;
use tokio::sync::watch;

use crate::{AppState, EventQuery, History, HistoryQuery, Metrics, PlanStore, Upload};

/// The rig's clock: 2026-11-15 18:20 in Oslo.
pub const NOW: &str = "2026-11-15T17:20:00Z";

/// An [`AppState`] and the senders that feed it.
pub struct Rig {
    /// The engine's status.
    pub status: watch::Sender<Option<Arc<Status>>>,
    /// Whether MQTT is connected (starts disconnected).
    pub mqtt: watch::Sender<bool>,
    /// The state, on the view crate's fixture site, at [`NOW`].
    pub state: AppState,
}

/// A rig over `events` with an empty history.
pub fn rig(events: EventQuery) -> Rig {
    rig_with(events, Arc::new(|_, _, _| Ok(History::default())))
}

/// A rig over `events` and `history`.
pub fn rig_with(events: EventQuery, history: HistoryQuery) -> Rig {
    let (status, status_rx) = watch::channel(None);
    let (mqtt, mqtt_rx) = watch::channel(false);
    let state = AppState {
        status: status_rx,
        mqtt_connected: mqtt_rx,
        clock: Arc::new(SimClock::new(NOW.parse().unwrap())),
        metrics: Arc::new(Mutex::new(Metrics::default())),
        events,
        history,
        site: Arc::new(history::fixtures::site()),
        max_status_age: SignedDuration::from_secs(30),
        house: Arc::new(watch::channel(None).0),
        plans: memory_plans(),
    };
    Rig {
        status,
        mqtt,
        state,
    }
}

/// No stored events.
pub fn no_events() -> EventQuery {
    Arc::new(|_, _| Ok(vec![]))
}

/// Plans kept in memory, like the store keeps them.
pub fn memory_plans() -> PlanStore {
    let saved: Arc<Mutex<Vec<Upload>>> = Arc::default();
    let latest = saved.clone();
    PlanStore {
        latest: Arc::new(move || Ok(latest.lock().unwrap().last().cloned())),
        save: Arc::new(move |at, text| {
            let mut saved = saved.lock().unwrap();
            let upload = Upload {
                id: i64::try_from(saved.len()).unwrap() + 1,
                at,
                text,
            };
            saved.push(upload.clone());
            Ok(upload)
        }),
    }
}
