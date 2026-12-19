# energybrain-config

Turns the TOML file into a validated, typed `Config`: the engine's `EngineConfig`, the MQTT
topics (`TopicConfig`), HTTP, store settings and device placements in the house plan.

**[`docs/config.example.toml`](../../docs/config.example.toml) is the reference for every
key**, with its default and meaning, on made-up example devices. This README covers only
the rules the file follows.

## Loading

- **The file path** comes from the first command-line argument or `ENERGYBRAIN_CONFIG`;
  there is no default. The example is a reference to copy from, never a config to run.
- **`parse(text, env)`** is pure: environment variables are passed in as a lookup function,
  which keeps tests hermetic. `load(path, env)` adds reading the file.
- **Credentials:** `ENERGYBRAIN_MQTT_USERNAME`/`_PASSWORD` override the file. Real credentials only ever go
  in a gitignored file, such as `config.toml` in the repository root for `just run`.

## Devices

Devices are one `[[device]]` list. The **kind** is what a device is, and its keys sit on the
device. Every kind is a set of properties, and each property is mapped to MQTT topics in a
sub-table named after it (`mapping.rs`).

| `kind` | Sub-tables | Keys |
|---|---|---|
| `heater` | `[device.setpoint]` (required), `[device.power]`, `[device.energy]`, `[device.remote]` (write-only only) | the mapping keys below; `remote` also has `heating` |
| `monitor` | `[device.power]` and/or `[device.energy]`, at least one | the mapping keys below |
| `ev_charger` | `[device.reading]` and `[device.limit]` (both required), `[device.availability]` | the charger keys below |

A property's table has:

| Key | Meaning |
|---|---|
| `get` | The topic it is read from. Required, except on a heater's `setpoint`. |
| `json` | A dotted path to a JSON number in the payload. Without it, the payload is a plain number. |
| `unit` | The unit the device sends. Required where the property takes more than one. |
| `match` | Only with `json`: conditions, `{ "<path>" = <value> }`, that a payload must meet to be read at all. |
| `set` | The topic it is written to. Only on a property energybrain writes (`setpoint`), and required there. |
| `template` | Only with `set`: the payload, with `{value}` where the number goes. Without it, a plain number. |

