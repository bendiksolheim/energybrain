//! The dashboard (`/`): the headline, the house plan with its callouts, and two
//! cards: this hour and the month. Everything is live from the shared status.

use energybrain_view::status::StatusBar;
use leptos::prelude::*;

use crate::api::{load_month, load_plan};
use crate::app::PlanVersion;
use crate::live::Live;
use crate::pages::refresh_every_minute;
use crate::parts::{HourMeter, loaded, tone};
use crate::plan::{HousePlan, StoreyChoice};

#[component]
pub fn DashboardPage() -> impl IntoView {
    let live = Live::get();
    // The plan's geometry is fetched once (again after a save); the live status colours it.
    let version = use_context::<PlanVersion>().map(|v| v.0);
    let plan = Resource::new(move || version.map(|v| v.get()), |_| load_plan());
    // The storey picked with the plan's arrows outlives the plan's redraws.
    let choice: StoreyChoice = RwSignal::new(None);
    // "305 of 312 hours within 5 kWh" for the month card.
    let tick = RwSignal::new(0_u32);
    let month = Resource::new(move || tick.get(), |_| load_month(None));
    refresh_every_minute(tick, || true);
    let within = Signal::derive(move || month.get().and_then(Result::ok).map(|m| m.within));
    view! {
        <Transition fallback=|| view! { <p class="empty">"Loading…"</p> }>
            {move || {
                let plan = plan.get().and_then(Result::ok).flatten();
                loaded(live.status(), "status", |s| view! { <Dashboard status=s plan choice within/> })
            }}
        </Transition>
    }
}

#[component]
fn Dashboard(
    status: StatusBar,
    plan: Option<energybrain_view::house::PlanView>,
    choice: StoreyChoice,
    within: Signal<Option<String>>,
) -> impl IntoView {
    let StatusBar {
        updated,
        mode,
        headline,
        month,
        callouts,
        hour,
        devices,
        ..
    } = status;
    let house = match plan {
        Some(p) => view! {
            <HousePlan plan=p devices callouts choice/>
            <a class="plan-edit" href="/house/edit">"Change the house plan"</a>
        }
        .into_any(),
        None => view! {
            <a class="plan-empty" href="/house/edit">"Add a house plan"</a>
        }
        .into_any(),
    };
    view! {
        <div class="dashboard">
            <section class=format!("headline {}", tone(headline.tone))>
                <p class="eyebrow"><i class="dot" aria-hidden="true"></i>{mode}" · updated "{updated}</p>
                <p class="big">{headline.value}<small>{headline.unit}</small></p>
                <p class="sentence">{headline.sentence}</p>
            </section>
            <div class="house">{house}</div>
            <div class="cards">
                <a class="card stat" href="/energy">
                    <h2>"This hour" <span class="muted">{hour.label.clone()}</span></h2>
                    <p class="big">{format!("{:.2}", hour.used)}<small>"kWh"</small></p>
                    <HourMeter hour/>
                </a>
                <a class="card stat" href="/energy/month">
                    <h2>"This month"</h2>
                    <p class="big">{month.value}<small>{month.unit}</small></p>
                    <p class="muted">"Average of the three highest days"
                        {month.days.map(|d| format!(": {d}"))}</p>
                    <p class="tier"><b>{month.tier}</b><span>{month.price}</span></p>
                    {month.note.map(|n| view! { <p class="within-line">{n}</p> })}
                    {move || within.get().map(|w| view! { <p class="within-line">{w}</p> })}
                </a>
            </div>
        </div>
    }
}
