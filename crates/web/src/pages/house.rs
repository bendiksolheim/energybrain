//! The house plan editor (`/house/edit`, PLAN.md §12): choose the `house.toml` the house-plan
//! skill made, see what is wrong with it and how it will look, then save it. Checking and
//! saving happen on the server (`energybrain_http::check_plan_text` / `save_plan`).

use energybrain_view::house::{PlanCheck, PlanEditor};
use leptos::prelude::*;

use crate::api::{check_plan, load_plan_editor, save_plan};
use crate::app::PlanVersion;
use crate::plan::HousePlan;

#[component]
pub fn HouseEditPage() -> impl IntoView {
    let editor = Resource::new(|| (), |()| load_plan_editor());
    view! {
        <Transition fallback=|| view! { <p class="empty">"Loading…"</p> }>
            {move || editor.get().map(|r| match r {
                Ok(e) => view! { <Editor editor=e/> }.into_any(),
                Err(e) => view! { <p class="empty">"Could not load the plan: " {e.to_string()}</p> }.into_any(),
            })}
        </Transition>
    }
}

#[component]
fn Editor(editor: PlanEditor) -> impl IntoView {
    let PlanEditor { text, saved, check } = editor;
    let text = RwSignal::new(text);
    let saved = RwSignal::new(saved);
    let check = RwSignal::new(check);
    let message = RwSignal::new(None::<String>);
    let version = use_context::<PlanVersion>();

    // Event handlers only run in the browser, so the server calls happen there too.
    let run_check = move || {
        let t = text.get_untracked();
        leptos::task::spawn_local(async move {
            match check_plan(t).await {
                Ok(c) => check.set(c),
                Err(e) => message.set(Some(format!("Could not check: {e}"))),
            }
        });
    };
    let on_save = move |_| {
        let t = text.get_untracked();
        message.set(Some("Saving…".to_owned()));
        leptos::task::spawn_local(async move {
            match save_plan(t).await {
                Ok(e) => {
                    saved.set(e.saved);
                    check.set(e.check);
                    message.set(Some("Saved. The front page shows it now.".to_owned()));
                    if let Some(PlanVersion(v)) = version {
                        v.update(|n| *n += 1);
                    }
                }
                Err(e) => message.set(Some(format!("Not saved: {e}"))),
            }
        });
    };
    let on_file = move |ev: leptos::ev::Event| {
        read_file(&ev, move |content| {
            text.set(content);
            message.set(None);
            run_check();
        });
    };

    view! {
        <section class="card plan-editor">
            <h2>"House plan"</h2>
            <p class="sub">{move || saved.get().unwrap_or_else(|| "No plan saved yet.".to_owned())}</p>
            <p class="note">
                "Make house.toml from your drawings with the house-plan skill in the Claude app, \
                 then choose it here. Check shows what's wrong and how it will look; Save puts it \
                 on the front page. Devices are placed with room = \"…\" in energybrain.toml."
            </p>
            <div class="actions">
                <label class="ghost file">
                    "Choose house.toml"
                    <input type="file" accept=".toml,text/plain" on:change=on_file/>
                </label>
                <button class="ghost" on:click=move |_| run_check()>"Check"</button>
                <button
                    class="ghost primary"
                    on:click=on_save
                    disabled=move || check.with(|c| c.error.is_some())
                >"Save"</button>
                <a class="ghost" href="/">"Front page"</a>
            </div>
            {move || message.get().map(|m| view! { <p class="message">{m}</p> })}
            <details class="plan-text">
                <summary>"Text"</summary>
                <textarea
                    rows="16"
                    spellcheck="false"
                    prop:value=move || text.get()
                    on:input=move |ev| text.set(event_target_value(&ev))
                ></textarea>
            </details>
        </section>
        {move || view! { <Check check=check.get()/> }}
    }
}

#[component]
fn Check(check: PlanCheck) -> AnyView {
    let PlanCheck {
        error,
        warnings,
        placed,
        unplaced,
        preview,
    } = check;
    view! {
        {error.map(|e| view! { <section class="card problem error"><h2>"Can't be used"</h2><p>{e}</p></section> })}
        {(!warnings.is_empty()).then(|| view! {
            <section class="card problem warning">
                <h2>"Check these"</h2>
                <ul>{warnings.into_iter().map(|w| view! { <li>{w}</li> }).collect_view()}</ul>
            </section>
        })}
        {preview.map(|p| view! { <HousePlan plan=p devices=Vec::new()/> })}
        {(!placed.is_empty() || !unplaced.is_empty()).then(|| view! {
            <section class="card">
                <h2>"Devices"</h2>
                <ul class="placed">
                    {placed.into_iter().map(|p| view! {
                        <li><b>{p.device}</b>" → "{p.room}<span class="note">" · "{p.storey}</span></li>
                    }).collect_view()}
                </ul>
                {(!unplaced.is_empty()).then(|| view! {
                    <p class="note">"Not on the plan (no room): " {unplaced.join(", ")}</p>
                })}
            </section>
        })}
    }
    .into_any()
}

/// Reads the chosen file as text and hands it to `done` (browser only).
#[cfg(all(feature = "hydrate", target_arch = "wasm32"))]
fn read_file(ev: &leptos::ev::Event, done: impl FnOnce(String) + 'static) {
    use wasm_bindgen::JsCast;
    use wasm_bindgen::closure::Closure;

    let Some(input) = ev
        .target()
        .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
    else {
        return;
    };
    let Some(file) = input.files().and_then(|f| f.get(0)) else {
        return;
    };
    let Ok(reader) = web_sys::FileReader::new() else {
        return;
    };
    let r = reader.clone();
    let onload = Closure::once_into_js(move || {
        if let Some(text) = r.result().ok().and_then(|v| v.as_string()) {
            done(text);
        }
    });
    reader.set_onload(Some(onload.unchecked_ref()));
    let _ = reader.read_as_text(&file);
}

#[cfg(not(all(feature = "hydrate", target_arch = "wasm32")))]
fn read_file(_: &leptos::ev::Event, _: impl FnOnce(String) + 'static) {}
