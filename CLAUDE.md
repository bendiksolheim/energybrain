# energybrain — working rules for Claude Code

The full design and milestone plan is in `PLAN.md`. Read it before starting work, and
keep it up to date if a decision changes.

## Commands
- `just check` — fmt check, clippy (`-D warnings`), all tests, coverage gate. Must be green before every commit.
- `just test` — `cargo test --workspace --all-features`
- `just cov` — `cargo llvm-cov --workspace --all-features --fail-under-lines 100 --ignore-filename-regex '(^|/)main\.rs$'`
- `just run` — run locally with `config/example.toml`
- `just arch` — render the architecture diagrams (`docs/architecture/`) and show them with kitty
  graphics (a new Rex tab inside Rex). **Update `system.d2`/`engine.d2` and re-run it whenever
  crates, `Input`/`Output` kinds, the engine pipeline or external systems change**; commit the
  `.d2` and `.svg` files together.
- `just dev` — energybrain + simulated house on accelerated time, against mosquitto in a
  container: Apple `container` on macOS, Docker elsewhere, `EB_RUNTIME=docker|container`
  overrides (`just dev-down` stops it; `just sim <control> <value>`, `just dev-pub`, `just dev-sub`
  poke and watch it). See `docs/dev.md`. The user runs these.

## Non-negotiables
- **100 % line coverage**, enforced. The only excluded file is `crates/app/src/main.rs`, which holds plumbing only. No coverage-exclusion attributes, no `cfg(coverage)`. If something can't be tested, refactor it.
- `energybrain-core` is pure: no tokio, no I/O, no reading the system clock. Time always comes in as an argument.
- Physical quantities use the unit newtypes (`Kw`, `Kwh`, `Celsius`, …), never bare `f64`, across module boundaries.
- Store timestamps in UTC. Local time (`Europe/Oslo` by default) is used only through `LocalCalendar`, for hour and day bucketing. Test DST days explicitly.
- No `_ =>` catch-all arms on `Input`, `Output` or `ProposalKind`.
- Never write setpoints in `Observe` or `Off` mode. One exception, agreed with the user: leaving
  `Active` first writes every zone we changed back to its base (the last act of `Active`), then
  switches mode. Every setpoint decision carries reasons.
- `unsafe_code = "forbid"`. Library crates use `thiserror`. No `unwrap()`/`expect()` in non-test code unless the invariant is documented in a comment right next to it.
- Don't add dependencies beyond those listed in PLAN.md §3 without recording why below.

## Workflow
- Work milestone by milestone (PLAN.md §5). Write tests together with the code.
- Commit at the end of each green milestone (or smaller green steps) with descriptive messages.
- M0 needs answers from the user (HAN payloads, Z-Wave topics, tariff table). Ask early, and record the answers in the section below and in `config/example.toml`.

## Environment facts (fill in during M0)
- MQTT broker: on the LAN, port 1883 (the real address lives only in the gitignored config;
  `config/example.toml` uses the placeholder `192.168.1.10`), no TLS, username + password. Credentials live only in a
  gitignored config file (`config/*.toml` except `example.toml` is ignored) — never commit them.
- HAN reader + topics + payload format: Tibber Pulse (local MQTT) on a **Kaifa MA304H3E**
  (3-phase, list id `KFM_001`, IT net: UL2 reads 0).
  Topic **`tibber`**, one complete HDLC frame (`7e … 7e`) per message:
  - 41 B list 1 every ~2.5 s: active import power (W, u32);
  - 123 B list 2 every 10 s: list id, meter id, type, P+, P−, Q+, Q− (W/var), IL1–3 (mA),
    UL1–3 (0.1 V);
  - list 3 hourly at hh:00:10: list 2 + meter clock + cumulative A+, A−, R+, R− (Wh);
  - ~400 B JSON `{"status":{…}}` from the Pulse itself — ignore.
  The DLMS header carries a 12-byte date-time in **local time with deviation unspecified**
  (`0x8000`); clock-status byte `0x00` in winter (DST bit `0x80` expected in summer).
- Zones (id, setpoint topic, power topic, nominal kW, priority): Heatit **Z-TRM3**, via Z-Wave JS UI
  in *value only* mode. Per device `zwave/<Room>/<Device>/`:
  `67/1/setpoint/1` (heating setpoint °C, plain number; write to `…/set`, echoed twice within 1 s),
  `50/1/value/66049` (power W, reported on change and roughly every 90 s, ~0.1 W when idle),
  `50/1/value/65537` (kWh total), `66/1/state` (1 = heating, 0 = idle), `64/1/mode` (1 = heat),
  `49/2` / `49/4` `Air_temperature` (room / floor sensor), `status` (`true` = alive).
  Devices (anonymised in the repo; real names only in the gitignored config):
  `Bathroom/Floor_bathroom`, `Hallway/Floor_hallway`, `Basement/Floor_basement`,
  `Guest/Floor_guest_1`, `Guest/Floor_guest_2`, `Laundry/Heating_cable` (measured ~575 W when on).
  Shed priority (lower sheds first, configurable): 1 `bathroom`, 2 `laundry`, 3 `hallway`,
  4 `guest_1`, 5 `guest_2`, 6 `basement` (already at 15 °C, little to gain). The guest
  zones are a separate unit, currently empty: shedding allowed, but must stay switchable per
  zone (HomeKit `shed_allowed`). Heater sizes unknown → learned from power reports
  (`nominal_kw` default 1 kW until learned). `shed_delta` 4 °C everywhere (Basement → 11 °C ok).
  `Living/Ceiling_light` is a ceiling-light switch: ignored.
