//! Small pieces several pages use: tones, the hour meter, tiles and device rows.

use energybrain_view::status::{DeviceChip, DeviceState, HourBudget, Tile, Tone};
use leptos::prelude::*;

/// CSS class for a tone.
pub fn tone(t: Tone) -> &'static str {
    match t {
        Tone::Normal => "normal",
        Tone::Warn => "warn",
        Tone::Alert => "alert",
    }
}

/// CSS class for a device state (shared by the device list and the house plan).
pub fn state_class(s: DeviceState) -> &'static str {
    match s {
        DeviceState::Idle => "idle",
        DeviceState::Drawing => "heating",
        DeviceState::Shed => "shed",
        DeviceState::Overridden => "overridden",
    }
}

/// Shows "Loading…" while `status` is loading, a message when there is none, else `f(status)`.
pub fn loaded<T, V: IntoView + 'static>(
    value: Option<Result<Option<T>, ServerFnError>>,
    what: &'static str,
    f: impl FnOnce(T) -> V,
) -> AnyView {
    match value {
        None => view! { <p class="empty">"Loading…"</p> }.into_any(),
        Some(Ok(Some(v))) => f(v).into_any(),
        Some(Ok(None)) => {
            view! { <p class="empty">"No " {what} " from the engine yet."</p> }.into_any()
        }
        Some(Err(e)) => view! { <p class="empty">"No " {what} ": " {e.to_string()}</p> }.into_any(),
    }
}

/// The running hour: energy used against the limit, and where the hour is heading.
#[component]
pub fn HourMeter(hour: HourBudget) -> impl IntoView {
    // Fill and marker as a share of the larger of limit and projection, so both fit.
    let scale = hour
        .limit
        .max(hour.projected.unwrap_or(0.0))
        .max(hour.used)
        .max(0.001);
    let pct = |v: f64| format!("{:.1}%", (v / scale * 100.0).clamp(0.0, 100.0));
    view! {
        <div class=format!("hour-meter {}", tone(hour.tone))>
            <div class="meter" role="img" aria-label="Energy used this hour against the limit">
                <div class="used" style:width=pct(hour.used)></div>
                {hour.projected.map(|p| view! { <div class="projected" style:left=pct(p)></div> })}
                <div class="limit" style:left=pct(hour.limit)></div>
            </div>
            <div class="meter-legend">
                <span>{hour.text}</span>
                <span>{hour.detail}</span>
            </div>
        </div>
    }
}

#[component]
pub fn TileView(tile: Tile) -> impl IntoView {
    view! {
        <div class=format!("tile {}", tone(tile.tone))>
            <div class="k">{tile.key}</div>
            <div class="v">{tile.value}</div>
            {tile.detail.map(|d| view! { <div class="d">{d}</div> })}
        </div>
    }
}

/// One device in a list: a state dot, name and state, setpoint and power; links to its page.
#[component]
pub fn DeviceRow(chip: DeviceChip) -> impl IntoView {
    view! {
        <li class=format!("device {} {}", state_class(chip.state), chip.kind)>
            <a href=format!("/devices/{}", chip.id)>
                <span class="dot" aria-hidden="true"></span>
                <span class="name">{chip.name}</span>
                <span class="state">{chip.label}{chip.excluded.then_some(" · not shed")}</span>
                <span class="setpoint">{chip.setpoint}{chip.base.map(|b| view! { <small>{b}</small> })}</span>
                <span class="power">{chip.power}</span>
            </a>
        </li>
    }
}
