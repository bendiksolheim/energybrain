//! One device (`/devices/<id>`): its live state, its day chart and the day's
//! events about it.

use std::sync::Arc;

use energybrain_view::day::{EvSamples, FloorSamples, HeatPumpSamples, KindSamples};
use energybrain_view::device::DevicePage as Device;
use leptos::prelude::*;
use leptos_router::hooks::{use_params_map, use_query_map};

use crate::api::{load_device, load_shed_time};
use crate::chart::{Frame, Kind, Minutes, Series, Shade, TimeChart};
use crate::live::Live;
use crate::pages::devices::ShedDays;
use crate::pages::events::Hour;
use crate::pages::refresh_every_minute;
use crate::parts::state_class;

#[component]
pub fn DevicePage() -> impl IntoView {
    let params = use_params_map();
    let query = use_query_map();
    let id = move || params.read().get("id").unwrap_or_default();
    let date = move || query.read().get("date");
    let tick = RwSignal::new(0_u32);
    let page = Resource::new(
        move || (id(), date(), tick.get()),
        |(id, d, _)| load_device(id, d),
    );
    refresh_every_minute(tick, move || {
        page.get_untracked()
            .and_then(Result::ok)
            .is_some_and(|p| p.is_today)
    });
    view! {
        <Transition fallback=|| view! { <p class="empty">"Loading…"</p> }>
            {move || page.get().map(|r| match r {
                Ok(p) => view! { <DeviceView page=p/> }.into_any(),
                Err(e) => view! {
                    <div class="page-head"><a class="back" href="/devices">"‹ Devices"</a></div>
                    <p class="empty">{e.to_string()}</p>
                }.into_any(),
            })}
        </Transition>
    }
}

#[component]
fn DeviceView(page: Device) -> impl IntoView {
    let live = Live::get();
    let id = page.id.clone();
    let now = move || {
        live.status()
            .and_then(Result::ok)
            .flatten()
            .and_then(|s| s.devices.into_iter().find(|d| d.id == id))
            .map(|d| {
                view! {
                    <section class=format!("card device-now {}", state_class(d.state))>
                        <p class="eyebrow"><i class="dot" aria-hidden="true"></i>{d.label}
                            {d.excluded.then_some(" · not shed")}</p>
                        <p class="big">{d.power}</p>
                        {d.setpoint.map(|s| view! {
                            <p class="muted">{s}{d.base.map(|b| format!(" · {b}"))}</p>
                        })}
                    </section>
                }
            })
    };
    let m = Minutes {
        frame: Frame {
            range: Signal::stored((page.from, page.to)),
            cursor: RwSignal::new(None),
        },
        at: Arc::new(page.at.clone()),
        hours: Arc::new(page.hours.clone()),
        clock: page.clock.clone(),
    };
    let chart = match page.samples.clone() {
        Some(_) if page.at.is_empty() => None,
        Some(KindSamples::Floor(f)) => Some(view! { <FloorChart m f/> }.into_any()),
        Some(KindSamples::HeatPump(h)) => Some(view! { <HeatPumpChart m h/> }.into_any()),
        Some(KindSamples::EvCharger(ev)) => Some(view! { <EvChart m ev/> }.into_any()),
        Some(KindSamples::Monitor { power, drawing }) => {
            let lines = vec![Series::of("Power", "s1", Kind::Line, &power, "kW", 2)];
            Some(
                view! {
                    <TimeChart frame=m.frame at=m.at hours=m.hours clock=m.clock series=lines
                        shades=vec![Shade::strip("heating", drawing)] unit="kW" min_top=0.5/>
                }
                .into_any(),
            )
        }
        None => None,
    }
    .unwrap_or_else(|| view! { <p class="empty">"No samples this day."</p> }.into_any());
    // Floors and heat pumps also show how long they were shed lately.
    let shed = page.kind.thermostat().then(|| {
        let id = page.id.clone();
        let shed = Resource::new(move || live.resumed(), |_| load_shed_time());
        view! {
            <Transition fallback=|| ()>
                {move || shed.get().and_then(Result::ok)
                    .and_then(|s| s.floor(&id).cloned())
                    .map(|f| view! { <ShedDays floor=f/> })}
            </Transition>
        }
    });
    let events = if page.events.is_empty() {
        view! { <p class="empty">"No events this day."</p> }.into_any()
    } else {
        let date = page.date.clone();
        page.events
            .into_iter()
            .map(|g| view! { <Hour date=date.clone() group=g/> })
            .collect_view()
            .into_any()
    };
    view! {
        <div class="page-head">
            <a class="back" href="/devices">"‹ Devices"</a>
            <h1 class="page-title">{page.name}</h1>
        </div>
        {now}
        <nav class="pager" aria-label="Day">
            <a href=page.prev aria-label="Previous day">"‹"</a>
            <span class="label">{page.title}</span>
            <a href=page.next aria-label="Next day">"›"</a>
        </nav>
        {page.today.map(|t| view! { <div class="actions"><a class="ghost" href=t>"Today"</a></div> })}
        <section class="card">{chart}</section>
        {shed}
        <div class="section-head">
            <h2>"Events"</h2>
            <a class="more" href=page.all_events>"On the events page →"</a>
        </div>
        {events}
    }
}

