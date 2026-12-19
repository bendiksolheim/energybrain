# energybrain-core

The pure decision core: units, time, tariff, energy accounting, monthly peaks, devices, the
peak guard and the engine that ties them together. Every adapter crate depends on it; it
depends on no other energybrain crate.

## Rules

- **No async, no I/O, no system clock.** Time comes in with every [`Input`](src/io.rs) and
  as an argument to `Engine::new` and `Engine::shutdown`. `Clock` is a trait here; the
  real `SystemClock` lives in the app crate, `SimClock` is behind the `test-support` feature.
  `clippy.toml` disallows `Timestamp::now`, `Zoned::now` and `SystemTime::now` in the whole
  workspace.
- **Units are newtypes** (`units.rs`: `Kw`, `Kwh`, `Celsius`, `CelsiusDelta`, `Kr`, `Ampere`,
  `Volt`, `Kvar`, `Kvarh`, `Metre`, `SquareMetre`). Only physically meaningful arithmetic
  is implemented (`Kw × duration → Kwh`, `Ampere × Volt → Kw`, no `Kw + Kwh`). Adapters
  reject non-finite numbers before constructing them.
- **Time:** stored instants are UTC; hours are keyed by their UTC start (`HourStart`).
  `LocalCalendar` (configured zone, `Europe/Oslo` by default) is used only to bucket hours
  into local days and months, which the tariff's top-3-days rule needs. It assumes
  whole-hour UTC offsets. DST days (23 and 25 hours) are tested explicitly.
- **Exhaustive matching:** no `_ =>` arms on `Input`, `Output`, `ProposalKind` or `Device`,
  so a new variant is a compile error wherever it must be handled.
- **Serde:** status and event types derive `Serialize` only. Their JSON is what MQTT
  `energybrain/status`, `GET /api/state` and the stored event log share, pinned by the
  snapshots in `src/snapshots/`. Quantities serialize as `{"value": 5.3, "unit": "kWh"}`
  (the unit is the same string `Display` uses) and timestamps as RFC 3339 UTC.

## The engine

`Engine::new(config, persisted, now)` builds the state; `Engine::handle(input) -> Vec<Output>`
is the only way in. The engine is the single owner of all state: no locks, no interior
mutability.

| `Input` | Effect |
|---|---|
| `MeterPower`, `MeterCumulative` | Meter state; a settled hour emits `PersistHour` |
| `HeaterSetpoint`, `HeaterPower`, `HeaterEnergy` | A heater's reported setpoint (echo, new base or override), learned heating power, hourly energy |
| `HeaterRemote` | A write-only heater's own remote, when its `remote` property sees it: a new base, or an override while shed |
| `MonitorPower`, `MonitorEnergy` | A monitor's power and hourly energy |
| `Charger` | A charger reading: state, session energy per hour, detection of the user's own temporary limit |
| `ChargerAvailability` | A charger's availability topic (a bridge's Last Will): unavailable at once while offline |
| `SetMode`, `SetShedAllowed` | Mode and per-device shed permission (persisted) |
| `Tick` | Evaluate (below) |

Only `Tick` (every 10 s from the app) decides anything:

1. Settle the finished hour (`Meter::advance`) and roll the month's peak ledger.
2. Expire overrides.
3. Compute the hour limit (`peaks::hour_limit`) and let the guard update its shed set.
4. Decide every heater's setpoint (policies → arbiter) and the chargers' targets.
5. Actuate: write, or in `Observe` record a would-write.
6. Publish the `Status`.

`Output`s are writes (`WriteSetpoint`, `WriteCharger`), would-writes for
observe mode,
`Persist*` for the store, `PersistEvent` for the event log, and `PublishStatus`.

## Modes

`Off` (guard disabled), `Observe` (everything computed, nothing written, would-writes
reported) and `Active`. The first start is `Observe`; the mode is persisted after that.

Nothing is written outside `Active`, with one exception: leaving `Active` first restores every
device we changed, as the last act of `Active`, then switches. `Engine::shutdown` (SIGTERM)
does the same without changing the persisted mode, so the guard picks up again after a
restart. A write-only heater's restore is then sent once more, as every command to it is
(see below): `Engine::pending_repeat` says when, and the app waits for it on shutdown and sends
`Engine::final_repeat`.

## Devices

`device.rs`: one list, `enum Device { Heater, Charger, Monitor }`, keyed by `DeviceId`, in
configuration order. A **kind** is what a device is and which lever it offers. How it is
reached (its MQTT mapping) belongs to the adapters: core only sees the kind's typed inputs and
outputs.