- Grid company + capacity tiers: **Tensio TS**. Tiers (kW, kr/month): 0–2 131, 2–5 233, 5–10 397,
  10–15 585, 15–20 775, 20–25 964, 25–50 1655, 50–75 2599, 75–100 3544, 100–150 5117,
  150–200 7003, 200–300 10147, 300–400 13925, 400–500 17697, >500 21473.
  Energy charge (later): day 06–22 37.79 øre/kWh, night 22–06 23.79 øre/kWh (no separate weekend
  rate in the table; source: `docs/tier-table.md`). Capacity basis assumed **hourly** (not confirmed with Tensio).
- Target tier: **2–5 kW** (limit 5 kWh/h − 0.3 margin). Observe mode reports hours where it
  is unreachable (EV charging) to judge whether the target is realistic.
- Runtime host: Docker on amd64. No metrics stack: Grafana/VictoriaMetrics dropped from
  compose; observe mode is reviewed via `/api/events`.
- Other big loads: Easee Charge Lite EV charger (WiFi/cloud API; controlled since E4 when
  `[ev]` is configured, PLAN.md §9), heat pump (not controllable yet, only in the meter reading; an IR blaster is on its way,
  model unknown: write-only, no readings, power will be estimated).
- EV: Jaguar I-Pace on the Easee, charging **1-phase** (10 A ≈ 2.2–2.3 kW; 6 A min ≈ 1.4 kW,
  32 A max ≈ 7.4 kW). Usually run at 10–15 A from the Easee app. No departure target needed
  yet: the charger may be shed freely. Easee/Tibber smart charging is off (no competing
  controller).
- HomeKit: Homebridge **Easy MQTT** plugin. Zigbee2MQTT also exists but is unrelated.

## Decision log
- M1: `energybrain::version()` exists so the coverage gate has lines to measure (llvm-cov fails
  an empty workspace).
- Clippy `unwrap_used`/`expect_used` are warn (→ error under `-D warnings`); `clippy.toml` allows
  them in tests. A documented-invariant `expect` needs a local `#[allow]` plus the comment.
- HAN: new pure crate `energybrain-han` parses Kaifa HDLC/DLMS frames (CRC-16 hand-rolled, no new
  dependency). It replaces the plain-number/JSON HAN parsing originally planned for the mqtt crate.
- Echo detection: a reported setpoint within ±0.25 °C of our last write is an echo **regardless
  of elapsed time**, until a different value is reported. The learned base per zone is persisted.
  (Prevents learning a shed value as base after a restart.)
- `ZonePower` is a last-known value (Z-Wave reports on change); `nominal_kw` is only a fallback
  until the first power report arrives.
- Hour rollover does not force-release sheds; the budget resets and normal hysteresis decides.
  Every release (any time) goes through the `restore_stagger`.
- Shedding uses a per-zone `shed_delta`, default 4 °C, clamped to `min_setpoint`.
- While shed: a user setpoint above the cap → override (default 2 h, zone not shed); at or below
  the cap → becomes the new base, no override. An expired override's value remains the base.
- No seeding of earlier peaks: history starts on deploy day (fewer known days ⇒ more conservative).
- Tier bands are half-open `[from, to)`.
- Meter timestamps: power readings (list 1/2) use **receive time** from the app's `Clock`
  (staleness stays meaningful and consistent with ticks); the cumulative register (list 3)
  uses the **meter's own clock** (hh:00:00, converted from local time via the calendar's zone),
  so the hour value is `Measured` rather than interpolated across a 10 s delay.
- Hour energy is upserted: `Meter::advance` emits an `Estimated` value at rollover; the
  register later supersedes it with `Measured`/`Interpolated`.
- `clippy.toml` disallows `Timestamp::now`, `Zoned::now`, `SystemTime::now` workspace-wide;
  only `SystemClock` may opt out with a local `#[allow]`.
- Hour limit simplified (user decision): target tier bound, relaxed to today's highest
  completed hour if higher, minus margin. No month-end relaxation, no "tier lost" mode.
- Zones learn `heating_kw` (EMA of power reports > 50 W, persisted) and record per-zone hourly
  kWh from the thermostat's counter (`50/1/value/65537`).
- Persisted guard event log + `GET /api/events` replace dashboards for reviewing observe mode.
- Kaifa frame date-times are local wall-clock time; the han crate resolves them with the
  configured zone, using the DST status bit to pick the right side of the fall-back hour.
- Kaifa list 3 (real capture 2026-11-15 22:00:10 local, 157 B): the meter clock reads hh:00:10,
  but the registers are the values captured at the hour shift (Norwegian HAN spec), so
  `Register::captured_at` moves a clock within the first minute of an hour back to hh:00:00.
- HAN fixtures in `tests/fixtures/han/` are real frames with the meter serial replaced by
  `1234567890123456` and the FCS recomputed. Never commit the real serial.
- **Tests live inside each crate** (`#[cfg(test)]` modules, e.g. `core/src/scenarios.rs`), not in
  `tests/` dirs: an integration-test binary links a second instrumented copy of the crate, and
  llvm-cov then reports functions only one binary calls as uncovered.
- Scenario/replay tests are a closed-loop Rust simulation (house + meter + echoing thermostats)
  instead of CSV traces: typed, readable, and Active-mode feedback is real. Snapshots via `insta`
  (`INSTA_UPDATE=new`, review the `.snap.new`, then rename) — no `cargo-insta` needed.
