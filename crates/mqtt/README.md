# energybrain-mqtt

The MQTT adapter. It has two layers:

- `translate.rs` — **pure** translation between MQTT messages and the engine's
  `Input`/`Output`. All topic and payload rules live here, tested exhaustively. Mapped
  properties are read and written in `mapping.rs`.
- `transport.rs` — a thin `rumqttc` client. It connects, subscribes again on every
  `ConnAck`, passes messages on and publishes. After an error the next poll reconnects,
  paced by a retry delay. It is tested against an embedded `rumqttd` broker running
  in-process on a free port with username/password auth, so no Docker is needed.

`rumqttc` and `rumqttd` are built with `default-features = false`, so without TLS: the
broker is plain TCP on the LAN.

## Topics

Every device topic comes from the configuration (a `[[device]]`'s property or driver
tables), and our own topics sit under `mqtt.prefix` (default `energybrain`).

| Topic | Direction | Payload |
|---|---|---|
| `meter.topic` | in | One Kaifa HDLC frame per message, decoded by [`energybrain-han`](../han/README.md). Anything that isn't HDLC (the Pulse's own JSON status) is ignored. |
| a floor's `setpoint.get` | in | Reported setpoint |
| a floor's `setpoint.set` | **out** | Setpoint we write (below): QoS 1, not retained, `Active` only |
| a floor's or monitor's `power.get` / `energy.get` | in | Power / cumulative energy |
| a heat pump's `remote.get` | in | What its own remote set, when seen |
| a heat pump's `command.set` | **out** | Command we send: QoS 1, not retained, `Active` only, plus the final restore's repeat |
| a charger's `reading.get` | in | Its whole reading, one JSON object (below) |
| a charger's `availability.get` | in | Its `online` or `offline` payload |
| a charger's `limit.set` | **out** | The limit we write, with its end time: QoS 1, not retained, `Active` only |
| `<prefix>/mode` · `/set` | out · in | `off` \| `observe` \| `active` |
| `<prefix>/active` · `/set` | out · in | `1` = active, `0` = observe (for a HomeKit switch) |
| `<prefix>/peakguard/active` | out | `1` while the guard is shedding or the limit is unreachable |
| `<prefix>/device/<id>/shed` | out | `1` while that device is shed (a floor or heat pump set back, a charger limited) |
| `<prefix>/device/<id>/shed_allowed` · `/set` | out · in | `1`/`0`; the runtime permission, persisted, wins over the config |
| `<prefix>/status` | out | The full `Status` JSON, the same as `GET /api/state` |

- **Device values** are read through their mapping (below). A value that can't be read is
  logged and dropped.
- **`/set` topics** accept `1`/`0`, `true`/`false` or `on`/`off`.
- **`shed` and `shed_allowed`** exist for every device but monitors.
- **Outgoing topics are retained.** Each is published only when its payload changes, and
  all are published again after every reconnect. QoS is 1 for all publishes and
  subscriptions.
- **Timestamps.** Meter power and every device value are stamped with the app clock's
  receive time, so staleness is measured on the same clock as ticks. A charger reading with
  a `time` uses its own time, but never one later than the receive time, so a clock ahead
  of ours can't keep a charger fresh. The hourly register uses the meter's own capture time
  (see the han crate).

## Mapped properties

A device's properties are read and written as its config maps them
([energybrain-config](../config/README.md)):

- **Reading.** Without `json`, the payload is a plain number (surrounding whitespace is
  allowed). With `json`, the payload is JSON and the dotted path leads to a JSON number. A
  number written as a string (`"21.5"`) doesn't count. The value is then scaled to core's
  unit by its `unit` (W → kW, Wh → kWh).
- **`match`.** A JSON payload that fails one of the property's `match` conditions is
  ignored, without a warning.
- **A heat pump's remote.** A matching message that fails a `heating` condition is read as
  not heating. Otherwise it is heating at the number at `json`, and a missing number is
  invalid.
- **Several properties on one topic** each get their own reading from the same message. One
  that can't be read doesn't stop the others.
- **What is logged.** A value that can't be read is logged with the device, the property and
  the reason, e.g. `sauna.energy: nothing at "ENERGY.Total"`. The other inputs from the
  message still go to the engine.
- **Writing.** The value is written as Rust prints an `f64` (`18`, `20.5`), alone or in
  place of `{value}` in the `template`.

## Chargers

A charger's reading is one JSON object per message, read through `[device.reading]`:

- **Each field** is read at its `json` path and scaled by its `unit`. `state` goes through
  `map`: a JSON string is looked up as it is, a whole number by its digits.
