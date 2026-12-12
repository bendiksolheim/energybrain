//! Process plumbing only (excluded from coverage; keep it branch-free).

use std::sync::Arc;
use std::time::Duration;

use energybrain::{
    Runtime, SystemClock, run, sqlite_events, sqlite_history, sqlite_plans, stored_house,
};
use energybrain_store::SqliteStore;
use tokio::signal::unix::{SignalKind, signal};
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let logs = tracing_subscriber::fmt().with_env_filter(filter);
    match std::env::var("ENERGYBRAIN_LOG_FORMAT").as_deref() {
        Ok("json") => logs.json().init(),
        _ => logs.init(),
    }

    let path = std::env::args()
        .nth(1)
        .or_else(|| std::env::var("ENERGYBRAIN_CONFIG").ok())
        .ok_or("no config file: pass its path as the first argument or set ENERGYBRAIN_CONFIG")?;
    let config = energybrain_config::load(path.as_ref(), &|k| std::env::var(k).ok())?;
    let mut store =
        SqliteStore::open(&config.store_path)?.with_sample_retention(config.sample_retention);
    // The charger's data from before migration 4 had no device id.
    let adopted = store.adopt_charger(config.easee.as_ref().map(|e| &e.device))?;
    tracing::info!(?adopted, "store opened");
    let house = stored_house(store.latest_plan());
    let events = sqlite_events(config.store_path.clone());
    let history = sqlite_history(config.store_path.clone());
    let plans = sqlite_plans(config.store_path.clone());
    let listener = tokio::net::TcpListener::bind(config.http_listen).await?;
    let mut terminate = signal(SignalKind::terminate())?;
    let shutdown = async move {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    };

    let charger = config
        .easee
        .clone()
        .map(energybrain_easee::Link::new)
        .transpose()?;
    let runtime = Runtime {
        config,
        clock: Arc::new(SystemClock),
        store: Box::new(store),
        events,
        history,
        listener,
        tick: Duration::from_secs(10),
        retry_delay: Duration::from_secs(5),
        charger,
        site_root: std::env::var("ENERGYBRAIN_SITE_ROOT")
            .unwrap_or_else(|_| "target/site".to_owned())
            .into(),
        house,
        plans,
    };
    run(runtime, shutdown).await?;
    Ok(())
}
