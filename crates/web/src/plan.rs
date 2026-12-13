//! The house plan: the storeys as a stack seen from one corner, one storey solid
//! and the others faded (still tinted), arrows to switch storeys. Everything is computed by
//! `energybrain_view::house`; this only draws it.
//!
//! Devices in an exceptional state get a callout pinned to them, shown with their
//! storey; the arrows carry a dot when another storey has one.
//!
//! The components return `AnyView`: the plan sits inside the dashboard's view, and without erasing
//! its type the browser build overflows the compiler's query depth (`cargo check` doesn't see
//! that, only a real build such as `just site`).

use std::sync::Arc;

use energybrain_view::dashboard::Callout;
use energybrain_view::history::DeviceKind;
use energybrain_view::house::{Icon, PlanView, StoreyView, device_state, room_state};
use energybrain_view::status::DeviceChip;
use leptos::prelude::*;

use crate::parts::{state_class, tone};

/// The selected storey: `None` until the arrows are used (then the plan's default shows).
/// The dashboard keeps it outside the plan, which is redrawn with every status.
pub type StoreyChoice = RwSignal<Option<usize>>;

#[component]
pub fn HousePlan(
    plan: PlanView,
    devices: Vec<DeviceChip>,
    #[prop(optional)] choice: Option<StoreyChoice>,
    #[prop(optional)] callouts: Vec<Callout>,
) -> AnyView {
    let choice = choice.unwrap_or_else(|| RwSignal::new(None));
    let devices = Arc::new(devices);
    let count = plan.storeys.len();
    let default = plan.default_storey;
    let current = move || choice.get().filter(|&i| i < count).unwrap_or(default);
    let names: Arc<Vec<String>> = Arc::new(plan.storeys.iter().map(|s| s.name.clone()).collect());
    // Shift the stack so the selected storey's middle is the box's middle (CSS animates it).
    let middles: Vec<f64> = plan.storeys.iter().map(|s| s.middle).collect();
    let shift = move || {
        let middle = middles.get(current()).copied().unwrap_or(50.0);
        format!("translateY({:.1}%)", 50.0 - middle)
    };
    let view_box = format!("0 0 {} {}", plan.width, plan.height);
    let ratio = format!("{} / {}", plan.width, plan.height);
    // Never taller than about half the screen: a wide plan gets narrower instead.
    let max_width = format!("calc(60svh * {:.3})", plan.width / plan.height);
    // Each callout with where it goes; those not on the plan aren't shown here.
    let pinned: Vec<_> = callouts
        .into_iter()
        .filter_map(|c| plan.anchor(&c.device).map(|a| (a, c)))
        .collect();
    let storeys_with: Arc<Vec<usize>> = Arc::new(pinned.iter().map(|(a, _)| a.storey).collect());
    let notes = pinned
        .into_iter()
        .map(|(a, c)| {
            let side = if a.left < 55.0 { "right" } else { "left" };
            view! {
                <a class=format!("callout {} {side}", tone(c.tone)) class:shed=c.shed href=format!("/devices/{}", c.device)
                    class:off=move || current() != a.storey
                    style:left=format!("{:.2}%", a.left) style:top=format!("{:.2}%", a.top)>
                    <i class="ring" aria-hidden="true"></i>
                    <span class="note">
                        <small>{c.name}</small>
                        <span>{c.text}</span>
                    </span>
                </a>
            }
        })
        .collect_view();
    let shapes = plan
        .storeys
        .iter()
        .enumerate()
        .map(|(i, s)| view! { <StoreyShapes storey=s.clone() devices=devices.clone() ghost=Signal::derive(move || current() != i)/> })
        .collect_view();
    let labels = plan
        .storeys
        .into_iter()
        .enumerate()
        .map(|(i, s)| view! { <StoreyLabels storey=s devices=devices.clone() off=Signal::derive(move || current() != i)/> })
        .collect_view();
    let nav = (count > 1).then(|| {
        let at_top = move || current() + 1 >= count;
        let at_bottom = move || current() == 0;
        let above = {
            let s = storeys_with.clone();
            move || s.iter().any(|&i| i > current())
        };
        let below = move || storeys_with.iter().any(|&i| i < current());
        let step = move |by: isize| {
            let next = current().saturating_add_signed(by).min(count - 1);
            choice.set(Some(next));
        };
        view! {
            <nav class="plan-nav" aria-label="Storeys">
                <button type="button" aria-label="Storey up" disabled=at_top class:flagged=above on:click=move |_| step(1)>"↑"</button>
                <span>{move || names[current()].clone()}</span>
                <button type="button" aria-label="Storey down" disabled=at_bottom class:flagged=below on:click=move |_| step(-1)>"↓"</button>
            </nav>
        }
    });
    view! {
        <section class="plan" aria-label="House plan">
            <div class="plan-stack" style:aspect-ratio=ratio style:max-width=max_width>
                <div class="plan-shift" style:transform=shift>
                    <svg viewBox=view_box aria-hidden="true">{shapes}</svg>
                    {labels}
                    {notes}
                </div>
            </div>
            {nav}
        </section>
    }
    .into_any()
}

#[component]
fn StoreyShapes(storey: StoreyView, devices: Arc<Vec<DeviceChip>>, ghost: Signal<bool>) -> AnyView {
    let rooms = storey
        .rooms
        .iter()
        .map(|r| {
            let tint = room_state(r, &devices).map_or("plain", state_class);
            let outdoor = if r.outdoor { " outdoor" } else { "" };
            view! { <path class=format!("room {tint}{outdoor}") d=r.path.clone()/> }
        })
        .collect_view();
    let walls = storey
        .walls
        .into_iter()
        .map(|d| view! { <path class="wall" d=d/> })
        .collect_view();
    view! {
        <g class="storey" class:ghost=move || ghost.get()>
            <path class="slab" d=storey.slab/>
            {rooms}
            {walls}
        </g>
    }
    .into_any()
}

#[component]
fn StoreyLabels(storey: StoreyView, devices: Arc<Vec<DeviceChip>>, off: Signal<bool>) -> AnyView {
    let labels = storey
        .rooms
        .into_iter()
        .map(|r| {
            let icons = r
                .icons
                .into_iter()
                .map(|i| view! { <DeviceIcon icon=i devices=devices.clone()/> })
                .collect_view();
            let fit = r.name_from.map_or_else(String::new, |w| format!(" fit-{w}"));
            let name = r.name_from.map(|_| view! { <span class="room-name">{r.name}</span> });
            view! {
                <div class=format!("room-label{fit}") style:left=format!("{}%", r.left) style:top=format!("{}%", r.top)>
                    {name}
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
        <div class="storey-labels" class:off=move || off.get()>
            {labels}
            {pins}
        </div>
    }
    .into_any()
}

#[component]
fn DeviceIcon(icon: Icon, devices: Arc<Vec<DeviceChip>>) -> AnyView {
    let state = state_class(device_state(&devices, &icon.device));
    let (kind, glyph) = match icon.kind {
        DeviceKind::Floor => ("floor", "M4 8q4-4 8 0t8 0M4 16q4-4 8 0t8 0"),
        DeviceKind::HeatPump => (
            "heat_pump",
            "M3 5h18v8H3zM6 9h12M7 17l-2 3M12 17v3M17 17l2 3",
        ),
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
