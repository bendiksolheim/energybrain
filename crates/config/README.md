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
device. How the device is reached sits in sub-tables:

- **Properties.** A floor, a heat pump and a monitor are sets of properties, and each
  property is mapped to MQTT topics in a sub-table named after it (`mapping.rs`).
- **Drivers.** A charger is reached through a driver, whose keys sit in a sub-table named
  after it.

| `kind` | Sub-tables | Keys |
|---|---|---|
| `floor` | `[device.setpoint]` (required), `[device.power]`, `[device.energy]` | the mapping keys below |
| `monitor` | `[device.power]` and/or `[device.energy]`, at least one | the mapping keys below |
| `heat_pump` | `[device.command]` (required), `[device.remote]` | the mapping keys below; `remote` also has `heating` |
| `ev_charger` | driver `[device.easee]` | `serial`, `username`, `password`, `api_url`, `poll_interval_secs` |

A property's table has:

| Key | Meaning |
|---|---|
| `get` | The topic it is read from. Required. |
| `json` | A dotted path to a JSON number in the payload. Without it, the payload is a plain number. |
| `unit` | The unit the device sends. Required where the property takes more than one. |
| `match` | Only with `json`: conditions, `{ "<path>" = <value> }`, that a payload must meet to be read at all. |
| `set` | The topic it is written to. Only on a property energybrain writes (`setpoint`, `command`), and required there. |
| `template` | Only with `set`: the payload, with `{value}` where the number goes. Without it, a plain number. |

- **`get` is left out** on `command`, which is only written.
- **A heat pump's `remote`** requires `json`, the path to the temperature, and adds
  `heating`: conditions like `match` that say the unit is heating. A message that meets
  `match` but not `heating` says it is off or not heating.
- **Conditions** compare a string or a whole number with what is at a dotted path from the
  payload's top. A string is equal only to a JSON string and a number only to a JSON
  integer, so `"23"` is not `23`. A missing path fails. A payload that fails `match` is
  someone else's, such as another remote's, and is ignored without a warning.
- **Units are a fixed list**, each property taking only its own: `power` W or kW, `energy`
  Wh or kWh, `setpoint` and `remote` °C. There is no free scale factor until a device needs
  one.
- **Four raw structs** carry the keys: `RawGet` for a property that is only read,
  `RawGetSet` for one that is also written, `RawSet` for one that is only written and
  `RawRemote` for the heat pump's remote. A property only takes the keys it can use, so
  `set` on `power` is a parse error.
- **Several properties may read one topic**, so a plug that sends power and energy in one
  JSON message is two `get`s of the same topic with different `json` paths.

- **Every setting is per device**, with no shared per-kind defaults: repetitive, but each
  device reads completely on its own. Only `[guard]` (`release_margin_kwh`,
  `restore_stagger_minutes`) is hour-wide.
- **Ids** are one namespace across kinds and must be unique. They key the store, topics,
  status and events.
- **`priority`** (lower sheds first) gives one order across kinds. Monitors have none.
- **`room` and `position`** place the device in the house plan. They are presentation only.
- **At most one `ev_charger`.** The app runs a single Easee link; core itself has no limit.
- **Kinds are not products.** Each kind has one interface in core. A device of a mapped
  kind needs only config: its own topics, paths, units, conditions and templates. A charger
  of a new product needs a driver, which touches only an adapter and this crate. A new kind
  also touches core.

## Validation

Every variant struct is `deny_unknown_fields`, and its required property or driver tables
are required fields. Unknown keys, a property or driver that doesn't fit the kind and
misplaced keys are therefore parse errors.

Every error names its key, as `device[i].key`, `device[i].<property>.key` or
`device[i].<driver>.key`, e.g. `device[0].power.unit: required: W or kW` or
`device[6].easee.username: required (or set ENERGYBRAIN_EASEE_USERNAME)`.

Other checks:

- each tier has a `to_kw` (the band's exclusive upper bound, increasing), except the last,
  which is open;
- `target_kw` is one of the tiers' `to_kw`;
- topics are non-empty and have no `+` or `#`;
- a property's `unit` is one it can take, a `json` path and every condition's path have no
  empty key, `match` comes with `json`, and a `template` contains `{value}`;
- a monitor has at least one property;
- quantities are finite and non-negative (or positive where zero makes no sense);
  `min_setpoint` ≤ `max_setpoint`; `learn_rate` ≤ 1;
- a heat pump: `min_setpoint` ≤ `setpoint` ≤ `max_setpoint`, `repeat_after_secs` ≥ 1 and
  shorter than `resend_minutes`;
- the charger: `phases` 1–3, `min_current` ≥ 6 A, `ttl_minutes` ≥ 2,
  `poll_interval_secs` ≥ 10, `api_url` is http(s);
- `position` needs a `room`;
- `timezone` exists, `http.listen` is a socket address, `sample_retention_days` ≥ 1.
