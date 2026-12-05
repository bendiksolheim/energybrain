//! The document shell and the routes.

use leptos::prelude::*;
use leptos_router::components::{Route, Router, Routes};
use leptos_router::{SsrMode, path};

use crate::frame::TopBar;
use crate::live::Live;
use crate::pages::{
    DashboardPage, DayPage, DevicePage, DevicesPage, EventsPage, HouseEditPage, MonthPage,
};

/// The HTML document around the app (server only).
pub fn shell(options: LeptosOptions) -> impl IntoView {
    view! {
        <!DOCTYPE html>
        <html lang="en">
            <head>
                <meta charset="utf-8"/>
                // `viewport-fit=cover`: the page runs to the screen's edges, and the CSS pads
                // the top bar, tab bar and sides with `env(safe-area-inset-*)`.
                <meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover"/>
                <meta name="color-scheme" content="light"/>
                <title>"energybrain"</title>
                // Installable as an app (PLAN.md §14): "Add to Home Screen" on iOS opens it
                // standalone. The status bar stays `default` (dark text) and takes the
                // background's top colour: `black-translucent` draws white text, which would
                // vanish on the light background.
                <link rel="manifest" href="/manifest.webmanifest"/>
                <link rel="icon" href="/icon.svg" type="image/svg+xml"/>
                <link rel="apple-touch-icon" href="/apple-touch-icon.png"/>
                <meta name="theme-color" content="#f7f2e9"/>
                <meta name="apple-mobile-web-app-capable" content="yes"/>
                <meta name="apple-mobile-web-app-status-bar-style" content="default"/>
                <meta name="apple-mobile-web-app-title" content="energybrain"/>
                <link rel="stylesheet" href="/pkg/energybrain.css"/>
                <AutoReload options=options.clone()/>
                <HydrationScripts options/>
            </head>
            <body>
                <App/>
            </body>
        </html>
    }
}

/// The app: the top bar and the page for the route (PLAN.md §13). The live status is shared
/// by every page through [`Live`].
///
/// Routes render with [`SsrMode::Async`]: the server waits for every resource and sends one
/// complete document. The data is local and quick, so streaming would only add markup.
#[component]
pub fn App() -> impl IntoView {
    provide_context(PlanVersion(RwSignal::new(0)));
    Live::provide();
    view! {
        <Router>
            <TopBar/>
            <main>
                <Routes transition=true fallback=|| view! { <p class="empty">"Nothing here."</p> }>
                    <Route path=path!("/") view=DashboardPage ssr=SsrMode::Async/>
                    <Route path=path!("/devices") view=DevicesPage ssr=SsrMode::Async/>
                    <Route path=path!("/devices/:id") view=DevicePage ssr=SsrMode::Async/>
                    <Route path=path!("/energy") view=DayPage ssr=SsrMode::Async/>
                    <Route path=path!("/energy/month") view=MonthPage ssr=SsrMode::Async/>
                    <Route path=path!("/events") view=EventsPage ssr=SsrMode::Async/>
                    <Route path=path!("/house/edit") view=HouseEditPage ssr=SsrMode::Async/>
                </Routes>
            </main>
        </Router>
    }
}

/// Bumped when a new house plan is saved, so the header fetches the plan again.
#[derive(Clone, Copy)]
pub struct PlanVersion(pub RwSignal<u32>);
