# energybrain-mqtt

The MQTT adapter. It has two layers:

- `translate.rs` — **pure** translation between MQTT messages and the engine's
  `Input`/`Output`. All topic and payload rules live here, tested exhaustively. Mapped
  properties are read and written in `mapping.rs`, and the `tasmota_ir` driver's JSON is in
  `tasmota.rs`.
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
| a heat pump's `received_topic` | in | What its IR blaster received (Tasmota JSON, below) |
| a heat pump's `command_topic` | **out** | An `IRhvac` command (Tasmota JSON, below): QoS 1, not retained, `Active` only, plus the final restore's repeat |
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
  receive time, so staleness is measured on the same clock as ticks. The hourly register
  uses the meter's own capture time (see the han crate).

## Mapped properties

A floor's and a monitor's properties are read and written as their config maps them
([energybrain-config](../config/README.md)):

- **Reading.** Without `json`, the payload is a plain number (surrounding whitespace is
  allowed). With `json`, the payload is JSON and the dotted path leads to a JSON number. A
  number written as a string (`"21.5"`) doesn't count. The value is then scaled to core's
  unit by its `unit` (W → kW, Wh → kWh).
- **Several properties on one topic** each get their own reading from the same message. One
  that can't be read doesn't stop the others.
- **What is logged.** A value that can't be read is logged with the device, the property and
  the reason, e.g. `sauna.energy: nothing at "ENERGY.Total"`. The other inputs from the
  message still go to the engine.
- **Writing.** The value is written as Rust prints an `f64` (`18`, `20.5`), alone or in
  place of `{value}` in the `template`.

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

The `tasmota_ir` driver talks to an ESP32 IR blaster running Tasmota's IR firmware
(`tasmota-ir`), e.g. in front of a Mitsubishi MSZ-FD35VA.

- **Commands** go to `cmnd/<topic>/IRhvac` as one JSON object holding the unit's whole state,
  since an IR frame always carries all of it: `Vendor`, `Model` (if configured), `Power`
  `On`, `Mode` `Heat`, `Celsius` `On`, `Temp`, `Beep`, plus the configured `extra` fields
  (fan, vanes). The unit honours `Beep`. A whole setpoint is sent as an integer (`"Temp":20`),
  as Tasmota reports it.
- **Nothing confirms that the unit got a command.** Tasmota answers on
  `stat/<topic>/RESULT` with the state it transmitted, which only says the blaster sent it;
  that topic isn't subscribed to.
- **The remote** shows up on `tele/<topic>/RESULT` when the blaster happens to see it:
  `{"IrReceived":{"Protocol":"MITSUBISHI_AC",…,"IRHVAC":{"Vendor":"MITSUBISHI_AC",
  "Power":"On","Mode":"Heat","Celsius":"On","Temp":23,…}}}`
  ([fixtures](../../tests/fixtures/tasmota/)). It misses most presses: it sits where the
  unit can see it, not where the remote points. A message whose `IRHVAC.Vendor` is the
  configured `vendor` is read as heating at `Temp` when `Power` is `On` and `Mode` is
  `Heat`, else as not heating; other remotes and Tasmota's other messages are ignored. A
  temperature in °F, or none, is invalid.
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
