# energybrain-web

The web app: Leptos 0.8 components, routes and server functions, rendered on the server
(feature `ssr`) and hydrated in the browser (feature `hydrate`, wasm32). It is phone-first
and read-only, except for uploading the house plan, and it has no authentication: it is
meant for the LAN (a phone reaches it through an HTTPS reverse proxy on the LAN/VPN).

**This is the only crate outside the coverage gate** (`just cov` ignores `crates/web/`). It
therefore holds no logic worth testing:

- what a page shows is computed in [`energybrain-view`](../view/README.md);
- loading and saving are done in [`energybrain-http`](../http/README.md);
- the components here only turn the results into markup.

There is no hand-written JavaScript and there are no JS libraries: the only JS is what
`wasm-bindgen` and Leptos generate.

## Pages

| Route | Page |
|---|---|
| `/` | Dashboard: headline sentence, the house plan with callouts for exceptional devices, this hour and the month |
| `/devices`, `/devices/<id>` | Every device by kind with recent shed time; one device's day chart and events |
| `/energy?date=…&hour=N` | A day: energy per hour against the limit (tap to zoom to an hour), power, the hour budget |
| `/energy/month?month=…` | Tier tiles, each day's highest hour, a day × hour heatmap |
| `/events?date=…&kind=…&device=…` | One day's events, with filter chips |
| `/house/edit` | Upload, check and save `house.toml` (see [docs/house-plan.md](../../docs/house-plan.md)) |

- **Data** loads through server functions (`api.rs`, served at `/fn/…`, named `load_*` so
  they don't clash with the view types). Each one calls a loader in `energybrain-http`.
- **Live status:** the status the page was rendered with, then whatever `/api/stream` pushes,
  is one app-wide `Live` context. While a page is hidden the stream is closed; it reopens on
  `visibilitychange`, and pages refetch through `Live::resumed`. Pages showing today or this
  month also refetch every minute (`pages::refresh_every_minute`).
- **Links instead of handlers:** zoom, pagers and filter chips are plain links, so they work
  before hydration.
- **The cursor** is a page-wide signal shared by every minute chart, set by tapping.

## Look

The look is warm and **light only**; dark mode was dropped on purpose.

- **Surfaces:** a sand background, frosted cards and one amber accent. Shed is a dusty
  violet (`--shed-ink`), distinct from the warning colour.
- **Font:** **Outfit** (SIL OFL, variable woff2, Latin subset, fontsource 5.3.0) is vendored
  in `public/fonts/`. cargo-leptos copies it into the site, so no external requests are made.
- **Styles:** `style/main.css`.
- **Navigation:** pills on wide screens, a bottom tab bar on phones. Pages other than `/` show
  a small live pill: mode, power and a status dot.

## Installable (PWA)

The app is installable through a static `public/manifest.webmanifest` plus the iOS head tags
in the document shell. It has **no service worker**: iOS installs without one, all data is
live, and it would be our first hand-written JS.

- **Status bar:** `default`. `black-translucent` draws white text, which is unreadable on the
  light theme.
- **Icons:** `public/icon.svg` is the source (also the favicon). `just icons` renders the PNGs
  with headless Chromium, and they are committed together with the SVG.

## Building

- **`cargo leptos build`** (`just site`) builds the server binary and the browser bundle into
  `target/site`, configured in the workspace's `[[workspace.metadata.leptos]]`. cargo-leptos
  is pinned to **0.3.11** in CI and the Dockerfile (checksum-verified).
- **The binary** serves the bundle from `ENERGYBRAIN_SITE_ROOT` (default `target/site`;
  `/site` in the image).
- **`disable-erase-components`** is set in the workspace metadata. Otherwise dev bundles
  can't hydrate pages served by a plain-`cargo` build (the simulator).
- **`LEPTOS_OUTPUT_NAME`** is set in `.cargo/config.toml`, so plain-`cargo` servers ask for
  the same file names cargo-leptos writes (`pkg/energybrain.wasm`, not `*_bg.wasm`).
- **Rendering:** routes use `SsrMode::Async` (one complete document). `leptos_meta` isn't
  used: the title and stylesheet are static.
- **`AnyView`** is returned by the house plan's components. Without it the dashboard's view
  type overflows the compiler's query depth in the wasm build. `cargo check` doesn't catch
  that; only a real build (`just site`) does.
- **Browser-only code** goes through `in_browser` or
  `cfg(all(feature = "hydrate", target_arch = "wasm32"))`. `--all-features` builds the
  server with `hydrate` too, and an effect created during server rendering panics.
- **Event handlers** call server functions with `spawn_local`. Handlers never run on the
  server.
- **`just check`** lints this crate for wasm32 (`clippy --features hydrate`) as well as
  natively.

To check pages by hand, run the app against the simulator (`just dev`) and load them in
headless Chromium (`zenika/alpine-chrome`). Pages with the SSE stream open never finish
with `--virtual-time-budget`; use `--timeout=6000` instead.
