//! One device (`/devices/<id>`): its live state, its day chart and the day's
//! events about it.

use std::sync::Arc;

use energybrain_view::day::{EvSamples, HeaterSamples, KindSamples};
use energybrain_view::device::DevicePage as Device;
use energybrain_view::history::DeviceKind;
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
        Some(KindSamples::Heater(h)) => Some(view! { <HeaterChart m h/> }.into_any()),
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
    // Heaters also show how long they were shed lately.
    let shed = (page.kind == DeviceKind::Heater).then(|| {
        let id = page.id.clone();
        let shed = Resource::new(move || live.resumed(), |_| load_shed_time());
        view! {
            <Transition fallback=|| ()>
                {move || shed.get().and_then(Result::ok)
                    .and_then(|s| s.heater(&id).cloned())
                    .map(|h| view! { <ShedDays heater=h/> })}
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

/// A heater's setpoints. What it reports, and its power, only for a heater that sends them.
#[component]
fn HeaterChart(m: Minutes, h: HeaterSamples) -> impl IntoView {
    let reports = h.reported.iter().any(Option::is_some);
    let metered = h.power.iter().any(Option::is_some);
    let mut lines = Vec::new();
    if reports {
        lines.push(Series::of(
            "Reported",
            "s1",
            Kind::Step,
            &h.reported,
            "°C",
            1,
        ));
    }
    lines.push(Series::of(
        "Decision",
        "s2",
        Kind::Step,
        &h.decision,
        "°C",
        1,
    ));
    lines.push(Series::of("Base", "muted", Kind::Step, &h.base, "°C", 1));
    if metered {
        lines.push(Series::of(
            "Power",
            "muted",
            Kind::Readout,
            &h.power,
            "kW",
            2,
        ));
    }
    let mut shades = vec![Shade::band("shed", h.shed)];
    if metered {
        shades.push(Shade::strip("heating", h.heating));
    }
    let sub = if metered {
        "Shaded where the guard shed it (in observe mode: would have); the strip along the bottom marks when it drew power."
    } else {
        "Shaded where the guard shed it (in observe mode: would have)."
    };
    view! {
        <h2>"Setpoint"</h2>
        <p class="sub">{sub}</p>
        <TimeChart frame=m.frame at=m.at hours=m.hours clock=m.clock series=lines
            shades unit="°C" min_top=10.0/>
        <div class="bands">
            <span><i class="sw shed"></i>"Shed"</span>
            {metered.then(|| view! { <span><i class="sw heating"></i>"Heating"</span> })}
        </div>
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
        <p class="sub">"What the charger offers the car, the limit set in the charger's app, and the guard's limit (in observe mode: the one it would have set; 0 A is a pause)."</p>
        <TimeChart frame=m.frame at=m.at hours=m.hours clock=m.clock series=lines
            shades=vec![Shade::band("override", ev.overridden)] unit="A" min_top=16.0/>
        <div class="bands"><span><i class="sw override"></i>"Temporary limit from the app"</span></div>
    }
}
