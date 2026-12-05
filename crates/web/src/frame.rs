//! The frame around every page (PLAN.md §13): the brand, the page nav (pills at the top on
//! wide screens, a tab bar along the bottom on phones) and, away from the dashboard, a tiny
//! live pill (mode · power · a status dot).

use leptos::prelude::*;
use leptos_router::components::A;
use leptos_router::hooks::use_location;

use crate::live::Live;
use crate::parts::tone;

/// The pages in the nav: path, name, and the icon's path data (24 × 24, stroked).
const PAGES: [(&str, &str, &str); 4] = [
    (
        "/",
        "Dashboard",
        "M4 11 12 4l8 7v8a1 1 0 0 1-1 1h-4v-6h-6v6H5a1 1 0 0 1-1-1z",
    ),
    (
        "/devices",
        "Devices",
        "M5 4h5v5H5zM14 4h5v5h-5zM5 15h5v5H5zM14 15h5v5h-5z",
    ),
    ("/energy", "Energy", "M13 3 5 14h6l-1 7 8-11h-6z"),
    (
        "/events",
        "Events",
        "M8 6h12M8 12h12M8 18h12M4 6h.01M4 12h.01M4 18h.01",
    ),
];

#[component]
pub fn TopBar() -> impl IntoView {
    let location = use_location();
    let dashboard = move || location.pathname.get() == "/";
    let links = PAGES
        .iter()
        .map(|&(href, name, icon)| {
            // `/energy/month` is still Energy.
            let exact = href == "/";
            view! {
                <A href=href exact=exact>
                    <svg viewBox="0 0 24 24" aria-hidden="true"><path d=icon/></svg>
                    <span>{name}</span>
                </A>
            }
        })
        .collect_view();
    view! {
        <header class="topbar">
            <a class="brand" href="/" aria-label="energybrain">
                <svg viewBox="0 0 24 24" aria-hidden="true">
                    <circle cx="12" cy="12" r="3.2"/>
                    <path d="M12 2.5v3M12 18.5v3M2.5 12h3M18.5 12h3M5.3 5.3l2.1 2.1M16.6 16.6l2.1 2.1M5.3 18.7l2.1-2.1M16.6 7.4l2.1-2.1"/>
                </svg>
                <span>"energybrain"</span>
            </a>
            <nav class="pages" aria-label="Pages">{links}</nav>
            <Show when=move || !dashboard()>
                <LivePill/>
            </Show>
        </header>
    }
}

/// Mode · power · a dot in the status's tone, so every page shows the engine is alive.
#[component]
fn LivePill() -> impl IntoView {
    let live = Live::get();
    view! {
        <Transition fallback=|| ()>
            {move || live.status().and_then(Result::ok).flatten().map(|s| view! {
                <a class=format!("live-pill {}", tone(s.health)) href="/" title=format!("Updated {}", s.updated)>
                    <i class="dot" aria-hidden="true"></i>
                    <span>{s.mode}</span>
                    <span class="sep" aria-hidden="true">"·"</span>
                    <b>{s.power}</b>
                </a>
            })}
        </Transition>
    }
}