| Kind | Module | Lever | Load estimate |
|---|---|---|---|
| heater | `heater.rs` | setpoint, lowered by `shed_delta` (never below `min_setpoint`, if set, nor above the base); never switched off | metered: last power report, else learned heating power, else `nominal_kw`; unmetered: `nominal_kw` while its base is known |
| ev_charger | `charger.rs` | a current limit that holds until a set time, amp by amp down to `min_current`, then a pause if allowed | `min(demand, current × V)`, V = 230 V × phases |
| monitor | `monitor.rs` | none: read only, never shed | its power reports |

**Heaters** are anything whose heating setpoint is written: floor-heating thermostats, a heat
pump. They differ only in what they let us see, along two independent axes
(`HeaterConfig::access` and `metered`), and `heater.rs` documents the consequences:

- **Read back** (the setpoint has a `get`):
  - **The base** is the user's own setpoint, learned from reports that aren't echoes of our
    writes. A report within `echo_tolerance` of our last write is an echo, however late it
    arrives, until a different value is reported. The base is persisted, so a restart in
    the middle of a shed never adopts the shed value as the base.
  - **A write not yet echoed** (`awaiting_echo`) counts as the heater's setpoint for
    `min_interval`. After that it is presumed lost and the report wins, so the write is
    retried.
  - **The user raises a shed heater above its cap** → an override: it is left alone for
    `override_minutes`, and the value stays its base when the override expires. A change
    at or below the cap just becomes the new base.
- **Write-only** (the setpoint has only a `set`, like the IR-controlled heat pump): the base
  is `base_setpoint`, or what its remote was last seen setting.
  - **Repeats instead of acknowledgements.** Nothing comes back, so each command is sent
    twice, and a held setback is resent: a unit that missed the shed gets it within
    `resend_minutes`. Nothing is resent in normal state, so the user's own remote is never
    fought.
  - **A remote seen raising it while shed** is an override, as above. A remote seen
    switching it off or out of heating leaves it unknown, so it is not shed.
- **Metered** (a `power` property): only a heater drawing power is offered for shedding.
  **Heating power** is learned as an exponential moving average of power reports above
  `heating_threshold_kw`, and persisted. Power reports are last-known values (Z-Wave reports
  on change), not freshness-gated.
- **Unmetered: assumed compliance, checked by the meter.** A shed is credited `nominal_kw`
  for `settle`. If the heater missed the command or saves less, the meter shows it after
  that, and the guard sheds the next device.
- **Never off.** A setback keeps the heater heating at a lower output. Switching a heat pump
  off would save more, and is left out until it's wanted ([ROADMAP](../../ROADMAP.md)).

**Chargers**
- **A reading is one whole snapshot** (`ChargerReading`): the state, power, session energy,
  the volatile `limit` in force, the user's persistent `ceiling`, the current `offered` and
  whether a write is `reachable`. Taking it whole means override detection never sees a
  charger half-way through a change. Readings may be tens of seconds old (a cloud poll);
  the HAN meter stays the truth for the projection, and a reading only tells the guard what
  the car draws and is offered.
- **The state is the kind's, not a product's:** `offline`, `no_car`, `connected` (a car is
  plugged in but not charging) or `charging`. Each product's states are mapped onto these
  outside core.
- **Available** means a fresh reading, a reachable charger that isn't offline, and no
  availability topic saying it is offline. An unavailable charger is let go and never
  written.
- **Hourly energy** comes from the session energy (`energy::SessionCounter`): a drop starts
  a new session counted from 0, and energy across an hour boundary is split by time. A
  charger that doesn't report session energy has no hourly energy.
- **Every write holds until an absolute time** (`ChargerWrite::until`, `ttl_minutes` ahead)
  and is refreshed while it applies, so a stopped energybrain hands the charger back to its
  own settings, and a write delayed on its way never outlives its intent. To release, we
  write `max_current` until a minute ahead: we can't delete a limit, and the lowest limit
  wins.
- **The user's temporary limit is an override.** A `limit` below the `ceiling` that isn't
  one of our last two writes and isn't 0 was set by the user. The guard leaves the charger
  alone until it is cleared or back at the ceiling, the car is unplugged, or
  `override_minutes` pass. Overrides are worked out here, never by an adapter or bridge.

## The peak guard

`peaks.rs`
- **The capacity tier** is set by the average of the month's three highest *daily maximum*
  hours (local days).
- **The aim** is the target tier's upper bound until the target is lost. The *floor average*
  is the sum of the month's top three days divided by three, with a missing day counting
  as 0. It is the lowest average the month can still end with. Once it reaches the target
  bound, shedding below that bound saves nothing. The aim is then the upper bound of the
  tier the floor average is in: the cheapest tier still in reach, never below the target.
  The open-ended top band has no bound, and uses twice its lower bound.
