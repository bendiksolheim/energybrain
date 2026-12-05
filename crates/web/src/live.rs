//! The live status every page shares: the status the page was rendered with, then whatever
//! `/api/stream` pushes once the page runs in the browser.

use energybrain_view::status::StatusBar;
use leptos::prelude::*;

use crate::api::latest_status;
use crate::in_browser;

/// The app-wide live status (a context, provided once by the app).
#[derive(Clone, Copy)]
pub struct Live {
    /// The status as rendered on the server (and fetched once more after hydration).
    rendered: Resource<Result<Option<StatusBar>, ServerFnError>>,
    /// The latest status pushed by the stream; wins over `rendered` once there is one.
    pushed: RwSignal<Option<StatusBar>>,
}

impl Live {
    /// Creates the live status and makes it available to every component below.
    pub fn provide() {
        let live = Self {
            rendered: Resource::new(|| (), |()| latest_status()),
            pushed: RwSignal::new(None),
        };
        in_browser(move || subscribe(live.pushed.write_only()));
        provide_context(live);
    }

    /// The live status from the context.
    pub fn get() -> Self {
        // Invariant: `App` provides `Live` before any route renders.
        #[allow(clippy::expect_used)]
        use_context::<Self>().expect("Live::provide runs in App")
    }

    /// The current status: `None` while loading, then the result (`Ok(None)` before the
    /// engine's first status). Read it inside a `Suspense` or `Transition`.
    pub fn status(self) -> Option<Result<Option<StatusBar>, ServerFnError>> {
        self.pushed
            .get()
            .map(|s| Ok(Some(s)))
            .or_else(|| self.rendered.get())
    }
}

/// Feeds every status from `/api/stream` into `pushed`. `EventSource` reconnects by itself.
#[cfg(all(feature = "hydrate", target_arch = "wasm32"))]
fn subscribe(pushed: WriteSignal<Option<StatusBar>>) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Ok(source) = web_sys::EventSource::new("/api/stream") else {
        return;
    };
    let on_status =
        Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |e: web_sys::MessageEvent| {
            if let Some(bar) = e
                .data()
                .as_string()
                .and_then(|t| serde_json::from_str(&t).ok())
            {
                pushed.set(Some(bar));
            }
        });
    let _ = source.add_event_listener_with_callback("status", on_status.as_ref().unchecked_ref());
    // The app lives as long as the page: keep the listener (and the connection) for good.
    on_status.forget();
}

#[cfg(not(all(feature = "hydrate", target_arch = "wasm32")))]
fn subscribe(_: WriteSignal<Option<StatusBar>>) {}
