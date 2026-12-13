# energybrain-config

Turns the TOML file into a validated, typed `Config`: the engine's `EngineConfig`, the MQTT
topics (`TopicConfig`), the Easee link, HTTP, store settings and device placements in the
house plan.

**[`docs/config.example.toml`](../../docs/config.example.toml) is the reference for every
key**, with its default and meaning. It describes this house, without credentials. This
README covers only the rules the file follows.

## Loading

- **The file path** comes from the first command-line argument or `ENERGYBRAIN_CONFIG`;
  there is no default. The example is a reference to copy from, never a config to run.
- **`parse(text, env)`** is pure: environment variables are passed in as a lookup function,
  which keeps tests hermetic. `load(path, env)` adds reading the file.
- **Credentials:** `ENERGYBRAIN_MQTT_USERNAME`/`_PASSWORD` and
  `ENERGYBRAIN_EASEE_USERNAME`/`_PASSWORD` override the file. Real credentials only ever go
  in a gitignored file, such as `config.toml` in the repository root for `just run`.

## Devices

Devices are one `[[device]]` list. The **kind** is what a device is, and its keys sit on the
device. The **driver** is how the device is reached, and its keys sit in a sub-table named
after it:

| `kind` | Driver table | Driver keys |
|---|---|---|
| `floor` | `[device.zwave_thermostat]` | `setpoint_topic` (required), `power_topic`, `energy_topic` |
| `heat_pump` | `[device.tasmota_ir]` | `command_topic`, `received_topic`, `vendor` (required), `model`, `beep`, `extra` |
| `ev_charger` | `[device.easee]` | `serial`, `username`, `password`, `api_url`, `poll_interval_secs` |
| `monitor` | `[device.mqtt]` | `power_topic` (W) and/or `energy_topic` (kWh), at least one |

- **Every setting is per device**, with no shared per-kind defaults: repetitive, but each
  device reads completely on its own. Only `[guard]` (`release_margin_kwh`,
  `restore_stagger_minutes`) is hour-wide.
- **Ids** are one namespace across kinds and must be unique. They key the store, topics,
  status and events.
- **`priority`** (lower sheds first) gives one order across kinds. Monitors have none.
- **`room` and `position`** place the device in the house plan. They are presentation only.
- **At most one `ev_charger`.** The app runs a single Easee link; core itself has no limit.
- **Kinds and drivers are separate.** Each kind has one interface in core, and each driver
  implements one kind's interface. A new driver for an existing kind touches only an
  adapter and this crate; a new kind also touches core.

## Validation

Every variant struct is `deny_unknown_fields`, and its driver table is a required field.
Unknown keys, a driver that doesn't fit the kind and misplaced keys are therefore parse
errors.

Every error names its key, as `device[i].key` or `device[i].<driver>.key`, e.g.
`device[6].easee.username: required (or set ENERGYBRAIN_EASEE_USERNAME)`.

Other checks:

- each tier has a `to_kw` (the band's exclusive upper bound, increasing), except the last,
  which is open;
- `target_kw` is one of the tiers' `to_kw`;
- topics are non-empty and have no `+` or `#`;
- quantities are finite and non-negative (or positive where zero makes no sense);
  `min_setpoint` ≤ `max_setpoint`; `learn_rate` ≤ 1;
- a heat pump: `min_setpoint` ≤ `setpoint` ≤ `max_setpoint`, `repeat_after_secs` ≥ 1 and
  shorter than `resend_minutes`; `vendor` is non-empty; `extra` sets none of the fields the
  driver sets itself (`MANAGED_IR_FIELDS`, in any letter case), and its values are strings
  or whole numbers;
- the charger: `phases` 1–3, `min_current` ≥ 6 A, `ttl_minutes` ≥ 2,
  `poll_interval_secs` ≥ 10, `api_url` is http(s);
- `position` needs a `room`;
- `timezone` exists, `http.listen` is a socket address, `sample_retention_days` ≥ 1.