- **The hour limit** is the aim, raised to today's highest completed hour if that is higher
  (only each day's maximum counts, so that is free), minus the safety margin.
  `LimitBasis` says which one set it (`tier_bound`, `tier_lost`, `today_already_higher`).
- **The aim is a band's bound** and doesn't work out how much room the top days leave
  below it, so days held under it can still lose that tier too. There's no month-end
  relaxation. History starts on the deploy day, so no earlier peaks are seeded.

`energy.rs`
- **Hour energy.** When an hour ends, the power integral gives an `Estimated` value. Register
  readings at both of its boundaries replace that with a `Measured` value, or `Interpolated`
  if a boundary reading was late. Consumers upsert by hour.
- **The projection** is the energy used so far plus a moving average of power over the rest
  of the hour.
- **Stale meter.** No power reading for `stale_after` makes the meter stale.

`guard.rs` and `ladder.rs`. The guard is written once over `ladder::Lever`, the same few
questions every sheddable kind answers: may it be held, what is its credit, what would going
down save, may it step now, what would stepping up add. The rules behind each answer live in
`heater.rs` and `charger.rs`. Each evaluation:

1. **Let go** of devices that may no longer be shed: shedding switched off, an override, car
   unplugged, charger unreachable, guard off.
2. **Stale meter:** shed nothing new; let go of held devices one per `restore_stagger`.
3. **Credit:** reduce the projection by what the meter can't show yet. A held device still
   drawing (always, in observe mode) is credited its whole saving since the shed. One that
   really switched off, or an unmetered heater that was set back, is credited for `settle` while
   the moving average catches up. Savings of devices released while still drawing are
   **banked** for the rest of the hour. Without credit the guard would keep shedding, and in
   observe mode shed everything.
4. **Over the limit:** step devices down in **one priority order** across kinds (lower
   number first, ties by id; a fairness group, below, takes one place in it). Each device goes all the way down its own ladder before the
   next is touched. If every device's bottom can't cover the excess, all are held and
   `limit_unreachable` is reported.
5. **Under the limit:** the held device **last** in the order steps up when its own rules
   allow it (a heater's `min_shed_minutes`; a charger's change interval and
   minimum pause) and the projection with its load back stays under `limit −
   release_margin`. At most one step happens per `restore_stagger`, and a partly shed
   device is fully restored before anything earlier comes back.

Hour rollover forces no release: the budget resets and the same rules decide.

**Fairness groups.** With one strict order, the first heater is shed whenever anything is,
and it also draws most after a release, so it is the likeliest to be shed again; the rooms
drift apart. Heaters given one `fair_group` take turns instead:

- **Shed debt.** The guard keeps how much it has held each heater lately: a minute at its
  shed cap adds one, and half of the total fades per `debt_half_life`
  (`shed_debt_half_life_hours`), so a morning's shedding still counts in the evening. Each
  evaluation brings it up to date over the time since the last one, exactly, so it doesn't
  depend on the tick interval. It is in each heater's status (`shed_debt_minutes`).
- **The order.** A group takes one place, at its lowest member's priority, after any device
  of its own at that priority. Within it, the lowest debt is shed first and the highest
  steps up first, ties by id. Everything outside a group keeps its place, so a charger shed
  before the floors or a heat pump after them stays there, and a config without groups
  behaves as one strict order.
- **Only heaters** join a group: a charger steps down amp by amp and goes all the way down
  before anything else, so it keeps a place of its own.
- **A restart forgets the debt**, like the rest of the guard's state: the turns start over.
- The debt picks only who is shed next: a held heater stays held until the rules above let
  it go.

**Heater setpoints.** `policy.rs` proposes and `arbiter.rs` combines: `Base`
(required, or the device is left alone) + the sum of `Adjust` → at most the lowest `Cap` →
replaced by `Override`. Every decision carries its reasons. Nothing clamps the result: the
base and an override are the user's own setpoints, and a cap only lowers.
Every heater writes only beyond `deadband`. A read-back heater (`actuator.rs`) writes at most
once per `min_interval`, except restores, which the stagger already paces.

**Startup.** In `Active`, a heater whose last write is its shed cap, or a charger
limit still in force, goes back into the shed set as shed since that write. The guard then
keeps or releases it.

## Tests

- Unit tests and `proptest` properties live in each module.
- `scenarios.rs` is a closed-loop simulation: a house with background load and heaters, a
  meter publishing power every 2 s and the register each hour, floor thermostats that echo
  writes and switch off when shed, an EV, and a write-only heat pump that can be told to miss
  commands. It
  drives `Engine` through the cases that matter (s01–s33: spikes, kettles, stale meter,
  overrides, rollovers, DST, restarts, the EV, the heat pump's repeats and remote, priority
  order across kinds). Each case snapshots one line per action with `insta`.
- To update snapshots, run with `INSTA_UPDATE=new`, review the `.snap.new` files, then rename
  them.