- Guard credit (observe mode): a shed zone still drawing is credited its whole saving since the
  shed; when such a zone is released its saving is **banked** for the rest of the hour, otherwise
  observe mode re-sheds everything after the first release.
- `Engine::new(config, persisted, now)` and `Input::SetMode { at, mode }` take time explicitly;
  outputs gained `WouldWrite`, `PersistZoneBase`, `PersistMode`, `PersistShedAllowed`.
- Core derives `serde::Serialize` (serde is pure) on status/event types so MQTT
  `energybrain/status`, HTTP `/api/state` and the stored event log share one JSON shape, pinned by
  insta snapshots in `core/src/io.rs`. Timestamps serialize as RFC 3339 UTC.
- Units serialize as `{"value": 5.3, "unit": "kWh"}` (user request: bare numbers left readers
  guessing kW vs kWh). The unit string is the same literal `Display` uses (`Kwh::UNIT`). JSON
  field names don't repeat the unit: `heating_kw` → `heating_power`, `DayPeak`/`HourEnergy`
  `kwh` → `energy`, override event `value` → `setpoint` (`#[serde(rename)]` only; Rust names
  unchanged). Tier `price` is `"kr"` (per month, implied by context). Events stored before the
  change keep bare numbers; no migration (nothing deployed yet). The sim's `sim/state` uses the
  same shape (`power`, `loads`, `temperature`, `setpoint`, `outdoor`, `register`).
- `rumqttc`/`rumqttd` are used with `default-features = false` (no TLS; the broker is plain TCP).
- M7 MQTT tests: **embedded `rumqttd`** (in-process, free port, with username/password auth)
  — no Docker or testcontainers needed. Built from a TOML snippet since `rumqttd::Config` is serde.
- MQTT retained status topics are published only when their payload changes and all re-sent on
  every `ConnAck`. Setpoint writes go to `<setpoint>/set`, QoS 1, not retained.
- Coverage gotcha: llvm-cov's *summary* (what `--fail-under-lines` checks) sums each function's
  own line coverage, so a line holding only a `?` error branch after a closure (e.g. `})?;` closing
  a `query_map` closure) counts as missed even when `--show-missing-lines`/HTML show nothing. Fix
  by making the closure a named function so the `?` shares a line with covered code. To find such
  lines, export JSON (`cargo llvm-cov report --json`) and look for per-function zero regions.
- Upgraded to **jiff 1.0** (released 2026-11-15) across all crates: `Zoned` → `ZonedDateTime`,
  `to_zoned` → `to_zoned_datetime`. Keep every crate on the same jiff major.
- Store: per-zone state (base, last write, learned power, shed permission, override) lives in one
  `zones` row instead of separate `zone_writes`/`overrides` tables. Events are stored as their
  JSON plus indexed `at`/`kind`/`zone` columns.
- `/metrics` is rendered by hand in Prometheus text format from the latest `Status` plus write
  counters (`energybrain-http::Metrics`) instead of using `metrics` +
  `metrics-exporter-prometheus`: those need a process-global recorder, which is awkward to test
  and adds two dependencies. Metric names are unchanged from PLAN.md.
- `/healthz` is 503 with reasons when: no status yet, the last status is older than 30 s (engine
  loop stalled), the meter is stale/has no data, or MQTT is disconnected.
- App: `run()` creates the MQTT link itself (subscriptions come from the translator); MQTT
  events reach the `select!` loop through a forwarding task (cancel-safe), and the store runs on
  its own thread fed by a channel. `/api/events` opens a separate SQLite connection per query.
- Graceful stop (SIGTERM/Ctrl-C): `Engine::shutdown` restores shed zones in Active mode without
  changing the persisted mode, then MQTT is flushed (disconnect + wait), and the store thread and
  HTTP server are stopped.
- Deployment: `deploy/Dockerfile` (rust:1.100 build → distroless cc nonroot, `/data` volume,
  `/config/energybrain.toml`), `deploy/docker-compose.yml` (credentials from `deploy/.env`,
  both gitignored). CI builds the image; locally `just docker` works only where Docker is
  installed (the Linux dev machine, not the Mac). jiff's `tzdb-bundle-always` embeds the tz database so `Europe/Oslo` resolves in distroless.