- **Required values.** The state and the power must be there. A `limit`, `ceiling`,
  `offered` or `session_energy` that is missing or `null` is none: no limit in force, no
  known ceiling. `reachable`, when mapped, must be a JSON boolean; `time` an RFC 3339 string.
- **A reading is used whole or not at all.** A state `map` doesn't cover, or a value that
  can't be read, drops the reading and is logged as `<device>.<property>: <reason>`. If that
  persists, the charger goes stale.
- **Availability.** The `online` payload gives `Input::ChargerAvailability { online: true }`,
  `offline` gives `false`, and anything else is logged.
- **The limit** is published to `limit.set` with `{value}` as whole amps and `{until}` as
  the RFC 3339 UTC time the limit ends, e.g. `{"current":9,"until":"2026-12-13T18:10:00Z"}`.
  The receiver drops a command whose `until` has passed. A charger on the Easee driver gets
  its writes from the app instead.

## Heatit Z-TRM3 through Z-Wave JS UI

This house's floors map to Z-Wave JS UI in *value only* mode, so every value is a plain
number. A Z-TRM3 under `zwave/<Room>/<Device>/` has these topics:

| Suffix | Meaning |
|---|---|
| `67/1/setpoint/1` | Heating setpoint, °C (`setpoint.get`). Written to `67/1/setpoint/1/set` (`setpoint.set`), which gets echoed back, twice within a second. |
| `50/1/value/66049` | Power, W (`power.get`). Reported on change and about every 90 s; around 0.1 W when idle. |
| `50/1/value/65537` | Energy counter, kWh (`energy.get`) |
| `66/1/state` | `1` heating, `0` idle (not used) |
| `64/1/mode` | `1` heat (not used) |
| `49/2` / `49/4` `Air_temperature` | Room / floor sensor (not used) |
| `status` | `true` while the node is alive (not used) |

## Tasmota IR blaster (heat pumps)

This house's heat pump, a Mitsubishi MSZ-FD35VA, is mapped to an ESP32 IR blaster running
Tasmota's IR firmware (`tasmota-ir`) under the Tasmota topic `<topic>`:

- **The command** goes to `cmnd/<topic>/IRhvac` (`command.set`) as one JSON object holding
  the unit's whole state, since an IR frame always carries all of it. The `template` sets
  `Vendor`, `Power` `On`, `Mode` `Heat`, `Celsius` `On`, `Temp` `{value}`, `Beep`, the fan
  and the vanes; a protocol that needs one also takes `Model`. The unit honours `Beep`. A
  whole setpoint goes out as an integer (`"Temp":20`), as Tasmota reports it.
- **Nothing confirms that the unit got a command.** Tasmota answers on
  `stat/<topic>/RESULT` with the state it transmitted, which only says the blaster sent it;
  that topic isn't subscribed to.
- **The remote** shows up on `tele/<topic>/RESULT` when the blaster happens to see it:
  `{"IrReceived":{"Protocol":"MITSUBISHI_AC",…,"IRHVAC":{"Vendor":"MITSUBISHI_AC",
  "Power":"On","Mode":"Heat","Celsius":"On","Temp":23,…}}}`
  ([fixtures](../../tests/fixtures/tasmota/)). It misses most presses: it sits where the
  unit can see it, not where the remote points. `remote` reads it: `match` on
  `IRHVAC.Vendor` and `IRHVAC.Celsius` `On` leaves out other remotes, Tasmota's other
  messages and °F, and `heating` on `Power` `On` and `Mode` `Heat`.
- **The blaster doesn't receive its own transmissions**, so our commands never come back as
  remote presses.

## HomeKit (Homebridge Easy MQTT)

The topics above are shaped for the `HomebridgeEasyMQTT` platform, so no Homebridge
plugin of our own is needed. Add accessories like these (key names are from the plugin's
config schema; each accessory also needs your broker settings in its `mqtt` block):

```json
{
  "info": { "name": "Energibrain aktiv", "type": "Switch" },
  "topicGetOn": "energybrain/active",
  "topicSetOn": "energybrain/active/set",
  "valueOn": "1",
  "valueOff": "0"
},
{
  "info": { "name": "Effektvakt", "type": "ContactSensor" },
  "topicGetContactSensorState": "energybrain/peakguard/active",
  "valueContactDetected": "0"
},
{
  "info": { "name": "Bathroom: shed allowed", "type": "Switch" },
  "topicGetOn": "energybrain/device/bathroom/shed_allowed",
  "topicSetOn": "energybrain/device/bathroom/shed_allowed/set",
  "valueOn": "1",
  "valueOff": "0"
}
```

- **The contact sensor** reads closed normally and open while the guard sheds, so a
  HomeKit notification can be attached to it.
- **One `shed_allowed` switch** per device that can be shed.
