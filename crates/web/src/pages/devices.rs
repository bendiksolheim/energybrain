//! The device list (`/devices`, PLAN.md §13): every device, live, grouped by kind.

use energybrain_view::status::DeviceChip;
use leptos::prelude::*;

use crate::live::Live;
use crate::parts::{DeviceRow, loaded};

/// The groups, in order: kind, heading.
const GROUPS: [(&str, &str); 3] = [
    ("floor", "Floors"),
    ("ev_charger", "EV charger"),
    ("monitor", "Monitors"),
];

#[component]
pub fn DevicesPage() -> impl IntoView {
    let live = Live::get();
    view! {
        <h1 class="page-title">"Devices"</h1>
        <Transition fallback=|| view! { <p class="empty">"Loading…"</p> }>
            {move || loaded(live.status(), "status", |s| view! { <Groups devices=s.devices/> })}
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