#[component]
fn FloorChart(m: Minutes, f: FloorSamples) -> impl IntoView {
    let lines = vec![
        Series::of("Reported", "s1", Kind::Step, &f.reported, "°C", 1),
        Series::of("Decision", "s2", Kind::Step, &f.decision, "°C", 1),
        Series::of("Base", "muted", Kind::Step, &f.base, "°C", 1),
        Series::of("Power", "muted", Kind::Readout, &f.power, "kW", 2),
    ];
    view! {
        <h2>"Setpoint"</h2>
        <p class="sub">"Shaded where the guard shed the floor (in observe mode: would have); the strip along the bottom marks when it drew power."</p>
        <TimeChart frame=m.frame at=m.at hours=m.hours clock=m.clock series=lines
            shades=vec![Shade::band("shed", f.shed), Shade::strip("heating", f.heating)]
            unit="°C" min_top=10.0/>
        <div class="bands">
            <span><i class="sw shed"></i>"Shed"</span>
            <span><i class="sw heating"></i>"Heating"</span>
        </div>
    }
}

#[component]
fn HeatPumpChart(m: Minutes, h: HeatPumpSamples) -> impl IntoView {
    let lines = vec![
        Series::of("Decision", "s2", Kind::Step, &h.decision, "°C", 1),
        Series::of("Base", "muted", Kind::Step, &h.base, "°C", 1),
    ];
    view! {
        <h2>"Setpoint"</h2>
        <p class="sub">"What energybrain sends the heat pump, and its normal setpoint. The unit reports nothing back. Shaded where the guard set it back (in observe mode: would have)."</p>
        <TimeChart frame=m.frame at=m.at hours=m.hours clock=m.clock series=lines
            shades=vec![Shade::band("shed", h.shed)] unit="°C" min_top=10.0/>
        <div class="bands"><span><i class="sw shed"></i>"Shed"</span></div>
    }
}

#[component]
fn EvChart(m: Minutes, ev: EvSamples) -> impl IntoView {
    let lines = vec![
        Series::of("Offered", "s3", Kind::Step, &ev.offered, "A", 0),
        Series::of("Guard limit", "s2", Kind::Step, &ev.limit, "A", 0),
        Series::of("Charger limit", "muted", Kind::Step, &ev.max, "A", 0),
        Series::of("Power", "muted", Kind::Readout, &ev.power, "kW", 2),
    ];
    view! {
        <h2>"Current"</h2>
        <p class="sub">"What the charger offers the car, the limit set in the Easee app, and the guard's limit (in observe mode: the one it would have set; 0 A is a pause)."</p>
        <TimeChart frame=m.frame at=m.at hours=m.hours clock=m.clock series=lines
            shades=vec![Shade::band("override", ev.overridden)] unit="A" min_top=16.0/>
        <div class="bands"><span><i class="sw override"></i>"Temporary limit from the app"</span></div>
    }
}
