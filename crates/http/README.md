# energybrain-http

The `axum` routes that aren't the web app, plus the store-backed loaders the web app's
server functions call. [`energybrain-web`](../web/README.md) merges its pages onto this
router, and the app adds [`energybrain-mcp`](../mcp/README.md)'s `/mcp`. Everything is on
one port (`http.listen`), on the LAN, without authentication.

## Endpoints

| Endpoint | What |
|---|---|
| `GET /healthz` | `200 {"status":"ok"}`, or `503 {"status":"unhealthy","reasons":[…]}` |
| `GET /api/state` | The latest `Status` as JSON (`503` before the engine's first status) |
| `GET /api/events?since=<RFC 3339>&limit=<n>` | Stored events, newest first; `limit` defaults to 100, at most 1000 |
| `GET /api/stream` | Server-sent events: one `status` event per engine status, carrying the web app's `StatusBar` JSON |
| `GET /metrics` | Prometheus text format |

## JSON

`/api/state` and the MQTT topic `energybrain/status` publish the same `Status` JSON. Each
stored event in `/api/events` uses that serialization too. The shape is pinned by the
snapshots in
[`crates/core/src/snapshots/`](../core/src/snapshots/) (`…io__tests__status_json.snap`,
`…io__tests__event_json.snap`).

- **Quantities** carry their unit: `"used": {"value": 1.5, "unit": "kWh"}`. The units are
  `kW`, `kWh`, `°C`, `K` (a temperature difference), `kr`, `kvar`, `kvarh`, `A`, `V`, `m`
  and `m²`; `jq '.used.value'` gives the bare number.
- **Field names don't repeat the unit:** `heating_power`, `energy` and `setpoint`, not
  `heating_kw`, `kwh` and `value`.
- **Timestamps** are RFC 3339 UTC.
- **Devices** are one list, `devices`, in configuration order:
  `{"id", "name", "priority", "load": {"power", "estimated"}, "kind", …}`. The kind's own
  fields are flattened in; a monitor's `priority` is `null`.

## `/healthz`

Unhealthy when any of these holds (each adds a reason):

- the engine hasn't published a status yet;
- the last status is older than 30 s (or three ticks, if that's longer): the engine loop
  has stalled;
- the meter is stale or has sent nothing yet;
- MQTT is disconnected.

## `/metrics`

The text is written by hand from the latest `Status` plus write counters (`Metrics`). The
`metrics` crate would need a process-global recorder, which is awkward to test.

| Metric | Labels |
|---|---|
| `energybrain_mqtt_connected` | |
| `energybrain_hour_used_kwh`, `_hour_projected_kwh`, `_hour_limit_kwh` (effective) | |
| `energybrain_meter_power_kw`, `_meter_last_seen_seconds` | |
| `energybrain_month_top_kwh` | `rank` = 1–3 |
| `energybrain_month_avg_top3_kwh`, `energybrain_tier` | |
| `energybrain_mode` | `mode` = `off` \| `observe` \| `active` |
| `energybrain_zone_setpoint_celsius` | `device`, `kind` = `base` \| `decision` \| `reported` |
| `energybrain_zone_shed`, `_zone_writes_total`, `_zone_would_write_total` | `device` (floors) |
| `energybrain_device_load_kw` | `device`, `source` = `measured` \| `estimated` |
| `energybrain_ev_available`, `_ev_power_kw`, `_ev_offered_amps`, `_ev_limit_amps` | (the first charger) |
| `energybrain_ev_writes_total`, `_ev_would_write_total` | |

Values are only present when known. For example, `_ev_limit_amps` appears only while the
charger is limited (0 = paused).

## Loaders for the web app

`day_page`, `month_page`, `device_page`, `events_page` and `shed_time` read the store and
build the `energybrain-view` page types. They set defaults (today, this month), validate
dates and run the blocking store reads. `plan_editor`, `check_plan_text` and `save_plan`
serve the house-plan editor. Saving a plan replaces `AppState::house` (a `watch`), so the
next page load draws the new plan.

These loaders live here rather than in the web crate so they stay under the coverage gate.
The web crate's server functions only call them.

## How it's built

- **Store reads** (`AppState::events`, `history`, `plans`) are closures that open their own
  SQLite connection for each call and run on a blocking thread.
- **The SSE stream** ends when the engine's status sender is dropped. The app drops it
  before stopping HTTP, so a graceful shutdown doesn't wait for open streams.
- **Tests** call the router with `tower::ServiceExt::oneshot`, without a socket.
  `fixtures` (behind `test-support`) gives the crates built on this one an `AppState`.
