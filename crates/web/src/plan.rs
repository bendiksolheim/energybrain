//! The house plan (PLAN.md §12): one panel per storey, rooms tinted by their floors' state,
//! other devices as icons. Everything is computed by `energybrain_view::house`.
//!
//! The components return `AnyView`: the plan sits inside the header's view, and without erasing
//! its type the browser build overflows the compiler's query depth (`cargo check` doesn't see
//! that, only a real build such as `just site`).

use std::sync::Arc;

use energybrain_view::history::DeviceKind;
use energybrain_view::house::{Icon, PlanView, StoreyView, device_state, room_state};
use energybrain_view::status::DeviceChip;
use leptos::prelude::*;

use crate::header::state_class;

#[component]
pub fn HousePlan(plan: PlanView, devices: Vec<DeviceChip>) -> AnyView {
    let devices = Arc::new(devices);
    view! {
        <section class="plan" aria-label="House plan">
            {plan.storeys.into_iter().map(|s| view! { <Storey storey=s devices=devices.clone()/> }).collect_view()}
        </section>
    }
    .into_any()
}

#[component]
fn Storey(storey: StoreyView, devices: Arc<Vec<DeviceChip>>) -> AnyView {
    let view_box = format!("0 0 {} {}", storey.width, storey.height);
    let ratio = format!("{} / {}", storey.width, storey.height);
    let rooms = storey
        .rooms
        .iter()
        .map(|r| {
            let tint = room_state(r, &devices).map_or("plain", state_class);
            let outdoor = if r.outdoor { " outdoor" } else { "" };
            view! { <path class=format!("room {tint}{outdoor}") d=r.path.clone()/> }
        })
        .collect_view();
    let labels = storey
        .rooms
        .into_iter()
        .map(|r| {
            let icons = r
                .icons
                .into_iter()
                .map(|i| view! { <DeviceIcon icon=i devices=devices.clone()/> })
                .collect_view();
            view! {
                <div class="room-label" style:left=format!("{}%", r.left) style:top=format!("{}%", r.top)>
                    <span class="room-name">{r.name}</span>
                    <span class="icons">{icons}</span>
                </div>
            }
        })
        .collect_view();
    let pins = storey
        .pins
        .into_iter()
        .map(|p| {
            view! {
                <div class="pin" style:left=format!("{}%", p.left) style:top=format!("{}%", p.top)>
                    <DeviceIcon icon=p.icon devices=devices.clone()/>
                </div>
            }
        })
        .collect_view();
    view! {
        <figure class="storey">
            <figcaption>{storey.name}</figcaption>
            <div class="storey-plan" style:aspect-ratio=ratio>
                <svg viewBox=view_box aria-hidden="true">{rooms}</svg>
                {labels}
                {pins}
            </div>
        </figure>
    }
    .into_any()
}

#[component]
fn DeviceIcon(icon: Icon, devices: Arc<Vec<DeviceChip>>) -> AnyView {
    let state = state_class(device_state(&devices, &icon.device));
    let (kind, glyph) = match icon.kind {
        DeviceKind::Floor => ("floor", "M4 8q4-4 8 0t8 0M4 16q4-4 8 0t8 0"),
        DeviceKind::EvCharger => ("ev_charger", "M13 2 5 14h6l-1 8 8-12h-6z"),
        DeviceKind::Monitor => ("monitor", "M3 12h4l3-7 4 14 3-7h4"),
    };
    view! {
        <span class=format!("icon {state} {kind}") title=icon.name>
            <svg viewBox="0 0 24 24" aria-hidden="true"><path d=glyph/></svg>
        </span>
    }
    .into_any()
}