- Releases: publishing a GitHub release runs `.github/workflows/release.yml`, which reuses
  `ci.yml` (`workflow_call`) as a gate, then pushes `deploy/Dockerfile` (amd64 only) to Docker Hub
  as `<DOCKER_USERNAME>/energybrain`. Releases are plain integers (user decision, no semver):
  git tag `vN` → image tags `N` and `latest`; a pre-release `vN-rc.1` → only `N-rc.1`. A first
  job rejects any other tag name, since metadata-action would otherwise push only `latest`. Needs repo secrets `DOCKER_USERNAME` and `DOCKER_PASSWORD` (same names as the
  user's other Docker Hub projects). Running
  the published image is documented in `docs/docker.md` with `docs/compose.yml`.
- Toolchain is **pinned** to an exact version in `rust-toolchain.toml` (now 1.100.0); CI installs
  it with `rustup toolchain install` and the Dockerfile uses the matching `rust:X.Y` image. A
  floating `stable` let CI pick up Rust 1.100 (new `clippy::assert_is_empty`) while local was
  1.97, so `just check` failed only on CI. Bump all three together, deliberately.
  `rust-version` in `Cargo.toml` stays the MSRV (1.97). Empty-collection asserts use
  `assert_eq!(x, Vec::<T>::new())`. After switching toolchains run a full `cargo llvm-cov clean`
  (not `--workspace`): stale test binaries from the old rustc are otherwise merged into the
  report and show up as hundreds of missed lines. 1.100 also maps implicit `else`/`?` branches
  to lines more precisely, which exposed 4 real gaps (fixed).
- Actuator: a write not yet echoed (`Zone::awaiting_echo`, not persisted, cleared by any
  setpoint report) counts as the thermostat's current setpoint for `min_interval`; after that
  it is presumed lost and the report wins (so it is retried). Without this, leaving Active or
  shutting down right after a shed write saw the stale pre-write report equal to the base and
  skipped the restore, leaving the zone shed (flaky e2e test on CI).
- Local dev (PLAN.md §7): production keeps mosquitto (no embedded broker); dev runs mosquitto
  in a container and an in-process simulated house on an accelerated clock.
- Dev runtime (user decision): the justfile supports both Apple `container` (default on macOS)
  and Docker (default elsewhere; the dev machine is now also Linux), chosen by `os()` and
  overridable with `EB_RUNTIME`. The only differences are `container system start` and
  `delete` vs `rm`.
- S1: `energybrain_han::encode` is the exact inverse of `parse` (it reproduces the real fixtures
  byte for byte). To make that possible `parse` now returns every value in the lists (Q±,
  per-phase currents/voltages as `Phases::One`/`Three`, R±), with new units `Kvar`, `Kvarh`,
  `Ampere`, `Volt` in core. The HDLC `frame` builder moved from tests into `hdlc.rs`.
- S3: `energybrain-sim` crate (dev only, no new dependencies: SplitMix64 is hand-rolled instead
  of `rand`). `House` is pure discrete-event code like the engine; its tests feed every
  published message through energybrain's real `Translator` (dev-dependency on
  `energybrain-mqtt`) so the simulated wire format can't drift from what energybrain parses.
- The simulator is a **developer tool for watching behaviour, not a test harness** (user
  decision): no end-to-end test of simulator + energybrain; its tests exist for the coverage gate
  and to keep its wire format in step with energybrain's parser.
- S4: the sim driver reuses `energybrain_mqtt::transport` (new `Publisher::publish_bytes` for
  binary HAN frames). `initial_mode` is written to the fresh dev database (`PersistMode`) before
  energybrain starts, instead of publishing `mode/set`, which could race energybrain's subscribe.
  `config/dev.toml` and `config/sim.toml` are committed (no credentials; un-ignored in
  `.gitignore`); a sim test asserts `dev.toml` has the same zones, topics and tariff as
  `example.toml`.
- S5: the sim driver drops what the house publishes while disconnected (rumqttc only drains its
  bounded request queue while connected, so a full queue would block the loop and Ctrl-C) and
  republishes every thermostat's retained values on each connect. Dev broker: anonymous mosquitto
  without persistence, recreated by every `just dev`.
- *(Superseded by the web app, W7.)* History page (PLAN.md §8, replaces Grafana): `GET /` served a static page + vendored
  **uPlot 1.6.32** (MIT, `crates/http/assets/`, checksum-verified against jsdelivr and unpkg),
  embedded with `include_str!`. Not a Rust dependency; JS is outside the coverage gate, so it
  only draws: day/month bounds, hour limits, gaps, floors total, peaks, tier and the heatmap
  are computed in `energybrain-http::history` and snapshot-tested. To bump uPlot, replace the
  three files and the version check in `page.rs`.
- Store migration 2: `samples`/`zone_samples`, the first `PublishStatus` per minute (app clock
  time), pruned hourly after `store.sample_retention_days` (default 90). Sampling lives in
  `SqliteStore::apply`, not core. Hours, zone hours and events are still kept forever.
- *(Removed in W7.)* `/api/day` and `/api/month` were columnar (`{"unit", "values": [...]}` per series) with
  RFC 3339 timestamps. They read through `HistoryQuery` (one SQLite connection per request,
  like `/api/events`). `blocking()` is generic per handler, so each handler's panic path
  needs its own test.
- Architecture diagrams (user request): D2 sources in `docs/architecture/` — `system.d2` and
  `engine.d2` hand-written, `crates.d2` generated by `scripts/arch-crates.sh` from
  `cargo metadata`. SVGs are committed (deterministic output, shown on GitHub); PNGs go to
  `target/arch/` and are shown by `scripts/kitty-show.sh` (kitty graphics; Rex doesn't accept
  SVG, and d2 ≥ 0.9 rasterises PNG itself, so no rsvg/chafa). Layout engine is ELK. `d2` is a
  dev tool, not a Rust dependency. A test in the app crate checks every crate has a box in
  `system.d2`.
- EV charger (PLAN.md §9): the charger is the guard's first stage, controlled only through
  Easee's TTL'd dynamic current (`ChargerWrite { current, ttl }`; release = `max_current` for
  1 min; pause = 0 A, off by default). Power per amp is configured (230 V × phases), not
  learned. A dynamic current below the user's charger limit that isn't one of our last two
  writes and isn't 0 is the user's temporary limit → override (2 h, until unplugged, or until 48 is cleared or back at 47), never
  written over. The guard's car model: `draw = min(demand, current × V)`, where `demand` is the
  reported draw unless the car draws exactly what the limit allows (then the ceiling). Raises
  wait for `restore_stagger` like zone releases.
