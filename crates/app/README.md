# energybrain (the service)

The binary that wires the pure engine to the outside world: MQTT, the Easee link, SQLite and
HTTP (the API, the web app and MCP).

- **`lib.rs`** holds the runtime, under the coverage gate.
- **`main.rs`** is process plumbing only and is excluded from coverage, so it must stay
  free of branches worth testing. It:
  - reads the environment and sets up logging;
  - loads the config and opens the store, adopting the old charger data when exactly one
    charger is configured ([store](../store/README.md));
  - builds the Easee `Link` (creating its HTTP client can fail);
  - binds the listener, installs the SIGTERM/Ctrl-C handler and calls `run`.

| Variable | Effect |
|---|---|
| `ENERGYBRAIN_CONFIG` | Config file, if no path is given as the first argument. One of the two is required |
| `ENERGYBRAIN_SITE_ROOT` | The web app's built site (default `target/site`; `/site` in the image) |
| `ENERGYBRAIN_LOG_FORMAT=json` | JSON logs (the image's default) |
| `RUST_LOG` | Log filter (default `info`) |
| `ENERGYBRAIN_MQTT_*`, `ENERGYBRAIN_EASEE_*` | Credentials ([config](../config/README.md)) |

## `run`

`run(runtime, shutdown)` owns the `Engine`. A `select!` loop takes in:

- a **tick** every 10 s → `Input::Tick` (missed ticks are delayed, not burst);
- **MQTT events** from a forwarding task, which keeps the `select!` cancel-safe. The
  translator decodes messages into inputs; a connect republishes every retained topic, and
  the connection state feeds `/healthz`;
- **charger readings** from the Easee link's task, for a charger on the Easee driver (a
  mapped charger's readings come over MQTT like any device's);
- **shutdown**.

Every `Output` batch fans out:

- writes go to MQTT, except a `WriteCharger` for the charger on the Easee driver, which goes
  to the Easee link;
- `Persist*` outputs go to the store, which runs on its own thread fed by a channel;
- `PublishStatus` goes to the HTTP `watch`, the SSE stream and retained MQTT;
- events and writes go to the log.

The MQTT link is created here from the translator's subscriptions. The HTTP server serves
`energybrain-web`'s router (which includes `energybrain-http`'s) merged with
`energybrain-mcp`'s `/mcp`.

Store-backed reads for HTTP (`sqlite_events`, `sqlite_history`, `sqlite_plans`) open their
own SQLite connection per call. `stored_house` parses the latest stored plan at startup. A
plan that doesn't parse is logged and ignored, so the front page shows no plan.

`run` takes the shutdown future boxed and hands it to a non-generic `serve`. A generic body
would be instantiated once per caller's future type, and llvm-cov counts each instance's lines
separately, so a branch only one test takes would show as missed.

## Graceful stop

On SIGTERM or Ctrl-C:

1. **Restore.** `Engine::shutdown` restores every shed device in `Active` mode, without
   changing the persisted mode. If a heat pump command's repeat is pending
   (`Engine::pending_repeat`), the service sleeps until it is due and sends
   `Engine::final_repeat`: the compose file's `stop_grace_period` allows for that.
2. **Easee.** The link's write channel is closed so the queued release is sent; the link gets
   up to 10 s.
3. **MQTT.** The client disconnects and the event loop is given up to 2 s to flush.
4. **The rest.** The store thread finishes its queue. HTTP stops: the status sender is dropped
   first, so open SSE streams end instead of holding the shutdown.

## Tests

`src/tests.rs` covers the failure paths, plus an end-to-end run against:

- an embedded `rumqttd` broker;
- a temporary SQLite file;
- the real HTTP listener;
- a fake Easee;
- a charger mapped to MQTT topics, limited, made unavailable by its availability topic and
  released on shutdown;
- a heat pump on a short `repeat_after_secs`, so the shutdown repeat is seen.
