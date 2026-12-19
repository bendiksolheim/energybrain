# Roadmap

What isn't built, and where it would fit. Nothing here is designed yet: a feature is planned
when it is picked up, and its documentation then goes where the code lands.

## Devices

New loads are new device **kinds** (each with one interface in core). A device of any kind
and product is config only (mapped properties); logic a mapping can't express runs outside
energybrain as a bridge on MQTT. See [energybrain-config](crates/config/README.md).

| Idea | Fits as |
|---|---|
| Heat pump: switching off | An opt-in last rung below the setback, for the worst peak hours |
| Heat pump: cooling | Setbacks are heating only; cooling would shed by raising the setpoint |
| Heat pump: learned saving | Learn what a setback saves from the meter's step after a command, instead of `nominal_kw` |
| Heat pump: the remote's own fan and vanes | Adopt the fan and swing settings from a seen remote command, instead of the ones in the command's `template` |
| Water heater | A `water_heater` kind: on/off, deferrable, with a daily energy need |
| A heater on a plain relay | A new kind (on/off), rather than a mapping that changes what `heater` means |
| Command results | A bridge's result for a charger limit (easee-mqtt publishes one on `<base>/limit/result`), logged, and awaited (up to a timeout) for the release at shutdown |
| Interleaved steps | E.g. car to 6 A → bathroom → pause the car, as steps with their own priorities. Today a device goes all the way down before the next one. |
| EV departure target | "Full by 07:00", which limits how much the charger may be shed |

## Policies

Heater setpoints come from policies combined by the arbiter
([energybrain-core](crates/core/README.md)), so these are new policies:

| Idea | Fits as |
|---|---|
| Schedules and comfort profiles | A policy emitting `Base`, instead of the user's own setpoint |
| Presence / away | A new input and a policy emitting a negative `Adjust` |
| Night tariff shifting | The grid's energy charge (a day and a night price, holidays) in core's tariff, and a policy that pre-heats at night |
| Weather compensation | A met.no adapter plus an outdoor sensor, and a policy emitting `Adjust` |
| Norgespris 5 000 kWh monthly cap | Monthly energy is already in the store; a spot-price adapter and a policy above the cap |
| Optimiser | A planner (`good_lp` + `microlp`) producing an hourly plan that a policy follows, still under the guard's caps |

## Peak guard

A change to what the guard sheds ([energybrain-core](crates/core/README.md): `guard.rs`,
`ladder.rs`). It changes behaviour that the core README and the module docs describe as
deliberate ("one priority order"), so those docs change with the code.

### Fair shedding among heaters

**Problem.** The guard sheds in one fixed priority order (lower number first, ties by id)
and steps the last one in that order up first. A heater early in the order is shed whenever
anything is, so through a long busy period it can be held for most of the day while heaters
later in the order are barely touched, and the rooms drift apart in temperature. Shedding
defers heat rather than saving it: a released heater draws more in the following hour, so
the first heater in the order is also the one most likely to be drawing (and shed again) at
the next excess. The goal is a more even comfort loss across rooms, not less total load.

**Idea, step 1: choose by shed debt.** This is the part to build first.

- The guard keeps a **shed debt** per device: +1 per minute held, decaying exponentially
  between evaluations (half-life a config value, a few hours). Core is pure, so the decay
  uses the time between `Tick`s, never the system clock.
- **A fairness group is named explicitly**, with an optional device key (say
  `fair_group = "floors"`), so `priority` keeps meaning only the order. The group takes one
  place in the ladder, at the lowest `priority` among its members; within it, shed the
  lowest debt first and step the highest debt up first (ties by id).
- Everything outside a group keeps its own place, so the cross-kind orders still hold: a
  charger shed first, as the load that only tops usage up to the limit, and a heat pump
  last, as a last resort (s16, s23, s32). A heat pump is a `heater` too, which is why the
  group is opted into per device rather than implied by kind.
- A config without groups behaves exactly as today, so existing tests and snapshots stay
  green.
- A metered heater is only offered while drawing (unchanged), so debt only ranks heaters
  that would actually free power. Different heater sizes need no special case: `shed_more`
  keeps going down the order until the excess is covered.
- `min_shed_minutes`, `release_margin` and `restore_stagger` apply as today.

**Step 2, later and separately: rotation during a long shed.** When a held heater has been
held longer than a threshold and a drawing, unheld heater in its group has clearly less debt,
shed that one first and step the held one up at the next stagger. It needs hysteresis (a
minimum debt gap) so heaters don't swap back and forth. Build it only after step 1 has run
for a while.

**Better signal, once room temperature exists:** rank a group by each room's measured
temperature against its base setpoint (shed the warmest first) instead of by debt. See
[Room temperature](#room-temperature).

**Where.**

- `guard.rs`: `GuardInput::levers` sorts by `Lever::order()` (`(priority, id)`, in
  `ladder.rs`) for shedding, and `last_held` takes the maximum of the same order for
  stepping up. Both become group-aware.
- The debt state: in `GuardState`, as a map by device next to `pauses`, with the time of
  the last evaluation to decay from. Debt is the guard's memory of its own holds, and
  fairness compares devices, so it belongs to the guard; the guard also only reads the
  devices.
- Restarts: the debt starts at zero, like the rest of `GuardState`. Keeping it across a
  restart is a later step: persisted through a `Persist*` output and handed back in
  `Engine::new`'s `persisted`, or rebuilt from the store's per-minute shed samples (the ones
  the `shedding` MCP tool reads).
- Config: the device key `fair_group`, and the half-life (and later the rotation
  thresholds) under `[guard]`, with the defaults in `docs/config.example.toml` and the keys
  in the config README. The `priority` description there changes with it.
- Status: each heater's debt in the device status (status snapshot, `view`), so the effect
  can be seen. The `shedding` MCP tool's per-heater shares are the before/after measure.

**Tests.** `guard.rs`: within a group the lowest debt is shed first and the highest debt
steps up first; the group sits at its lowest member's priority; devices outside a group keep
today's order; debt decays with elapsed time; `never_sheds_a_protected_zone` still holds. A
scenario: three floors in one group, with a charger before them and a heat pump after,
through a long over-limit period end up with shed minutes close to each other, where the
fixed order puts nearly all of them on the first.

### Room temperature

Core knows a heater's setpoint and power, not the temperature in its room. A measured room
temperature (from the thermostat or a separate sensor, as a mapped property) would be a new
`Input`, shown in the device status, and a better signal than shed minutes wherever the
guard ranks rooms: shed the room furthest above its base setpoint first.

## Web app

- Offline page or web push: both start with a service worker, which would be the first
  hand-written JS.
- Leptos 0.9, as a deliberate upgrade step like a toolchain bump.

## Unverified assumptions

- The capacity basis is hourly; this isn't confirmed with a grid company.
- Whether a car resumes charging after a pause, which is why `pause_allowed` defaults to off.
- How an Easee's dynamic current reads once the user clears a temporary limit
  ([easee-mqtt](https://github.com/bendiksolheim/easee-mqtt)).