- E3: `reqwest` 0.13 (`default-features = false`, `rustls` + `json`) is the HTTPS client for
  Easee — the first TLS in the project. `rustls` uses aws-lc-rs (built by `cc`, no cmake) and
  the platform verifier (system CA store; distroless `cc` ships it). `.query()` needs an extra
  feature, so the observations URL is formatted by hand. The `energybrain-easee` tests run a
  fake Easee on `axum` (no mocking crate); its handlers count toward coverage, so every
  scripted failure is exercised.
- E4: `run(rt, shutdown)` boxes the shutdown future and calls a non-generic `serve`: a generic
  body is instantiated once per caller's future type, and llvm-cov's summary then counts each
  instance's lines separately, so a branch taken by only one test's instance shows as missed.
  The Easee `Link` is built in `main.rs` (creating the reqwest client is fallible, and main is
  outside the coverage gate) and passed in `Runtime::charger`.
- E5: the simulator serves a fake Easee (axum) on a free port; `main` overrides `[ev] api_url`
  from `config/dev.toml` with it and scales the link's timing to simulated time. HTTP
  requests reach the house through the driver's `select!` (request + oneshot reply), so
  `House` stays pure. `config/dev.toml` now has an `[ev]` section (dummy credentials), so the
  dev-config test compares topics field by field instead of `dev.topics == real.topics`.
- E6: store migration 3 adds the charger's sample columns to `samples` (no separate table: one
  charger, one row per minute). `ev_overridden IS NULL` means "no charger configured", so old
  samples and charger-less setups read back as `charger: None`. The stacked floors + EV
  series is computed in `energybrain-http::history`, like `floors`.
- Web app (PLAN.md §10, user decision): Leptos 0.8 SSR + hydration replaces the JS/uPlot
  page; no hand-written JS and no JS libraries; read-only (no control, no auth); phone-first.
  `energybrain-web` (components, server functions) is the **only crate outside the coverage
  gate**: business and presentation logic live in gated crates. `/api/day` and `/api/month`
  give way to server functions; `/api/state`, `/api/events`, `/healthz`, `/metrics` stay.
- W1: `energybrain-view` (pure, compiles to native and wasm32) holds the history views moved
  from `energybrain-http`; test data is `history::fixtures` behind `test-support`.
  `just check` runs `just wasm-check` (`cargo check --target wasm32-unknown-unknown`).
- W2: presentation types in `energybrain-view` (`status::StatusBar`, `day::DayPage`,
  `month::MonthPage`) are plain data (strings, `f64`, Unix seconds, own enums) with
  `Serialize + Deserialize`, so core needs no `Deserialize` and no core type crosses to the
  browser. Text is written on the server; the browser labels instants with
  `fmt::LocalClock` (the UTC offset at each hour start), so it needs no tz database. Event
  descriptions (`describe()` of `app.js`) moved to `day::event_row`.
