# energybrain-store

SQLite persistence (`rusqlite` with `bundled`) behind the `Store` trait:

- `load(hours_since) -> PersistedState` gives the engine what it needs at startup;
- `apply(&[Output])` keeps every `Persist*` output and ignores the rest.

`MemoryStore` implements the same trait for tests. `SqliteStore` also answers the history,
event and house-plan queries the web app, `/api/events` and MCP need.

## Rules

- **Timestamps** are stored as UTC epoch seconds. Hours are keyed by their UTC start.
- **Daily and monthly peaks aren't stored.** They are derived from `hourly_energy`.
- **Hour energy is upserted.** An `Estimated` value at rollover is later replaced by the
  register's `Measured` or `Interpolated` one.
- **Threads.** The app runs the store on its own thread, fed by a channel. Every read
  for HTTP, the web app or MCP opens its own connection on a blocking thread, so readers
  never wait for the writer's queue.

## Schema (version 6)

| Table | Holds | Kept |
|---|---|---|
| `hourly_energy` | Meter energy per hour (`kwh`, `quality`) | forever |
| `device_hourly_energy` | Energy per device and hour, from the device's own counter | forever |
| `devices` | Per device: a floor's base, last write, learned `heating_kw` and override; a heat pump's base (`base`, `heating`), the configured setpoint it was learned under (`configured_base`), last write and override; any device's runtime `shed_allowed`; a charger's last write (`charger_current/at/until`). Columns that don't apply are `NULL`. | forever |
| `settings` | `mode` | forever |
| `events` | Each event's JSON, plus `at`, `kind` and `device` columns for filtering | forever |
| `samples` | The first status of each minute (app clock): mode, guard, power, used, projected, allowed and limit | `store.sample_retention_days` |
| `device_samples` | Each device in that sample (`kind` column; `NULL` where a column doesn't apply) | same |
| `house_plans` | Every uploaded `house.toml`, raw text. The latest is the plan in use. | forever |
| `legacy_charger_samples` | Charger samples recorded before devices had ids, until adopted | until adopted |

- **Migrations** (`MIGRATIONS`) run on open, in order, and the version is recorded in
  `schema_version`. A database newer than the code is refused.
- **Pruning.** Samples are pruned on the first sample of each hour.
- **`SqliteStore::shed_minutes`** counts per floor or heat pump and hour the minutes it was shed **in
  Active mode** (observe mode's would-be sheds denied nothing) out of the minutes sampled.
- **`events_matching`** filters by kind and device in SQL. The kinds are passed as one
  `,a,b,` string and matched with `instr`, so a cap on the number of events can't hide a
  filtered device's events.

## Charger adoption

The EV charger's data used to have no device id: its samples, its last write and shed
permission in `settings`, and its events. `SqliteStore::adopt_charger(Some(id))` (called by
`main.rs` after opening) moves that data to the configured charger, when exactly one is
configured (`Config::only_charger`). With none, or several, it waits; once moved, a later call
finds nothing to do.

