//! The device list (`/devices`): every device, live, grouped by kind, and how long
//! each heater was shed lately (§15).

use energybrain_view::shed::{HeaterShed, ShedTime};
use energybrain_view::status::DeviceChip;
use leptos::prelude::*;

use crate::api::load_shed_time;
use crate::live::Live;
use crate::parts::{DeviceRow, loaded};

/// The groups, in order: kind, heading.
const GROUPS: [(&str, &str); 3] = [
    ("heater", "Heating"),
    ("ev_charger", "EV charger"),
    ("monitor", "Monitors"),
];

#[component]
pub fn DevicesPage() -> impl IntoView {
    let live = Live::get();
    let shed = Resource::new(move || live.resumed(), |_| load_shed_time());
    view! {
        <h1 class="page-title">"Devices"</h1>
        <Transition fallback=|| view! { <p class="empty">"Loading…"</p> }>
            {move || loaded(live.status(), "status", |s| view! { <Groups devices=s.devices/> })}
        </Transition>
        <Transition fallback=|| ()>
            {move || shed.get().and_then(Result::ok).filter(|s| !s.heaters.is_empty())
                .map(|s| view! { <ShedWeek shed=s/> })}
        </Transition>
    }
}

#[component]
fn Groups(devices: Vec<DeviceChip>) -> impl IntoView {
    GROUPS
        .iter()
        .filter_map(|&(kind, title)| {
            let rows: Vec<_> = devices.iter().filter(|d| d.kind == kind).cloned().collect();
            (!rows.is_empty()).then(|| {
                view! {
                    <section class="card group">
                        <h2>{title}</h2>
                        <ul class="devices">
                            {rows.into_iter().map(|d| view! { <DeviceRow chip=d/> }).collect_view()}
                        </ul>
                    </section>
                }
            })
        })
        .collect_view()
}

/// Every heater's shed time over the last week, with a bar for its share of the time.
#[component]
fn ShedWeek(shed: ShedTime) -> impl IntoView {
    view! {
        <section class="card group">
            <h2>"Shed time · last 7 days"</h2>
            <p class="sub">"How long the guard held each heater below its setpoint (Active mode)."</p>
            <ul class="shed-week">
                {shed.heaters.into_iter().map(|f| view! {
                    <li>
                        <a href=format!("/devices/{}", f.id)>{f.name}</a>
                        <span class="bar" aria-hidden="true">
                            <i style:width=format!("{:.1}%", f.fraction * 100.0)></i>
                        </span>
                        <span class="v">{f.week}" · "{f.share}</span>
                    </li>
                }).collect_view()}
            </ul>
        </section>
    }
}

/// One heater's shed hours per day over the last two weeks.
#[component]
pub fn ShedDays(heater: HeaterShed) -> impl IntoView {
    view! {
        <section class="card">
            <h2>"Shed per day"</h2>
            <p class="sub">{format!("Last 7 days: {} shed, {} of the time.", heater.week, heater.share)}</p>
            <ol class="shed-days">
                {heater.days.into_iter().map(|d| view! {
                    <li title=d.text.clone() aria-label=d.text>
                        <span class="col">
                            <i class:none=d.hours.is_none()
                                style:height=format!("{:.1}%", d.hours.unwrap_or_default() / 24.0 * 100.0)></i>
                        </span>
                        <small>{d.label}</small>
                    </li>
                }).collect_view()}
            </ol>
        </section>
    }
}