- W3: `energybrain-web` (Leptos 0.8.23, `leptos_router`, `leptos_axum`, `wasm-bindgen`; no
  `leptos_meta`) with features `ssr`/`hydrate`; `energybrain_web::router` merges the Leptos
  routes, server functions (`/fn/...`) and `/pkg` with `energybrain_http::router`. The old page
  moved to `/legacy`. cargo-leptos **0.3.11** (release binary, checksum pinned in the
  Dockerfile) builds `target/site`; `ENERGYBRAIN_SITE_ROOT` (default `target/site`, `/site` in
  the image) tells the binary where it is. Workspace metadata sets `disable-erase-components`
  (otherwise dev bundles don't hydrate pages from plain-`cargo` servers) and
  `.cargo/config.toml` sets `LEPTOS_OUTPUT_NAME` (otherwise those servers ask for
  `*_bg.wasm`). Routes use `SsrMode::Async`. `[profile.dev] debug = "line-tables-only"` (user)
  and `CARGO_BUILD_JOBS=3` keep builds within the dev machine's 7 GB, which also runs the
  production stack. Verified in headless Chromium (`zenika/alpine-chrome`; the chromedp image
  never exits after `--dump-dom`).
- W4: `GET /api/stream` (SSE, `energybrain-http`) sends a `status` event with
  `StatusBar` JSON for every engine status; it ends when the status sender is dropped, which
  `finish` does before stopping HTTP, so graceful shutdown doesn't wait on open streams. Uses
  `futures-util` (already in the tree via axum) for `stream::unfold`. The header keeps the
  streamed value in a signal (`EventSource` via `web-sys`, hydrate only). Browser-only code
  runs through `energybrain_web::in_browser` / `cfg(all(feature = "hydrate", target_arch =
  "wasm32"))`: `--all-features` builds the server with `hydrate` too, and an effect created
  during server rendering panics (`spawn_local` outside a `LocalSet`).
- W5–W6: `energybrain-view::chart` (pure, tested) holds all chart geometry: scales, nice
  ticks (1/2/5 steps), DST-aware time ticks from the day's hour starts, line/step/area paths
  with gaps, shaded runs, bars, nearest sample. Plots are SVGs with a 1000×1000 view box
  stretched to their box; labels are HTML in percent. The day page zooms through
  `?date=…&hour=N` links (plain anchors, so they work before hydration too); the cursor is a
  page-wide signal shared by every minute chart, set by tapping. Pages refetch every minute
  while today/this month is shown (`pages::refresh_every_minute`). Server functions are named
  `load_*`: `#[server]` generates a struct named after the function, which clashed with the
  view types (`DayPage`).
- W7: cut-over. The old page (`crates/http/assets`, uPlot, `page.rs`, `/legacy`, `/assets/*`),
  `/api/day` and `/api/month` are gone. Loading a day or month for a page
  (`energybrain_http::day_page`/`month_page`: default today, date validation, blocking store
  read) stays in the gated http crate; the server functions only call them.
- Devices (PLAN.md §11, user decision 2026-11-28): one `[[device]]` list with a `kind` (one
  interface per kind) and a driver sub-table (`[device.easee]`, `[device.zwave_thermostat]`).
  Drivers implement exactly one kind's interface, never kind × driver code. One priority
  order across kinds, a device's steps are not interleaved with others', releases in reverse.
  Every device setting lives on the device (defaults allowed, documented per kind); old config
  format, HomeKit topics and status shape are broken deliberately (one user). One `easee`
  charger for now.
- D1 (PLAN.md §11): `DeviceId` replaces `ZoneId`, `Floor`/`FloorConfig` replace `Zone`/`ZoneConfig`,
  `enum Device { Floor, Charger }` / `enum DeviceConfig` in `core::device`, `EngineConfig::devices`
  in configuration order. `ZoneSettings` and `ActuatorConfig` merged into a per-floor
  `FloorSettings` (echo tolerance, override, heating threshold, learn rate, `min_shed_duration`,
  `settle`, deadband, `min_interval`); `GuardConfig` keeps only `release_margin` and
  `restore_stagger`. Shed permission is one generic `Input::SetShedAllowed { device }` /
  `Output::PersistShedAllowed { device }` for every kind (the charger-only variants are gone).
  `PersistedState::devices` holds one flat `PersistedDevice` per id (each kind uses its own
  fields). `Status::devices` is `{"id","name","priority","load":{"power","estimated"},"kind",…}`
  (serde-flattened, internally tagged `DeviceDetail`); `Status::floors()`/`chargers()` iterate
  one kind. `ChargerConfig::default()` is a charger called `car`, priority 0.
- D2: the guard is written once over `core::ladder::Lever` (enum dispatch into `floor.rs` /
  `charger.rs`: `drop_reason`, `credit`, `unseen`, `down`, `up`). Held devices are one
  `Vec<Shed { device, since, changed, hold: Hold::{Floor{load}, Charger{target, step}} }>`;
  a hold of the wrong kind for its device (can't happen) is let go as `NotSheddable`. Releases
  (and stale-meter releases) take the held device **last in priority order** (highest number,
  ties by id), not the most recently shed one: s06 now restores basement 20 s after the
  override's expiry re-sheds bathroom (priority 1). Pause counts are per device
  (`GuardState::pauses`). A step down only happens while excess remains; every device's
  `cover` still counts against the excess and towards "available".
- D3: config is one `[[device]]` list, an internally tagged serde enum on `kind` (`floor`,
  `ev_charger`); every variant struct is `deny_unknown_fields` and holds its one driver table
  as a required field (`zwave_thermostat`, `easee`), so a wrong pair or misplaced key is a parse
  error naming the key. `zwave_thermostat` takes full topics (`setpoint_topic` required,
  `power_topic`/`energy_topic` optional; the old `device` + `[thermostat]` suffixes are gone).
  `[guard]` keeps `release_margin_kwh` and `restore_stagger_minutes`. Validation keys read
  `device[i].key` / `device[i].<driver>.key`. A second `ev_charger` is rejected at
  `device[i].kind` (core itself has no limit). `TopicConfig::thermostats` replaces `zones`.
  The simulator publishes a floor's power/energy only if energybrain listens for them.
- D4: HomeKit topics are `<prefix>/device/<id>/shed` and `<prefix>/device/<id>/shed_allowed`
  (+ `/set`) for every sheddable device (`TopicConfig::sheddable`); the `zone/` and `ev/` topics
  are gone. `Sample::devices` (`DeviceSample { id, detail: SampleDetail }`) replaces
  `zones`/`charger`. Store migration 4: `zones` → `devices` (+ `charger_current/at/until`
  columns, replacing the `charger_write` setting), `zone_hourly_energy` → `device_hourly_energy`,
  `zone_samples` → `device_samples` (one table for every kind, `kind` column, `NULL` where a
  column doesn't apply), events' JSON `zone` → `device` via SQLite JSON functions and the indexed
  column renamed. The charger's id-less data (the `samples.ev_*` columns, copied to
  `legacy_charger_samples` and dropped; the `charger_write`/`charger_shed_allowed` settings;
  charger events) is adopted by `SqliteStore::adopt_charger(Some(id))`, which `main.rs` calls
  after opening; without a charger it waits. A second run finds nothing to move. Verified on a
  copy of the production database (14 967 samples, 2 062 charger samples, 820 events).
- D5: `monitor` kind (`core::monitor`, `DeviceConfig::Monitor`, `Input::MonitorPower/Energy`,
  `DeviceDetail::Monitor`, `SampleDetail::Monitor(Option<Kw>)`), driver `mqtt`
  (`[device.mqtt] power_topic` in W and/or `energy_topic` in kWh, at least one). Monitors have
  no `priority` (`DeviceStatus::priority` is `Option`), no HomeKit topics, never a lever.
  Hourly energy goes through the shared `energy::HourlyCounter` (floors use it too) into
  `device_hourly_energy`. The day view's breakdown: `monitors` (their power together) and
  `measured` (floors + monitors); the EV is stacked on `measured`.
- D6: the web app shows one device list. `StatusBar::devices` (`DeviceChip` with `kind`,
  `DeviceState::{Idle, Drawing, Shed, Overridden}` and a kind-worded `label`) replaces zone
  chips; the day page's `DayPage::devices` (`KindSamples::{Floor, EvCharger, Monitor}`) replaces
  `zones`/`ev`: every configured floor, and chargers and monitors on days they were sampled
  (one EV card per charger, a Monitors card). `Site::devices` carries each device's
  `DeviceKind`. Event rows name the device id (charger events too, no more "EV"). `/metrics`
  per-device labels are `device=` (names unchanged), plus `energybrain_device_load_kw{device,
  source="measured|estimated"}`. Simulator: `[[floor]] device = …` in `sim.toml`, control topic
  `sim/floor/<id>/setpoint/set`, `sim/state` floors carry `device`.
- House plan (PLAN.md §12, user decision 2026-11-28): a 2D floor plan on the front page, rooms
  tinted and icons coloured by device state. It's built from `house.toml`, which a Claude
  desktop-app skill writes from the user's drawings (no builder; fallback: an online planner +
  importer), and which is uploaded on `/house/edit`. That upload is the web app's **first
  write**, LAN-only and without auth. Control remains out of scope. The plan lives in the
  database; the repo only has the made-up `config/house.example.toml` (un-ignored in
  `.gitignore`). Device → room is `room`/`position` on the device in `energybrain.toml`,
  presentation only (`Config::placements`), not in the plan file.
- H1: new pure crate `energybrain-house` (format version 1, `parse`, `House::warnings`, geometry
  in `geometry.rs`), no new dependencies. Lengths are the core units `Metre`/`SquareMetre`;
  `Point { x, y }` is in metres, with y growing downwards like the drawing. Errors reject the
  file; warnings (area >10 % off `area_m2`, overlap, unknown room, position outside its room)
  don't. Overlap is a 5 cm grid over both rooms' common box: it counts a point that is more
  than 5 cm inside both outlines, so walls drawn twice don't count. An outline's closing
  point is dropped if it repeats the first. The config's `room`/`position` are plain fields on
  each `Raw*` device (serde `flatten` doesn't work with `deny_unknown_fields`).
- H2: the plan is drawn in the header's status block, between the tiles and the device list,
  on `/` only, so the streamed `StatusBar` colours it with no extra stream. Its geometry
  (`PlanView`, from `load_plan`) is fetched once; `room_state`/`device_state` map chips to
  colours. A storey is an SVG in cm view-box units inside a box with CSS `aspect-ratio`
  (not stretched like the charts); labels and icons are HTML in percent. Label point =
  `Polygon::label_point` (the deepest point of a 40 × 40 grid, ties go to the one nearest the
  centroid). Store migration 5 `house_plans(id, at, text)` keeps every upload as raw text;
  `energybrain::stored_house(store.latest_plan())` parses the latest at startup (a plan that
  doesn't parse is logged and ignored) into `Runtime::house` → `AppState::house` (a `watch`).
  The sim saves `config/house.example.toml` into the fresh dev database. The plan's components
  return `AnyView`: otherwise the header's view type overflows the compiler's query depth in
  the wasm build, which `cargo check` (`just wasm-check`) doesn't catch, only `just site`.
- H3: `/house/edit` (linked under the plan on `/`, or "Add a house plan" without one). The
  browser reads the chosen file with `FileReader` (web-sys features, no new crates) into a
  textarea, so pasting also works. Check and Save are server functions (`check_plan`,
  `save_plan`) called with `spawn_local` from event handlers, which never run on the server.
  The logic is in gated crates: `energybrain_view::house::{check_plan, plan_editor}` (errors,
  warnings, devices placed or without a room, preview; plans over 256 KB refused) and
  `energybrain_http::{plan_editor, check_plan_text, save_plan}`. `AppState::house` is an
  `Arc<watch::Sender>`: a save replaces the plan for every new page load, and the editor
  bumps the `PlanVersion` context so the header refetches it. `AppState::plans`
  (`PlanStore { latest, save }`, `energybrain::sqlite_plans`) opens a connection per call,
  like `/api/events`. Saving is open to the LAN, with no auth (user decision).
- H4: the house-plan skill lives in `skills/house-plan/` (`SKILL.md`, `reference/format.md`,
  `scripts/check_plan.py`); `just skill` zips it to `target/skill/house-plan.zip`, copying in
  `config/house.example.toml`. The checker is standard-library Python (`tomllib`) and repeats
  the `energybrain-house` rules and messages: change both together. It writes an SVG preview,
  plus a PNG when matplotlib is there (the Claude app's sandbox). Python is outside the gate.
  A test in `energybrain-house` parses the format reference's example. User docs:
  `docs/house-plan.md`.
- H5 (stacked view, PLAN.md §12, user decision 2026-11-30): `house.toml` is **not versioned**
  (no backwards compatibility needed: the `version` key is gone and now an unknown key). All
  storeys share one origin and are listed bottom to top; top-level `view` (`ne`/`nw`/`se`/`sw`,
  default `se`, `House::view`) and `default = true` on at most one storey
  (`House::default_storey`, else 0). The skill's checker preview draws every storey in one
  frame with the storey below dashed, to check alignment.
- H6–H7: `energybrain-view::stack` holds the projection (`Camera`: yaw per `View`, 30° tilt,
  perspective at 3.1 × size; `Fit` to a 1000-unit-wide view box; `room_around` for label
  room). `PlanView` is one view box for the whole stack (`StoreyView { slab, rooms, walls,
  pins }`, bottom to top, `default_storey`); walls are deduplicated by corner (whole cm) and
  sorted far to near. `RoomView::name_from` is the narrowest plan width (`NAME_WIDTHS`) at
  which the name fits; the page hides names with `@container` queries on `.plan-stack`. The
  selected storey is a `StoreyChoice` signal owned by the header, because the plan is
  rebuilt with every streamed status. Room fills are opaque (shed too: `color-mix`) so the
  slab edges under them don't show through. A storey's slab is one SVG path, so every face is
  wound clockwise (`nonzero` fill: overlapping faces of opposite winding left holes); ghost
  storeys fade as a group (`.storey.ghost { opacity }`), not per shape, or the slab shows
  through the rooms as a second outline.
- The selected storey stays in the middle of the plan box (user request): `StoreyView::middle`
  (percent of the view box) drives a `translateY` on `.plan-shift` (SVG + labels), animated
  0.15 s ease-in-out, `will-change: transform` (none with `prefers-reduced-motion`). The box keeps the whole stack's size, clips
  what slides out and fades its top and bottom edges with a mask. Checked by driving headless Chromium over CDP
  (a stdlib-Python websocket client; no node on the dev machine).
- Redesign (PLAN.md §13, user decision 2026-12-05): warm, **light-only** look (dark mode
  dropped on purpose), frosted cards, amber accent; pages Dashboard `/`, Devices `/devices` +
  `/devices/<id>`, Energy `/energy` + `/energy/month`, Events `/events` (`/month` is gone).
  The old header is replaced by a top bar (pills on wide screens, bottom tab bar on phones)
  and a live pill; the status is one app-wide `Live` context. **Outfit** (SIL OFL, variable
  woff2, Latin subset, fontsource 5.3.0, identical from jsdelivr and unpkg) is vendored in
  `crates/web/public/fonts/` and copied into the site by cargo-leptos `assets-dir`; not a Rust
  dependency. Headless Chromium screenshots of pages with the SSE stream open never finish
  with `--virtual-time-budget`: use `--timeout=6000`.
- PWA (PLAN.md §14, user decision 2026-12-05): static `manifest.webmanifest` + iOS head tags,
  no service worker (it would be the first hand-written JS). The phone uses HTTPS through a
  LAN/VPN-only reverse proxy. Status bar `default`, not `black-translucent`: the latter's
  white text is unreadable on the light theme. The icon PNGs are rendered from
  `crates/web/public/icon.svg` by `just icons` (headless Chromium) and committed. The SSE
  stream closes while the page is hidden and reopens on `visibilitychange`; pages refetch
  through `Live::resumed`.
- Shedding is a decision (PLAN.md §15, user decision 2026-12-08): the guard sheds almost every
  hour in Active mode, so shedding alone never warns. The headline's tone follows the hour's
  outcome (`Warn` only when projected over the limit); the guard tile and shed callouts are
  `Normal` (`Callout::shed` draws them in the shed colour, without the pulse); shed is a dusty
  violet (`--shed-ink`), not `--warn`; floors read "Shed to … · normally …"; the charger keeps
  "Limited to 10 A"/"Paused".
- Shed time (C2): `SqliteStore::shed_minutes` counts per floor and UTC hour the sampled minutes
  and those shed **in Active mode** (observe mode's would-be sheds denied nothing), so it reaches
  back as far as the samples are kept. `energybrain-view::shed` buckets them by local day: last
  7 days on `/devices`, 14 days on a floor's page (`Detail::Shed`, `load_shed_time`). A
  `map_err` closure that can never run counts as an uncovered line: use a function path
  (`String::from`, hence `From<RangeError> for String`).
- Chargers record hourly energy (C3) from the session energy (`energy::SessionCounter`): a drop
  is a new session from 0, energy across an hour boundary is split by time.
- Hours within target (C4): the yardstick is the target tier's bound (5 kWh), not the guard's
  relaxed limit. `MonthView::over` splits the energy of the hours over it into floors, each
  charger, each monitor and "Not measured" (meter minus devices, never below 0), so
  `Detail::Hours` now also reads `device_hours`. The dashboard's month card loads the month
  page for its "305 of 312 hours within 5 kWh" line.
- MCP server (PLAN.md §16, user decision 2026-12-10): `energybrain-mcp` serves read-only tools
  at `/mcp` with **`rmcp` 3.13** (`default-features = false`; `server`, `macros`,
  `transport-streamable-http-server`), the official Rust MCP SDK: hand-rolling JSON-RPC would
  mean tracking the protocol's versions ourselves. Stateless, JSON responses. Tests run rmcp's own
  client (dev-dependency, `client` + `transport-streamable-http-client-reqwest`) against the
  router on a free port, so they don't hard-code protocol details. `[http] mcp_allowed_hosts`
  feeds rmcp's DNS-rebinding `Host` check (empty = any). Tables for the LLM are CSV with the
  unit in the column name, not the API's `{value, unit}`; `status` returns `/api/state`'s JSON.
  `core::io::fixtures::status()` is a shared test `Status`.
- MCP L3: `events` filters in SQL (`SqliteStore::events_matching`, kinds passed as one
  `,a,b,` string matched with `instr`), through `Detail::Events(EventFilter)` (so `Detail` is
  no longer `Copy`), so a 1000-event cap can't hide a filtered device's events. Category →
  stored kinds lives in `EventCategory::stored_kinds`, tested against `EventCategory::of`.
