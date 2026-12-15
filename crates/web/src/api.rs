//! Server functions: the browser calls them over HTTP (`/fn/...`), the server runs the body.
//! Each reads the shared [`energybrain_http::AppState`] and returns `energybrain-view` types.

// `#[server]` functions must be async, even when the body has nothing to await.
#![allow(clippy::unused_async, clippy::unused_async_trait_impl)]

use energybrain_view::day::DayPage;
use energybrain_view::device::DevicePage;
use energybrain_view::events::EventsPage;
use energybrain_view::house::{PlanCheck, PlanEditor, PlanView};
use energybrain_view::month::MonthPage;
use energybrain_view::shed::ShedTime;
use energybrain_view::status::StatusBar;
use leptos::prelude::*;

/// The latest status, as the header shows it (`None` before the engine's first status).
#[server(prefix = "/fn")]
pub async fn latest_status() -> Result<Option<StatusBar>, ServerFnError> {
    let st = state()?;
    let status = st.status.borrow().clone();
    Ok(status.map(|s| energybrain_view::status::status_bar(&s, st.site.calendar.time_zone())))
}

/// The house plan (`None` until one is uploaded). Its colours come from the live status.
#[server(prefix = "/fn")]
pub async fn load_plan() -> Result<Option<PlanView>, ServerFnError> {
    Ok(energybrain_http::house_plan(&state()?))
}

/// The plan editor, starting from the latest upload.
#[server(prefix = "/fn")]
pub async fn load_plan_editor() -> Result<PlanEditor, ServerFnError> {
    energybrain_http::plan_editor(&state()?)
        .await
        .map_err(ServerFnError::new)
}

/// Checks a plan's text without saving it.
#[server(prefix = "/fn")]
pub async fn check_plan(text: String) -> Result<PlanCheck, ServerFnError> {
    Ok(energybrain_http::check_plan_text(&state()?, &text))
}

/// Saves a plan and puts it on the front page (refused if it can't be used).
#[server(prefix = "/fn")]
pub async fn save_plan(text: String) -> Result<PlanEditor, ServerFnError> {
    energybrain_http::save_plan(&state()?, text)
        .await
        .map_err(ServerFnError::new)
}

/// A day (`YYYY-MM-DD`; today when empty).
#[server(prefix = "/fn")]
pub async fn load_day(date: Option<String>) -> Result<DayPage, ServerFnError> {
    energybrain_http::day_page(&state()?, date.as_deref())
        .await
        .map_err(ServerFnError::new)
}

/// A month (`YYYY-MM`; this month when empty).
#[server(prefix = "/fn")]
pub async fn load_month(month: Option<String>) -> Result<MonthPage, ServerFnError> {
    energybrain_http::month_page(&state()?, month.as_deref())
        .await
        .map_err(ServerFnError::new)
}

/// A day's events (`YYYY-MM-DD`; today when empty), filtered by category and device.
#[server(prefix = "/fn")]
pub async fn load_events(
    date: Option<String>,
    kind: Option<String>,
    device: Option<String>,
) -> Result<EventsPage, ServerFnError> {
    let filter = energybrain_http::Filter { kind, device };
    energybrain_http::events_page(&state()?, date.as_deref(), filter)
        .await
        .map_err(ServerFnError::new)
}

/// One device's day (`YYYY-MM-DD`; today when empty).
#[server(prefix = "/fn")]
pub async fn load_device(id: String, date: Option<String>) -> Result<DevicePage, ServerFnError> {
    energybrain_http::device_page(&state()?, &id, date.as_deref())
        .await
        .map_err(ServerFnError::new)
}

/// Every heater's shed time for the last two weeks.
#[server(prefix = "/fn")]
pub async fn load_shed_time() -> Result<ShedTime, ServerFnError> {
    energybrain_http::shed_time(&state()?)
        .await
        .map_err(ServerFnError::new)
}

#[cfg(feature = "ssr")]
fn state() -> Result<energybrain_http::AppState, ServerFnError> {
    use_context::<energybrain_http::AppState>()
        .ok_or_else(|| ServerFnError::new("the app state is not provided"))
}
