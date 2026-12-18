# energybrain-view

Pure presentation for the web app: no I/O, no clock, no async. It compiles both to native
(the server) and to `wasm32-unknown-unknown` (the browser), so both sides use the same types
and functions, and they are tested here under the coverage gate. Anything that decides
*what* the web app shows lives here; [`energybrain-web`](../web/README.md) only turns it
into markup.

`just check` runs `cargo check --target wasm32-unknown-unknown -p energybrain-view`, so a
dependency or API that doesn't build for the browser fails the gate.

## Modules

| Module | What |
|---|---|
| `history` | The day and month views, computed from what the store returns (`History`): local day and month bounds (23- and 25-hour DST days), each hour's limit, gaps in the sample log, the heaters' and monitors' power together, the EV stacked on top, day peaks, top days, tier, hours over the target and what used them. `HistoryQuery`, `Detail` and `Site` (what the views need to know about the installation) are defined here too. |
| `status` | `StatusBar`: what the latest `Status` looks like on the page. It is rebuilt for every status and streamed over `/api/stream`; `DeviceChip` gives each device a state (`Idle`, `Drawing`, `Shed`, `Overridden`) and a label worded for its kind. |
| `dashboard` | The headline sentence, the month card ("305 of 312 hours within 5 kWh", and once the target tier is lost, a note on the raised limit) and the callouts for devices in an exceptional state. These ride on the `StatusBar`. |
| `day`, `month`, `device`, `events` | The page types for `/energy`, `/energy/month`, `/devices/<id>` and `/events`, with every label and description already written (`day::event_row` describes an event). `events` filters by `EventCategory` and device; `EventCategory::stored_kinds` maps a category to the stored event kinds. |
| `shed` | Shed time per heater and local day (last 7 days on `/devices`, 14 on the device's page), counted from samples in Active mode only |
| `house`, `stack` | The house plan: `PlanView` geometry, the projection of the stacked storeys (`Camera`, `Fit`), the state colours for rooms and pins, and the plan editor's checks (plans over 256 KB are refused) |
| `chart` | Chart geometry: scales, ticks, paths, bands and bars |
| `fmt` | Numbers with units, and local times and dates |

## Rules

- **Plain data across the wire.** Page types hold strings, `f64`, Unix seconds and the
  crate's own enums, with `Serialize + Deserialize`. No core type crosses to the browser,
  so core needs no `Deserialize`.
- **Text is written on the server.** The browser has no time zone database. The server
  sends a `fmt::LocalClock` (the UTC offset at each hour start of the page's range), which
  lets the browser label any instant in that range while DST stays decided on the server.
- **Charts are SVGs with a `0 0 1000 1000` view box,** stretched to their box
  (`preserveAspectRatio="none"`, non-scaling strokes). Axis labels are HTML positioned in
  percent, so text never stretches. Ticks use 1/2/5 steps; time ticks come from the day's
  hour starts, so DST days are right. Paths break at gaps.
- **Shedding is a normal decision, not a warning.** The headline's tone follows the hour's
  outcome: `Warn` only when the hour is projected over the limit, and `Alert` when it is over,
  unreachable or the meter is stale. Shed devices and shed or release events are neutral.
  Heaters read "Shed to … · normally …"; the charger reads "Limited to 10 A" or
  "Paused".
- **Hours within target** use the target tier's bound (e.g. 5 kWh) as the yardstick, not the
  guard's relaxed limit. The energy of hours over it is split into heaters, each charger,
  each monitor and "Not measured" (the meter minus the devices, never below 0).
- **The house plan's projection.** Each `View` (`ne`/`nw`/`se`/`sw`) sets the yaw, with a
  30° tilt and perspective at 3.1 × the plan's size, fitted to a 1000-unit-wide view box.
  - Walls are deduplicated by corner (whole cm) and drawn far to near.
  - A storey's slab is one SVG path with every face wound clockwise, because `nonzero` fill
    leaves holes where faces of opposite winding overlap.
  - Room label points are `Polygon::label_point`, and `RoomView::name_from` is the narrowest
    plan width at which the name fits.
  - `StoreyView::middle` keeps the selected storey in the middle of the box.

Test data for crates built on this one is `history::fixtures`, behind the `test-support`
feature.