- **A heater's `setpoint` without `get`** is write-only: energybrain can't read it back, so
  the heater's normal setpoint is the required `base_setpoint`, and `json`, `unit` and
  `match` are rejected there. Its access path decides which keys fit (below): the core
  behaviour behind each is in [core's README](../core/README.md#devices).
- **A write-only heater's `remote`** requires `json`, the path to the temperature, and adds
  `heating`: conditions like `match` that say the unit is heating. A message that meets
  `match` but not `heating` says it is off or not heating.
- **Conditions** compare a string or a whole number with what is at a dotted path from the
  payload's top. A string is equal only to a JSON string and a number only to a JSON
  integer, so `"23"` is not `23`. A missing path fails. A payload that fails `match` is
  someone else's, such as another remote's, and is ignored without a warning.
- **Units are a fixed list**, each property taking only its own: `power` W or kW, `energy`
  and `session_energy` Wh or kWh, `setpoint` and `remote` °C, a charger's currents A. There is no free scale factor until a device needs
  one.
- **Raw structs** carry the keys: `RawGet` for a property that is only read, `RawGetSet`
  for one that is written and maybe read, `RawSet` for one that is only written, `RawRemote`
  for a write-only heater's remote, and `RawChargerReading` and `RawAvailability` for a charger. A
  property only takes the keys it can use, so `set` on `power` is a parse error.
- **Several properties may read one topic**, so a plug that sends power and energy in one
  JSON message is two `get`s of the same topic with different `json` paths.

### Chargers

A charger's readings come in **one JSON snapshot**, so core never sees a reading half-way
through a change. `[device.reading]` has the topic once and a field per property:

| Key | Meaning |
|---|---|
| `get` | The topic. Required. |
| `match` | Conditions, as for any property. |
| `time` | A dotted path to the reading's own RFC 3339 time. Without it, the receive time. |
| `state` | Required: `json`, and `map` from the device's values to the kind's `offline`, `no_car`, `connected` or `charging`. |
| `power`, `limit` | Required: `json` and `unit` (W or kW; A). |
| `session_energy`, `ceiling`, `offered` | Optional: `json` and `unit` (Wh or kWh; A; A). |
| `reachable` | Optional: `json`, the path to a JSON boolean. Without it, always reachable. |

- **`map`** lists the device's values as strings. A JSON string matches its own text and a
  JSON whole number its decimal digits, so `"3" = "charging"` matches both `3` and `"3"`.
  A kind value that isn't one of the four is a startup error.
- **`[device.limit]`** has `set` and a required `template` holding both `{value}` (the
  current, whole amps) and `{until}` (when the limit ends, RFC 3339 UTC).
- **`[device.availability]`** has `get` and the payloads `online` and `offline`, which must
  differ. It is meant for a bridge's Last Will.
- **Chargers can be many**, each with its own topics.

- **Every setting is per device**, with no shared per-kind defaults: repetitive, but each
  device reads completely on its own. Only `[guard]` (`release_margin_kwh`,
  `restore_stagger_minutes`, `shed_debt_half_life_hours`) is hour-wide.
- **A heater's power is required:** `nominal_kw` has no default, since no guess suits both a
  bathroom floor and a heat pump. `min_shed_minutes` and `settle_secs` do have defaults: a
  wrong value costs little, because the guard sheds more when a saving falls short and
  trusts the meter once `settle_secs` has passed. `min_setpoint` is optional: only a unit
  that rejects low setpoints needs one, and a shed is otherwise just `shed_delta` below the
  base. Core keeps these in the device's config, and only tuning with a sensible default in
  its `*Settings`.
- **Keys that don't fit a heater's access path are rejected**, not ignored: `base_setpoint`,
  `remote`, `repeat_after_secs` and `resend_minutes` need a write-only setpoint,
  `min_interval_secs` one that is read back, and `heating_threshold_kw` and `learn_rate` a
  `[device.power]`. A key that does nothing would mislead.
- **Ids** are one namespace across kinds and must be unique. They key the store, topics,
  status and events.
- **`priority`** (lower sheds first) gives one order across kinds. Monitors have none.
- **`room` and `position`** place the device in the house plan. They are presentation only.
- **Kinds are not products.** Each kind has one interface in core. A device of any kind
  needs only config: its own topics, paths, units, conditions, maps and templates. Logic a
  mapping can't express (a cloud API) runs outside energybrain, as a bridge on MQTT. A new
  kind also touches core.

## Validation

Every variant struct is `deny_unknown_fields`, and its required property tables are required
fields. Unknown keys, a property that doesn't fit the kind, a missing required property and
misplaced keys are therefore parse errors.

Every error names its key, as `device[i].key` or `device[i].<property>.key`, e.g.
`device[0].power.unit: required: W or kW`.

Other checks:

- each tier has a `to_kw` (the band's exclusive upper bound, increasing), except the last,
  which is open;
- `target_kw` is one of the tiers' `to_kw`;
- topics are non-empty and have no `+` or `#`;
- a property's `unit` is one it can take, a `json` path and every condition's path have no
  empty key, `match` comes with `json`, and a `template` contains `{value}` (a charger
  limit's also `{until}`);
- a charger's `state.map` is non-empty and names only the kind's states; `availability`'s
  `online` is non-empty and differs from `offline`;
- a monitor has at least one property;
- quantities are finite and non-negative (or positive where zero makes no sense);
  `learn_rate` ≤ 1; `shed_debt_half_life_hours` fits a duration;
- a write-only heater: `base_setpoint` ≥ `min_setpoint` (when set), `repeat_after_secs` ≥ 1
  and shorter than `resend_minutes`;
- the charger: `phases` 1–3, `min_current` ≥ 6 A, `ttl_minutes` ≥ 2, `stale_after_secs`
  ≥ 1;
- `position` needs a `room`;
- a heater's `fair_group` follows the id rules (a charger has no such key);
- `timezone` exists, `http.listen` is a socket address, `sample_retention_days` ≥ 1.
