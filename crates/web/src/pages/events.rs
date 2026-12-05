//! The events page (`/events`, PLAN.md §13): one day's events by hour, with filter chips by
//! category and device. The chips and the pager are plain links (`?date=…&kind=…&device=…`).

use energybrain_view::day::EventGroup;
use energybrain_view::events::{Chip, EventsPage as Events};
use leptos::prelude::*;
use leptos_router::hooks::use_query_map;

use crate::api::load_events;
use crate::pages::refresh_every_minute;

#[component]
pub fn EventsPage() -> impl IntoView {
    let query = use_query_map();
    let params = move || {
        let q = query.read();
        (q.get("date"), q.get("kind"), q.get("device"))
    };
    let tick = RwSignal::new(0_u32);
    let page = Resource::new(
        move || (params(), tick.get()),
        |((d, k, v), _)| load_events(d, k, v),
    );
    refresh_every_minute(tick, move || {
        page.get_untracked()
            .and_then(Result::ok)
            .is_some_and(|p| p.is_today)
    });
    view! {
        <div class="page-head"><h1 class="page-title">"Events"</h1></div>
        <Transition fallback=|| view! { <p class="empty">"Loading…"</p> }>
            {move || page.get().map(|r| match r {
                Ok(p) => view! { <EventsView page=p/> }.into_any(),
                Err(e) => view! { <p class="empty">"Could not load the events: " {e.to_string()}</p> }.into_any(),
            })}
        </Transition>
    }
}

#[component]
fn EventsView(page: Events) -> impl IntoView {
    let filtered = page.shown != page.total;
    let groups = if page.groups.is_empty() {
        let text = if page.total == 0 {
            "No events this day."
        } else {
            "No events match the filters."
        };
        view! { <p class="empty">{text}</p> }.into_any()
    } else {
        page.groups
            .into_iter()
            .map(|g| view! { <Hour date=page.date.clone() group=g/> })
            .collect_view()
            .into_any()
    };
    view! {
        <nav class="pager" aria-label="Day">
            <a href=page.prev aria-label="Previous day">"‹"</a>
            <span class="label">{page.title}</span>
            <a href=page.next aria-label="Next day">"›"</a>
        </nav>
        {page.today.map(|t| view! { <div class="actions"><a class="ghost" href=t>"Today"</a></div> })}
        {(page.total > 0).then(|| view! {
            <div class="filters">
                <Chips chips=page.kinds label="Kind"/>
                <Chips chips=page.devices label="Device"/>
            </div>
        })}
        {filtered.then(|| view! { <p class="note">{format!("{} of {} events", page.shown, page.total)}</p> })}
        {groups}
    }
}

#[component]
fn Chips(chips: Vec<Chip>, label: &'static str) -> impl IntoView {
    (!chips.is_empty()).then(|| {
        view! {
            <nav class="chips" aria-label=label>
                {chips.into_iter().map(|c| view! {
                    <a class="chip" class:on=c.on href=c.href aria-pressed=c.on.to_string()>
                        {c.label}<span class="count">{c.count}</span>
                    </a>
                }).collect_view()}
            </nav>
        }
    })
}

/// One hour's events, with a link to that hour on the energy page.
#[component]
pub fn Hour(date: String, group: EventGroup) -> impl IntoView {
    let hour = format!("/energy?date={date}&hour={}", group.hour);
    let device = move |id: &str| format!("/devices/{id}?date={date}");
    let rows = group
        .rows
        .into_iter()
        .map(|r| {
            view! {
                <li class=format!("event {}", r.category.key())>
                    <span class="time">{r.time}</span>
                    <span class="what">{r.what}
                        {(r.device != "–").then(|| view! { <a class="device" href=device(&r.device)>{r.device.clone()}</a> })}
                    </span>
                    {(!r.detail.is_empty()).then(|| view! { <span class="detail">{r.detail}</span> })}
                </li>
            }
        })
        .collect_view();
    view! {
        <section class="card hour-events" class:over=group.over>
            <a class="hour-head" href=hour>
                <h2>{group.title}</h2>
                <span class="muted">{group.summary}</span>
                {group.over.then(|| view! { <span class="flag">"over the limit"</span> })}
            </a>
            <ul class="event-list">{rows}</ul>
        </section>
    }
}
