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
`ladder.rs`, and its "Fairness groups").

### Fairness groups: rotation during a long shed

A group's debt picks only who is shed next; a held heater stays held while there is no room
to step it up, however long that is. When a held heater has been held longer than a
threshold and a drawing, unheld heater in its group has clearly less debt, shed that one and
step the held one up at the next stagger. It needs hysteresis (a minimum debt gap) so heaters
don't swap back and forth, and its thresholds go under `[guard]`. Build it once the groups
have run for a while and the `shedding` MCP tool's per-heater shares show whether long
sheds still land on one room.

### Fairness groups: debt across a restart

The shed debt starts at zero after a restart. To keep it: persist it through a `Persist*`
output and hand it back in `Engine::new`'s `persisted`, or rebuild it from the store's
per-minute shed samples (the ones the `shedding` MCP tool reads).

### Fairness groups: rank by room temperature

Rank a group by each room's measured temperature against its base setpoint (shed the warmest
first) instead of by debt, once [room temperature](#room-temperature) exists.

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
