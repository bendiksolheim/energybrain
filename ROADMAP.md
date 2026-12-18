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

Changes to how the guard picks its limit and what it sheds
([energybrain-core](crates/core/README.md): `peaks.rs`, `guard.rs`, `ladder.rs`). Both change
behaviour that the core README and the module docs describe as deliberate ("no 'tier lost'
mode", "one priority order"), so those docs change with the code.

### Raise the target when the target tier is already lost

**Problem.** The hour limit is the target tier's upper bound (`target_tier_kw`), raised only
to today's highest completed hour (`peaks::hour_limit`). The tier is the average of the
month's three highest daily-max hours, and that average never falls within a month. Once it
can no longer end up below the target bound, every shed for the rest of the month costs
comfort and EV charging and saves nothing: the month is already billed at the next tier.

**Idea.** Aim for the cheapest tier still reachable this month instead of a fixed target.

- A tier with ceiling `C` is lost when the sum of the month's top three daily peaks
  (completed hours; a missing day counts as 0) is at least `3 × C`. Bands are half-open, so
  an average of exactly `C` is already in the next band. Two high days can lose it on their
  own.
- When the target tier is lost, aim for the next band's ceiling from `CapacityTariff`, and
  repeat while that one is lost too. The open-ended top band has no ceiling: stop at the
  last bounded one (to be decided).
- Only ever raises: never below `target_tier_kw`.
- The today-already-higher relaxation and the safety margin apply as they do today (the
  higher of the two, minus `safety_margin`).
- Resets with the month (`MonthLedger::roll_to`): each month starts at the configured target.

**Where.**

- `peaks::hour_limit` also needs the tariff's band ceilings; the ledger already has
  `top_days`. A new `LimitBasis` variant (e.g. `TierLost { ceiling, top_average }`) says
  why the limit is higher.
- `LimitBasis` is in the status JSON: update the status snapshot in `core/src/snapshots/`,
  and check what `view` (status bar), `mcp` (`status`, `month`, `instructions.md`) and the
  web app show for the basis.
- Open question for the user: always on, or a config key (default documented in
  `docs/config.example.toml`).

**Tests.** `peaks.rs`: not lost just below `3 × C`, lost at exactly `3 × C`, lost by two days
alone, cascades across several bands, never below the target, resets on month rollover; a
proptest that the limit never falls within a month as hours are added. A scenario in
`scenarios.rs`: a month whose tier is lost mid-month stops shedding at the old bound and
holds the next ceiling.

### Fair shedding among heaters

**Problem.** The guard sheds in one fixed priority order (lower number first, ties by id)
and steps the last one in that order up first. A heater early in the order is shed whenever
anything is, so through a long busy period it can be held for most of the day while heaters
later in the order are barely touched, and the rooms drift apart in temperature. Shedding
defers heat rather than saving it: a released heater draws more in the following hour, so
the first heater in the order is also the one most likely to be drawing (and shed again) at
the next excess. The goal is a more even comfort loss across rooms, not less total load.

**Idea, step 1: choose by shed debt.** This is the part to build first.

- Each heater carries a **shed debt**: +1 per minute held, decaying exponentially between
  evaluations (half-life a config value, a few hours). Core is pure, so the decay uses the
  time between `Tick`s, never the system clock.
- **Devices with the same `priority` form a fairness group.** Within a group, shed the lowest
  debt first and step the highest debt up first (ties by id). Across groups the order is
  unchanged, so the configured cross-kind orders (the charger before or after the floors,
  s16 and s23; a heat pump after them, s32) still hold, and the user opts in by giving the
  floors one shared priority.
- Distinct priorities behave exactly as today, so existing tests and snapshots stay green.
- A metered heater is only offered while drawing (unchanged), so debt only ranks heaters
  that would actually free power. Different heater sizes need no special case: `shed_more`
  keeps going down the order until the excess is covered.
- `min_shed_minutes`, `release_margin` and `restore_stagger` apply as today.

**Step 2, later and separately: rotation during a long shed.** When a held heater has been
held longer than a threshold and a drawing, unheld heater in its group has clearly less debt,
shed that one first and step the held one up at the next stagger. It needs hysteresis (a
minimum debt gap) so heaters don't swap back and forth. Build it only after step 1 has run
for a while.

**Better signal, if it becomes available:** each room's measured temperature against its
base setpoint (shed the warmest first). Core has no room temperature today; it would be a
new `Input`.

**Where.**

- `guard.rs`: `GuardInput::levers` sorts by `Lever::order()` (`(priority, id)`, in
  `ladder.rs`) for shedding, and `last_held` takes the maximum of the same order for
  stepping up. Both become group-aware.
- The debt state: in `Guard` (owned by the engine) or on each `Heater`.
- Restarts: the debt should survive one, either persisted through a `Persist*` output and
  handed back in `Engine::new`'s `persisted`, or rebuilt from the store's per-minute shed
  samples (the ones the `shedding` MCP tool reads). To be decided.
- Config: the half-life (and later the rotation thresholds) under `[guard]`, with the
  default in `docs/config.example.toml` and the key in the config README.
- Status: each heater's debt in the device status (status snapshot, `view`), so the effect
  can be seen. The `shedding` MCP tool's per-heater shares are the before/after measure.

**Tests.** `guard.rs`: within one priority the lowest debt is shed first and the highest
debt steps up first; distinct priorities keep today's order; debt decays with elapsed time;
`never_sheds_a_protected_zone` still holds. A scenario: three floors on one priority through
a long over-limit period end up with shed minutes close to each other, where the fixed
order puts nearly all of them on the first.

## Web app

- Offline page or web push: both start with a service worker, which would be the first
  hand-written JS.
- Leptos 0.9, as a deliberate upgrade step like a toolchain bump.

## Unverified assumptions

- The capacity basis is hourly; this isn't confirmed with a grid company.
- Whether a car resumes charging after a pause, which is why `pause_allowed` defaults to off.
- How an Easee's dynamic current reads once the user clears a temporary limit
  ([easee-mqtt](https://github.com/bendiksolheim/easee-mqtt)).
