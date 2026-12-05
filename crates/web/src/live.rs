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
    /// Counts the times the page came back to the foreground (PLAN.md §14): an installed app
    /// is suspended in the background, so pages refetch when this changes.
    resumed: RwSignal<u32>,
}

impl Live {
    /// Creates the live status and makes it available to every component below.
    pub fn provide() {
        let live = Self {
            rendered: Resource::new(|| (), |()| latest_status()),
            pushed: RwSignal::new(None),
            resumed: RwSignal::new(0),
        };
        in_browser(move || subscribe(live.pushed.write_only(), live.resumed.write_only()));
        provide_context(live);
    }

    /// The live status from the context.
    pub fn get() -> Self {
        // Invariant: `App` provides `Live` before any route renders.
        #[allow(clippy::expect_used)]
        use_context::<Self>().expect("Live::provide runs in App")
    }

    /// How many times the page has come back to the foreground (tracked).
    pub fn resumed(self) -> u32 {
        self.resumed.get()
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

/// Feeds every status from `/api/stream` into `pushed`. `EventSource` reconnects by itself
/// after errors, but a suspended app (iOS, PLAN.md §14) can come back to a stream that looks
/// open and is dead: so the stream is closed while the page is hidden, reopened when it shows
/// again (the server sends the current status first), and `resumed` is bumped.
#[cfg(all(feature = "hydrate", target_arch = "wasm32"))]
fn subscribe(pushed: WriteSignal<Option<StatusBar>>, resumed: WriteSignal<u32>) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;
    use web_sys::js_sys::Function;
    use web_sys::{EventSource, MessageEvent, VisibilityState};

    let on_status = Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
        if let Some(bar) = e
            .data()
            .as_string()
            .and_then(|t| serde_json::from_str(&t).ok())
        {
            pushed.set(Some(bar));
        }
    });
    let on_status: Function = on_status.into_js_value().unchecked_into();
    let open = move || {
        let source = EventSource::new("/api/stream").ok()?;
        let _ = source.add_event_listener_with_callback("status", &on_status);
        Some(source)
    };
    let source = Rc::new(RefCell::new(open()));
    let on_visibility = Closure::<dyn FnMut()>::new(move || {
        if let Some(old) = source.borrow_mut().take() {
            old.close();
        }
        if document().visibility_state() == VisibilityState::Visible {
            *source.borrow_mut() = open();
            resumed.update(|n| *n += 1);
        }
    });
    let _ = document().add_event_listener_with_callback(
        "visibilitychange",
        on_visibility.as_ref().unchecked_ref(),
    );
    // The app lives as long as the page: keep the listeners for good.
    on_visibility.forget();
}

#[cfg(not(all(feature = "hydrate", target_arch = "wasm32")))]
fn subscribe(_: WriteSignal<Option<StatusBar>>, _: WriteSignal<u32>) {}
