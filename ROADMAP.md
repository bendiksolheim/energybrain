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
| Heat pump: a readable state | A unit that reports its setpoint or power (its own Wi-Fi, or Modbus through a bridge) could map them as properties, confirming commands instead of repeating them |
| Water heater | A `water_heater` kind: on/off, deferrable, with a daily energy need |
| A floor on a plain relay | A new kind, rather than a driver that changes what `floor` means |
| Easee driver removal | [easee-mqtt](https://github.com/bendiksolheim/easee-mqtt) publishes the topics of a mapped charger. Once it is checked against the Easee driver in observe mode, the driver goes. |
| Command results | A bridge's result for a charger limit (easee-mqtt publishes one on `<base>/limit/result`), logged, and awaited (up to a timeout) for the release at shutdown |
| Interleaved steps | E.g. car to 6 A → bathroom → pause the car, as steps with their own priorities. Today a device goes all the way down before the next one. |
| EV departure target | "Full by 07:00", which limits how much the charger may be shed |

## Policies

Floor and heat pump setpoints come from policies combined by the arbiter
([energybrain-core](crates/core/README.md)), so these are new policies:

| Idea | Fits as |
|---|---|
| Schedules and comfort profiles | A policy emitting `Base`, instead of the user's own setpoint |
| Presence / away | A new input and a policy emitting a negative `Adjust` |
| Night tariff shifting | The energy charge (Tensio TS 2026: 37.79 øre/kWh 06–22, 23.79 at night; holidays) in core's tariff, and a policy that pre-heats at night |
| Weather compensation | A met.no adapter plus an outdoor sensor, and a policy emitting `Adjust` |
| Norgespris 5 000 kWh monthly cap | Monthly energy is already in the store; a spot-price adapter and a policy above the cap |
| Optimiser | A planner (`good_lp` + `microlp`) producing an hourly plan that a policy follows, still under the guard's caps |

## Web app

- Offline page or web push: both start with a service worker, which would be the first
  hand-written JS.
- Leptos 0.9, as a deliberate upgrade step like a toolchain bump.

## Unverified assumptions

- The capacity basis is hourly; this isn't confirmed with Tensio.
- Whether the I-Pace resumes after a pause, which is why `pause_allowed` stays off.
- How the Easee's dynamic current reads once the user clears a temporary limit
  ([energybrain-easee](crates/easee/README.md)).
