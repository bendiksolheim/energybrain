# energybrain-sim

A simulated house for development. It plays a Kaifa meter behind a Tibber Pulse, a Heatit
Z-TRM3 per floor, background load, a heat pump, appliances and an EV on an Easee charger.
The `energybrain-sim` binary runs it in one process with energybrain on an accelerated
clock. How to use it (`just dev`, `just sim …`, what to try) is in
[docs/dev.md](../../docs/dev.md); every setting is documented in
[`config/sim.toml`](../../config/sim.toml).

**It is a tool for watching behaviour, not a test harness.** Whether the guard is right is
tested by the scenarios in [`energybrain-core`](../core/README.md). There is no end-to-end
test of simulator plus energybrain; the simulator's own tests exist for the coverage gate and
to keep its wire format in step with what energybrain parses.

## Structure

The simulator uses the same functional-core pattern as energybrain:

- **`House`** (`house.rs`, `floor.rs`, `loads.rs`) is a pure discrete-event simulation.
  `House::step(until)` runs it to a simulated instant and returns what each device
  published, each message at its own moment. Physics is integrated piecewise between those
  moments. Time only comes in as an argument.
- **`driver.rs`** is the async shell. It uses energybrain's own MQTT transport
  (`Publisher::publish_bytes` for the binary HAN frames), the fake Easee's requests, and a
  real-time interval that steps the house to the shared clock's `now`.
- **`easee.rs`** is a fake Easee cloud (`axum`) on a free port, backed by the simulated
  charger. Each request reaches the house through the driver's `select!` (request plus
  oneshot reply), so `House` stays pure. `main` points the `car` device's `api_url` at it and
  scales the link's poll and backoff to simulated time.
- **`config.rs`** reads `sim.toml` and checks it against the energybrain configuration, so
  the simulated thermostats always publish where energybrain listens. A floor's power and
  energy are only published if energybrain listens for them.
- **`rng.rs`** is a seeded SplitMix64, so runs are reproducible without depending on `rand`.

## Rules

- **The wire format is energybrain's own.** Meter frames are built with
  `energybrain_han::encode`, and the tests feed every published message through energybrain's
  real `Translator` (a dev-dependency on `energybrain-mqtt`). The Easee JSON goes through
  `energybrain_easee::api`.
- **`config/dev.toml` matches `config/example.toml`.** A test checks that it has the same
  devices, topics and tariff (field by field, since `dev.toml` carries dummy Easee
  credentials and the fake's URL).
- **Every run starts fresh.** The dev database is deleted. `initial_mode` is written into the
  new database (`PersistMode`) before energybrain starts; publishing `mode/set` instead could
  race energybrain's subscribe. The house plan `config/house.example.toml` is saved into it
  too.
- **Messages published while disconnected are dropped.** rumqttc only drains its bounded
  queue while connected, so a full queue would block the loop and Ctrl-C. On every connect,
  each thermostat's retained values are published again.
- **Controls** are the `sim/<control>/set` topics (`just sim <control> <value>`), e.g.
  `sim/floor/<id>/setpoint/set`. `sim/state` publishes power by load, temperatures and
  setpoints, in the same `{value, unit}` JSON as the API.
