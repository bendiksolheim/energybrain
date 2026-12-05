//! One module per page.

mod dashboard;
mod day;
mod device;
mod devices;
mod events;
mod house;
mod month;

pub use dashboard::DashboardPage;
pub use day::DayPage;
pub use device::DevicePage;
pub use devices::DevicesPage;
pub use events::EventsPage;
pub use house::HouseEditPage;
use leptos::prelude::*;
use leptos_router::components::A;
pub use month::MonthPage;

/// Bumps `tick` every minute while `live()` holds (today, this month), so a page whose
/// resource depends on `tick` refetches and keeps filling in.
pub fn refresh_every_minute(tick: RwSignal<u32>, live: impl Fn() -> bool + 'static) {
    crate::in_browser(move || {
        set_interval(
            move || {
                if live() {
                    tick.update(|n| *n += 1);
                }
            },
            std::time::Duration::from_secs(60),
        );
    });
}

/// The energy page's Day / Month toggle.
#[component]
pub fn EnergyTabs() -> impl IntoView {
    view! {
        <div class="page-head">
            <h1 class="page-title">"Energy"</h1>
            <nav class="segmented" aria-label="Range">
                <A href="/energy" exact=true>"Day"</A>
                <A href="/energy/month">"Month"</A>
            </nav>
        </div>
    }
}
