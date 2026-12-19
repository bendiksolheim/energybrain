//! `SQLite` persistence behind a `Store` trait, plus an in-memory store for tests.
//!
//! The store keeps what the engine asks it to (`Output::Persist*`) and hands it back as a
//! [`PersistedState`] at startup. Daily peaks are not stored: they are derived from the
//! hourly energy. Timestamps are UTC epoch seconds.
//!
//! [`SqliteStore`] also keeps a sample log for the history graphs: the first status in each
//! minute is recorded (see [`Sample`]), and samples older than the retention are pruned
//! once an hour.
//!
//! Everything per device is keyed by its id. The charger's data from before
//! that had no id; [`SqliteStore::adopt_charger`] moves it to the configured charger.

use std::path::Path;

use energybrain_core::charger::ChargerWriteRecord;
use energybrain_core::energy::{HourEnergy, Quality};
use energybrain_core::engine::{PersistedDevice, PersistedState};
use energybrain_core::guard::GuardEvent;
use energybrain_core::guard::GuardStatus;
use energybrain_core::heater::{HeatingState, Override};
use energybrain_core::ids::DeviceId;
use energybrain_core::io::{
    ChargerSample, DeviceSample, Event, EventKind, HeaterSample, Output, Sample, SampleDetail,
    Status,
};
use energybrain_core::mode::Mode;
use energybrain_core::time::HourStart;
use energybrain_core::units::{Ampere, Celsius, Kw, Kwh};
use jiff::{SignedDuration, Timestamp};
use rusqlite::types::FromSql;
use rusqlite::{Connection, OptionalExtension, Row, Transaction, params};

/// Why the store failed.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// `SQLite` reported an error.
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    /// A stored value cannot be understood.
    #[error("corrupt store: {0}")]
    Corrupt(String),
    /// The database was written by a newer version.
    #[error("database schema version {found} is newer than this build knows ({known})")]
    Schema {
        /// Version in the file.
        found: i64,
        /// Newest version this build knows.
        known: i64,
    },
}

/// Persistence for the engine.
pub trait Store: Send {
    /// Loads what the engine needs at startup; hours from `hours_since` on.
    fn load(&self, hours_since: Timestamp) -> Result<PersistedState, StoreError>;
    /// Persists the `Persist*` outputs; other outputs are ignored.
    fn apply(&mut self, outputs: &[Output]) -> Result<(), StoreError>;
}

/// Schema migrations, applied in order. Index + 1 is the schema version.
const MIGRATIONS: &[&str] = &[
    "
    CREATE TABLE hourly_energy (
        hour_start_utc INTEGER PRIMARY KEY,
        kwh REAL NOT NULL,
        quality TEXT NOT NULL
    );
    CREATE TABLE zones (
        zone TEXT PRIMARY KEY,
        base REAL,
        last_write REAL,
        last_write_at INTEGER,
        heating_kw REAL,
        shed_allowed INTEGER,
        override_value REAL,
        override_until INTEGER
    );
    CREATE TABLE zone_hourly_energy (
        zone TEXT NOT NULL,
        hour_start_utc INTEGER NOT NULL,
        kwh REAL NOT NULL,
        PRIMARY KEY (zone, hour_start_utc)
    );
    CREATE TABLE settings (
        key TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );
    CREATE TABLE events (
        id INTEGER PRIMARY KEY AUTOINCREMENT,
        at INTEGER NOT NULL,
        kind TEXT NOT NULL,
        zone TEXT,
        json TEXT NOT NULL
    );
    CREATE INDEX events_at ON events (at);
",
    "
    CREATE TABLE samples (
        at INTEGER PRIMARY KEY,
        mode TEXT NOT NULL,
        guard TEXT NOT NULL,
        power_kw REAL,
        used_kwh REAL NOT NULL,
        projected_kwh REAL,
        allowed_kwh REAL NOT NULL,
        limit_kwh REAL NOT NULL
    );
    CREATE TABLE zone_samples (
        at INTEGER NOT NULL,
        zone TEXT NOT NULL,
        idx INTEGER NOT NULL,
        base REAL,
        reported REAL,
        decision REAL,
        power_kw REAL,
        shed INTEGER NOT NULL,
        overridden INTEGER NOT NULL,
        PRIMARY KEY (at, zone)
    ) WITHOUT ROWID;
",
    // The EV charger's part of a sample. `ev_overridden` is NULL when no
    // charger was configured; the other columns are NULL when unknown.
    "
    ALTER TABLE samples ADD COLUMN ev_power_kw REAL;
    ALTER TABLE samples ADD COLUMN ev_offered_a REAL;
    ALTER TABLE samples ADD COLUMN ev_max_a REAL;
    ALTER TABLE samples ADD COLUMN ev_limit_a REAL;
    ALTER TABLE samples ADD COLUMN ev_overridden INTEGER;
",
    // One device list. Floors keep their rows under the same ids; stored
    // events' `zone` becomes `device`. The charger's data had no id: its sample columns move
    // to `legacy_charger_samples` and its settings stay, until `adopt_charger` gives them the
    // configured charger's id.
    "
    ALTER TABLE zones RENAME TO devices;
    ALTER TABLE devices RENAME COLUMN zone TO device;
    ALTER TABLE devices ADD COLUMN charger_current REAL;
    ALTER TABLE devices ADD COLUMN charger_at INTEGER;
    ALTER TABLE devices ADD COLUMN charger_until INTEGER;
    ALTER TABLE zone_hourly_energy RENAME TO device_hourly_energy;
    ALTER TABLE device_hourly_energy RENAME COLUMN zone TO device;
    CREATE TABLE device_samples (
        at INTEGER NOT NULL,
        device TEXT NOT NULL,
        idx INTEGER NOT NULL,
        kind TEXT NOT NULL,
        base REAL,
        reported REAL,
        decision REAL,
        power_kw REAL,
        offered_a REAL,
        max_a REAL,
        limit_a REAL,
        shed INTEGER NOT NULL,
        overridden INTEGER NOT NULL,
        PRIMARY KEY (at, device)
    ) WITHOUT ROWID;
    INSERT INTO device_samples
        SELECT at, zone, idx, 'floor', base, reported, decision, power_kw, NULL, NULL, NULL,
               shed, overridden
        FROM zone_samples;
    DROP TABLE zone_samples;
    CREATE TABLE legacy_charger_samples AS
        SELECT at, ev_power_kw, ev_offered_a, ev_max_a, ev_limit_a, ev_overridden
        FROM samples WHERE ev_overridden IS NOT NULL;
    ALTER TABLE samples DROP COLUMN ev_power_kw;
    ALTER TABLE samples DROP COLUMN ev_offered_a;
    ALTER TABLE samples DROP COLUMN ev_max_a;
    ALTER TABLE samples DROP COLUMN ev_limit_a;
    ALTER TABLE samples DROP COLUMN ev_overridden;
    UPDATE events SET json = json_remove(
            json_set(json, '$.kind.event.device', json_extract(json, '$.kind.event.zone')),
            '$.kind.event.zone')
        WHERE json_extract(json, '$.kind.event.zone') IS NOT NULL;
    UPDATE events SET json = json_remove(
            json_set(json, '$.kind.device', json_extract(json, '$.kind.zone')),
            '$.kind.zone')
        WHERE json_extract(json, '$.kind.zone') IS NOT NULL;
    ALTER TABLE events RENAME COLUMN zone TO device;
",
    // 5: house plans, every uploaded version as it was uploaded.
    "
    CREATE TABLE house_plans (
        id INTEGER PRIMARY KEY,
        at INTEGER NOT NULL,
        text TEXT NOT NULL
    );
",
    // 6: a heat pump's base learned from its remote. `base` holds its setpoint (NULL when
    // not heating), `heating` whether it heats, and `configured_base` the configured
    // setpoint it was learned under. Floors leave both new columns NULL.
    "
    ALTER TABLE devices ADD COLUMN heating INTEGER;
    ALTER TABLE devices ADD COLUMN configured_base REAL;
",
    // 7: floors and heat pumps are one kind, the heater.
    "
    UPDATE device_samples SET kind = 'heater' WHERE kind IN ('floor', 'heat_pump');
",
];

/// Event kinds that had no device before migration 4: the charger's.
const CHARGER_EVENTS: &str = "('charger_limit', 'charger_release', 'charger_override')";

/// How long samples are kept unless configured otherwise.
pub const DEFAULT_SAMPLE_RETENTION: SignedDuration = SignedDuration::from_hours(90 * 24);

/// At most one sample per this many seconds.
const SAMPLE_INTERVAL_SECS: i64 = 60;

/// Decides which statuses become samples, and when old ones are pruned.
#[derive(Debug)]
struct Sampler {
    retention: SignedDuration,
    last_minute: Option<i64>,
    last_prune_hour: Option<i64>,
}

impl Sampler {
    fn new() -> Self {
        Self {
            retention: DEFAULT_SAMPLE_RETENTION,
            last_minute: None,
            last_prune_hour: None,
        }
    }

    /// Records `status` if it is the first one in its minute; prunes on the first sample
    /// of each hour.
    fn record(&mut self, tx: &Transaction<'_>, status: &Status) -> Result<(), StoreError> {
        let at = status.at.as_second();
        let minute = at.div_euclid(SAMPLE_INTERVAL_SECS);
        if self.last_minute == Some(minute) {
            return Ok(());
        }
        insert_sample(tx, &Sample::of(status))?;
        self.last_minute = Some(minute);
        let hour = at.div_euclid(3600);
        if self.last_prune_hour != Some(hour) {
            let before = at.saturating_sub(self.retention.as_secs());
            tx.execute("DELETE FROM samples WHERE at < ?1", [before])?;
            tx.execute("DELETE FROM device_samples WHERE at < ?1", [before])?;
            self.last_prune_hour = Some(hour);
        }
        Ok(())
    }
}

/// One row of `device_samples`: every kind's columns, `NULL` where they don't apply.
#[derive(Debug, Default)]
struct DeviceRow {
    kind: &'static str,
    base: Option<f64>,
    reported: Option<f64>,
    decision: Option<f64>,
    power: Option<f64>,
    offered: Option<f64>,
    max: Option<f64>,
    limit: Option<f64>,
    shed: bool,
    overridden: bool,
}

impl DeviceRow {
    fn of(d: &SampleDetail) -> Self {
        match d {
            SampleDetail::Heater(h) => Self {
                kind: "heater",
                base: h.base.map(Celsius::value),
                reported: h.reported.map(Celsius::value),
                decision: h.decision.map(Celsius::value),
                power: h.power.map(Kw::value),
                shed: h.shed,
                overridden: h.overridden,
                ..Self::default()
            },
            SampleDetail::Charger(c) => Self {
                kind: "ev_charger",
                power: c.power.map(Kw::value),
                offered: c.offered.map(Ampere::value),
                max: c.max.map(Ampere::value),
                limit: c.limit.map(Ampere::value),
                shed: c.limit.is_some(),
                overridden: c.overridden,
                ..Self::default()
            },
            SampleDetail::Monitor(power) => Self {
                kind: "monitor",
                power: power.map(Kw::value),
                ..Self::default()
            },
        }
    }
}

fn insert_sample(tx: &Transaction<'_>, s: &Sample) -> Result<(), StoreError> {
    let at = s.at.as_second();
    tx.execute(
        "INSERT OR REPLACE INTO samples
         (at, mode, guard, power_kw, used_kwh, projected_kwh, allowed_kwh, limit_kwh)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            at,
            s.mode.as_str(),
            s.guard.as_str(),
            s.power.map(Kw::value),
            s.used.value(),
            s.projected.map(Kwh::value),
            s.allowed.value(),
            s.limit.value(),
        ],
    )?;
    for (idx, d) in (0_i64..).zip(&s.devices) {
        let r = DeviceRow::of(&d.detail);
        tx.execute(
            "INSERT OR REPLACE INTO device_samples
             (at, device, idx, kind, base, reported, decision, power_kw, offered_a, max_a,
              limit_a, shed, overridden)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                at,
                d.id.as_str(),
                idx,
                r.kind,
                r.base,
                r.reported,
                r.decision,
                r.power,
                r.offered,
                r.max,
                r.limit,
                r.shed,
                r.overridden
            ],
        )?;
    }
    Ok(())
}

/// What [`SqliteStore::adopt_charger`] moved to the charger's id.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Adopted {
    /// Minute samples.
    pub samples: usize,
    /// Events.
    pub events: usize,
    /// Settings (the last write and the shed permission).
    pub settings: usize,
}

/// A stored house plan: the uploaded `house.toml` text, as it was uploaded (the caller parses
/// it, so a plan stays readable when the format moves on).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredPlan {
    /// Increases with every upload.
    pub id: i64,
    /// When it was uploaded.
    pub at: Timestamp,
    /// The file's text.
    pub text: String,
}

/// The `SQLite` store.
#[derive(Debug)]
pub struct SqliteStore {
    conn: Connection,
    sampler: Sampler,
}

impl SqliteStore {
    /// Opens (creating if needed) and migrates a database file.
    pub fn open(path: &Path) -> Result<Self, StoreError> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    /// An empty in-memory database.
    pub fn open_in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self, StoreError> {
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch("CREATE TABLE IF NOT EXISTS schema_version (version INTEGER NOT NULL)")?;
        let found: i64 = first_value(&conn, "SELECT version FROM schema_version")?.unwrap_or(0);
        let known = i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX);
        if found > known {
            return Err(StoreError::Schema { found, known });
        }
        let tx = conn.transaction()?;
        for sql in MIGRATIONS.iter().skip(usize::try_from(found).unwrap_or(0)) {
            tx.execute_batch(sql)?;
        }
        tx.execute("DELETE FROM schema_version", [])?;
        tx.execute("INSERT INTO schema_version (version) VALUES (?1)", [known])?;
        tx.commit()?;
        Ok(Self {
            conn,
            sampler: Sampler::new(),
        })
    }

    /// Gives the charger's data from before migration 4 (which had no device id) to the
    /// configured `charger`: its minute samples, events, last write and shed permission.
    /// Without a charger nothing happens, and the data waits for one. Runs once at startup;
    /// a second run finds nothing left to move.
    pub fn adopt_charger(&mut self, charger: Option<&DeviceId>) -> Result<Adopted, StoreError> {
        let Some(id) = charger else {
            return Ok(Adopted::default());
        };
        let id = id.as_str();
        let tx = self.conn.transaction()?;
        let samples = tx.execute(
            "INSERT OR REPLACE INTO device_samples
             SELECT at, ?1,
                    coalesce((SELECT max(idx) + 1 FROM device_samples d WHERE d.at = l.at), 0),
                    'ev_charger', NULL, NULL, NULL, ev_power_kw, ev_offered_a, ev_max_a,
                    ev_limit_a, ev_limit_a IS NOT NULL, ev_overridden
             FROM legacy_charger_samples l
             WHERE at IN (SELECT at FROM samples)",
            [id],
        )?;
        tx.execute("DELETE FROM legacy_charger_samples", [])?;
        let events = tx.execute(
            &format!(
                "UPDATE events SET device = ?1, json = CASE kind
                     WHEN 'charger_override' THEN json_set(json, '$.kind.device', ?1)
                     ELSE json_set(json, '$.kind.event.device', ?1) END
                 WHERE device IS NULL AND kind IN {CHARGER_EVENTS}"
            ),
            [id],
        )?;
        let write: Option<String> = first_value(
            &tx,
            "SELECT value FROM settings WHERE key = 'charger_write'",
        )?;
        let write = write.as_deref().map(charger_write).transpose()?;
        let allowed: Option<String> = first_value(
            &tx,
            "SELECT value FROM settings WHERE key = 'charger_shed_allowed'",
        )?;
        let allowed = allowed.as_deref().map(flag).transpose()?;
        if let Some(w) = write {
            write_charger(&tx, id, Some(w))?;
        }
        if let Some(allowed) = allowed {
            upsert_device(&tx, id, "shed_allowed", &[&allowed])?;
        }
        let settings = tx.execute(
            "DELETE FROM settings WHERE key IN ('charger_write', 'charger_shed_allowed')",
            [],
        )?;
        tx.commit()?;
        Ok(Adopted {
            samples,
            events,
            settings,
        })
    }

    /// Keeps samples for `retention` instead of [`DEFAULT_SAMPLE_RETENTION`].
    #[must_use]
    pub fn with_sample_retention(mut self, retention: SignedDuration) -> Self {
        self.sampler.retention = retention;
        self
    }

    /// Stores a new version of the house plan; it becomes the latest.
    pub fn save_plan(&self, at: Timestamp, text: &str) -> Result<StoredPlan, StoreError> {
        self.conn.execute(
            "INSERT INTO house_plans (at, text) VALUES (?1, ?2)",
            params![at.as_second(), text],
        )?;
        Ok(StoredPlan {
            id: self.conn.last_insert_rowid(),
            at,
            text: text.to_owned(),
        })
    }

    /// The latest house plan, if one was ever saved.
    pub fn latest_plan(&self) -> Result<Option<StoredPlan>, StoreError> {
        let row = self
            .conn
            .query_row(
                "SELECT id, at, text FROM house_plans ORDER BY id DESC LIMIT 1",
                [],
                read_plan,
            )
            .optional()?;
        row.map(|(id, at, text)| {
            Ok(StoredPlan {
                id,
                at: timestamp(at)?,
                text,
            })
        })
        .transpose()
    }

    /// The schema version of the open database.
    pub fn schema_version(&self) -> Result<i64, StoreError> {
        Ok(self
            .conn
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))?)
    }

    /// Stored events (as JSON), newest first, optionally only those at or after `since`.
    pub fn events(
        &self,
        since: Option<Timestamp>,
        limit: usize,
    ) -> Result<Vec<serde_json::Value>, StoreError> {
        let since = since.map_or(i64::MIN, Timestamp::as_second);
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = self
            .conn
            .prepare("SELECT json FROM events WHERE at >= ?1 ORDER BY id DESC LIMIT ?2")?;
        let rows = stmt.query_map(params![since, limit], read_json)?;
        rows.map(parse_event).collect()
    }

    /// Stored events in `[from, to)` with their time, newest first, at most `limit` (so a cap
    /// drops the oldest).
    pub fn events_between(
        &self,
        from: Timestamp,
        to: Timestamp,
        limit: usize,
    ) -> Result<Vec<(Timestamp, serde_json::Value)>, StoreError> {
        self.events_matching(from, to, None, None, limit)
    }

    /// Like [`Self::events_between`], but only events of one of `kinds` (the indexed `kind`
    /// column: `shed`, `charger_limit`, `override`, …) and of `device`, where given.
    pub fn events_matching(
        &self,
        from: Timestamp,
        to: Timestamp,
        kinds: Option<&[&str]>,
        device: Option<&str>,
        limit: usize,
    ) -> Result<Vec<(Timestamp, serde_json::Value)>, StoreError> {
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        // `,shed,charger_limit,`: one parameter however many kinds.
        let kinds = kinds.map(|k| format!(",{},", k.join(",")));
        let mut stmt = self.conn.prepare(
            "SELECT at, json FROM events WHERE at >= ?1 AND at < ?2
             AND (?3 IS NULL OR instr(?3, ',' || kind || ',') > 0)
             AND (?4 IS NULL OR device = ?4)
             ORDER BY at DESC, id DESC LIMIT ?5",
        )?;
        let rows = stmt.query_map(
            params![from.as_second(), to.as_second(), kinds, device, limit],
            read_timed_json,
        )?;
        rows.map(timed_event).collect()
    }

    /// Hourly energy for hours starting in `[from, to)`, oldest first.
    pub fn hours(&self, from: Timestamp, to: Timestamp) -> Result<Vec<HourEnergy>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT hour_start_utc, kwh, quality FROM hourly_energy
             WHERE hour_start_utc >= ?1 AND hour_start_utc < ?2 ORDER BY hour_start_utc",
        )?;
        let rows = stmt.query_map(params![from.as_second(), to.as_second()], read_hour)?;
        rows.map(hour_energy).collect()
    }

    /// Samples taken in `[from, to)`, oldest first, each with its devices in status order.
    pub fn samples(&self, from: Timestamp, to: Timestamp) -> Result<Vec<Sample>, StoreError> {
        let range = params![from.as_second(), to.as_second()];
        let mut stmt = self.conn.prepare(
            "SELECT at, mode, guard, power_kw, used_kwh, projected_kwh, allowed_kwh, limit_kwh
             FROM samples WHERE at >= ?1 AND at < ?2 ORDER BY at",
        )?;
        let rows = stmt.query_map(range, SampleRow::read)?;
        let mut samples = rows
            .map(|row| row?.into_sample())
            .collect::<Result<Vec<_>, _>>()?;
        let mut stmt = self.conn.prepare(
            "SELECT at, device, kind, base, reported, decision, power_kw, offered_a, max_a,
                    limit_a, shed, overridden
             FROM device_samples WHERE at >= ?1 AND at < ?2 ORDER BY at, idx",
        )?;
        for row in stmt.query_map(range, DeviceSampleRow::read)? {
            let (at, device) = row?.into_device_sample()?;
            attach(&mut samples, at, device)?;
        }
        Ok(samples)
    }

    /// Hourly energy per device (from the devices' own counters) for hours starting in
    /// `[from, to)`.
    pub fn device_hours(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<(DeviceId, HourStart, Kwh)>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT device, hour_start_utc, kwh FROM device_hourly_energy
             WHERE hour_start_utc >= ?1 AND hour_start_utc < ?2 ORDER BY hour_start_utc, device",
        )?;
        let rows = stmt.query_map(params![from.as_second(), to.as_second()], read_device_hour)?;
        rows.map(|row| {
            let (device, hour, kwh) = row?;
            Ok((device_id(&device)?, hour_start(hour)?, Kwh::new(kwh)))
        })
        .collect()
    }

    /// Per heater and hour with samples in `[from, to)`: the minutes
    /// it was shed in Active mode and the minutes it was sampled (a sample is one minute),
    /// oldest hour first, then by id. Observe mode's would-be sheds don't count: they denied
    /// it nothing.
    pub fn shed_minutes(
        &self,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<(DeviceId, HourStart, u32, u32)>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT d.device, d.at / 3600 * 3600,
                    SUM(d.shed AND s.mode = 'active'), COUNT(*)
             FROM device_samples d JOIN samples s ON s.at = d.at
             WHERE d.kind = 'heater' AND d.at >= ?1 AND d.at < ?2
             GROUP BY d.device, d.at / 3600 ORDER BY 2, 1",
        )?;
        let rows = stmt.query_map(params![from.as_second(), to.as_second()], read_shed_hour)?;
        rows.map(shed_hour).collect()
    }

    /// Deletes events older than `before`. Returns how many were removed.
    pub fn prune_events(&mut self, before: Timestamp) -> Result<usize, StoreError> {
        Ok(self
            .conn
            .execute("DELETE FROM events WHERE at < ?1", [before.as_second()])?)
    }
}

impl Store for SqliteStore {
    fn load(&self, hours_since: Timestamp) -> Result<PersistedState, StoreError> {
        let mut state = PersistedState::default();

        let mut stmt = self.conn.prepare(
            "SELECT hour_start_utc, kwh, quality FROM hourly_energy WHERE hour_start_utc >= ?1",
        )?;
        let rows = stmt.query_map([hours_since.as_second()], read_hour)?;
        for row in rows {
            let e = hour_energy(row)?;
            state.hours.insert(e.hour, e);
        }

        let mode: Option<String> =
            first_value(&self.conn, "SELECT value FROM settings WHERE key = 'mode'")?;
        state.mode = mode
            .map(|m| Mode::parse(&m).ok_or_else(|| StoreError::Corrupt(format!("mode {m:?}"))))
            .transpose()?;

        let mut stmt = self.conn.prepare(
            "SELECT device, base, last_write, last_write_at, heating_kw, shed_allowed,
                    override_value, override_until, charger_current, charger_at, charger_until,
                    heating, configured_base
             FROM devices",
        )?;
        let rows = stmt.query_map([], DeviceStateRow::read)?;
        for row in rows {
            let (device, persisted) = row?.into_persisted()?;
            state.devices.insert(device, persisted);
        }
        Ok(state)
    }

    fn apply(&mut self, outputs: &[Output]) -> Result<(), StoreError> {
        let tx = self.conn.transaction()?;
        for o in outputs {
            if let Output::PublishStatus(status) = o {
                self.sampler.record(&tx, status)?;
            }
            apply_one(&tx, o)?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn upsert_device(
    tx: &Transaction<'_>,
    device: &str,
    sets: &str,
    values: &[&dyn rusqlite::ToSql],
) -> Result<(), StoreError> {
    let columns: Vec<&str> = sets.split(',').map(str::trim).collect();
    let placeholders: Vec<String> = (2..2 + columns.len()).map(|i| format!("?{i}")).collect();
    let updates: Vec<String> = columns
        .iter()
        .map(|c| format!("{c} = excluded.{c}"))
        .collect();
    let sql = format!(
        "INSERT INTO devices (device, {}) VALUES (?1, {}) ON CONFLICT (device) DO UPDATE SET {}",
        columns.join(", "),
        placeholders.join(", "),
        updates.join(", ")
    );
    let mut all: Vec<&dyn rusqlite::ToSql> = vec![&device];
    all.extend_from_slice(values);
    tx.execute(&sql, all.as_slice())?;
    Ok(())
}

fn write_charger(
    tx: &Transaction<'_>,
    device: &str,
    w: Option<ChargerWriteRecord>,
) -> Result<(), StoreError> {
    upsert_device(
        tx,
        device,
        "charger_current, charger_at, charger_until",
        &[
            &w.map(|w| w.current.value()),
            &w.map(|w| w.at.as_second()),
            &w.map(|w| w.until.as_second()),
        ],
    )
}

fn apply_one(tx: &Transaction<'_>, o: &Output) -> Result<(), StoreError> {
    match o {
        Output::PersistHour(e) => {
            tx.execute(
                "INSERT INTO hourly_energy (hour_start_utc, kwh, quality) VALUES (?1, ?2, ?3)
                 ON CONFLICT (hour_start_utc) DO UPDATE SET kwh = excluded.kwh, quality = excluded.quality",
                params![e.hour.start().as_second(), e.kwh.value(), quality_str(e.quality)],
            )?;
        }
        Output::PersistSetpointWrite { device, value, at } => {
            upsert_device(
                tx,
                device.as_str(),
                "last_write, last_write_at",
                &[&value.value(), &at.as_second()],
            )?;
        }
        Output::PersistBase { device, value } => {
            upsert_device(tx, device.as_str(), "base", &[&value.value()])?;
        }
        Output::PersistRemoteBase {
            device,
            base,
            configured,
        } => {
            let setpoint = base.setpoint().map(Celsius::value);
            upsert_device(
                tx,
                device.as_str(),
                "base, heating, configured_base",
                &[&setpoint, &setpoint.is_some(), &configured.value()],
            )?;
        }
        Output::PersistOverride { device, manual } => {
            let value = manual.map(|o| o.value.value());
            let until = manual.map(|o| o.until.as_second());
            upsert_device(
                tx,
                device.as_str(),
                "override_value, override_until",
                &[&value, &until],
            )?;
        }
        Output::PersistHeatingPower { device, heating_kw } => {
            upsert_device(tx, device.as_str(), "heating_kw", &[&heating_kw.value()])?;
        }
        Output::PersistShedAllowed { device, allowed } => {
            upsert_device(tx, device.as_str(), "shed_allowed", &[allowed])?;
        }
        Output::PersistChargerWrite { device, write } => {
            write_charger(tx, device.as_str(), *write)?;
        }
        Output::PersistDeviceHour { device, hour, kwh } => {
            tx.execute(
                "INSERT INTO device_hourly_energy (device, hour_start_utc, kwh) VALUES (?1, ?2, ?3)
                 ON CONFLICT (device, hour_start_utc) DO UPDATE SET kwh = excluded.kwh",
                params![device.as_str(), hour.start().as_second(), kwh.value()],
            )?;
        }
        Output::PersistMode(mode) => set_setting(tx, "mode", mode.as_str())?,
        Output::PersistEvent(e) => {
            let (kind, device) = event_index(e);
            // Serializing plain data structs to a String cannot fail.
            #[allow(clippy::expect_used)]
            let json = serde_json::to_string(e).expect("event serializes");
            tx.execute(
                "INSERT INTO events (at, kind, device, json) VALUES (?1, ?2, ?3, ?4)",
                params![e.at.as_second(), kind, device.map(DeviceId::as_str), json],
            )?;
        }
        Output::WriteSetpoint { .. }
        | Output::WouldWriteSetpoint { .. }
        | Output::WriteCharger { .. }
        | Output::WouldWriteCharger { .. }
        | Output::PublishStatus(_) => {}
    }
    Ok(())
}

/// Event kind name and device, for indexing.
fn event_index(e: &Event) -> (&'static str, Option<&DeviceId>) {
    match &e.kind {
        EventKind::Guard { event } => match event {
            GuardEvent::Shed { device, .. } => ("shed", Some(device)),
            GuardEvent::Release { device, .. } => ("release", Some(device)),
            GuardEvent::ChargerLimit { device, .. } => ("charger_limit", Some(device)),
            GuardEvent::ChargerRelease { device, .. } => ("charger_release", Some(device)),
            GuardEvent::LimitUnreachable { .. } => ("limit_unreachable", None),
        },
        EventKind::ChargerOverride { device, .. } => ("charger_override", Some(device)),
        EventKind::Override { device, .. } => ("override", Some(device)),
        EventKind::OverrideExpired { device } => ("override_expired", Some(device)),
        EventKind::RemoteSeen { device, .. } => ("remote_seen", Some(device)),
        EventKind::ModeChanged { .. } => ("mode_changed", None),
        EventKind::TierLost { .. } => ("tier_lost", None),
    }
}

struct DeviceStateRow {
    device: String,
    base: Option<f64>,
    last_write: Option<f64>,
    last_write_at: Option<i64>,
    heating_kw: Option<f64>,
    shed_allowed: Option<bool>,
    override_value: Option<f64>,
    override_until: Option<i64>,
    charger_current: Option<f64>,
    charger_at: Option<i64>,
    charger_until: Option<i64>,
    heating: Option<bool>,
    configured_base: Option<f64>,
}

impl DeviceStateRow {
    fn read(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            device: r.get(0)?,
            base: r.get(1)?,
            last_write: r.get(2)?,
            last_write_at: r.get(3)?,
            heating_kw: r.get(4)?,
            shed_allowed: r.get(5)?,
            override_value: r.get(6)?,
            override_until: r.get(7)?,
            charger_current: r.get(8)?,
            charger_at: r.get(9)?,
            charger_until: r.get(10)?,
            heating: r.get(11)?,
            configured_base: r.get(12)?,
        })
    }

    fn into_persisted(self) -> Result<(DeviceId, PersistedDevice), StoreError> {
        let last_write = match (self.last_write, self.last_write_at) {
            (Some(v), Some(at)) => Some((Celsius::new(v), timestamp(at)?)),
            _ => None,
        };
        let manual = match (self.override_value, self.override_until) {
            (Some(v), Some(until)) => Some(Override {
                value: Celsius::new(v),
                until: timestamp(until)?,
            }),
            _ => None,
        };
        let charger_write = match (self.charger_current, self.charger_at, self.charger_until) {
            (Some(current), Some(at), Some(until)) => Some(ChargerWriteRecord {
                current: Ampere::new(current),
                at: timestamp(at)?,
                until: timestamp(until)?,
            }),
            _ => None,
        };
        // A heat pump's base: its setpoint while heating, under the setpoint configured then.
        let (base, remote_base) = match (self.heating, self.configured_base) {
            (Some(heating), Some(configured)) => {
                let state = match (heating, self.base) {
                    (true, Some(v)) => HeatingState::Heating(Celsius::new(v)),
                    (true, None) => {
                        return Err(StoreError::Corrupt(format!(
                            "{}: heating without a setpoint",
                            self.device
                        )));
                    }
                    (false, _) => HeatingState::NotHeating,
                };
                (None, Some((state, Celsius::new(configured))))
            }
            _ => (self.base.map(Celsius::new), None),
        };
        Ok((
            device_id(&self.device)?,
            PersistedDevice {
                base,
                remote_base,
                last_write,
                heating_kw: self.heating_kw.map(Kw::new),
                shed_allowed: self.shed_allowed,
                manual,
                charger_write,
            },
        ))
    }
}

fn read_hour(r: &Row<'_>) -> rusqlite::Result<(i64, f64, String)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
}

fn hour_energy(row: rusqlite::Result<(i64, f64, String)>) -> Result<HourEnergy, StoreError> {
    let (hour, kwh, quality) = row?;
    Ok(HourEnergy {
        hour: hour_start(hour)?,
        kwh: Kwh::new(kwh),
        quality: parse_quality(&quality)?,
    })
}

fn read_json(r: &Row<'_>) -> rusqlite::Result<String> {
    r.get(0)
}

fn parse_event(json: rusqlite::Result<String>) -> Result<serde_json::Value, StoreError> {
    serde_json::from_str(&json?).map_err(|e| StoreError::Corrupt(format!("event json: {e}")))
}

fn read_timed_json(r: &Row<'_>) -> rusqlite::Result<(i64, String)> {
    Ok((r.get(0)?, r.get(1)?))
}

fn timed_event(
    row: rusqlite::Result<(i64, String)>,
) -> Result<(Timestamp, serde_json::Value), StoreError> {
    let (at, json) = row?;
    Ok((timestamp(at)?, parse_event(Ok(json))?))
}

struct SampleRow {
    at: i64,
    mode: String,
    guard: String,
    power: Option<f64>,
    used: f64,
    projected: Option<f64>,
    allowed: f64,
    limit: f64,
}

impl SampleRow {
    fn read(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            at: r.get(0)?,
            mode: r.get(1)?,
            guard: r.get(2)?,
            power: r.get(3)?,
            used: r.get(4)?,
            projected: r.get(5)?,
            allowed: r.get(6)?,
            limit: r.get(7)?,
        })
    }

    fn into_sample(self) -> Result<Sample, StoreError> {
        let mode = Mode::parse(&self.mode)
            .ok_or_else(|| StoreError::Corrupt(format!("mode {:?}", self.mode)))?;
        let guard = GuardStatus::parse(&self.guard)
            .ok_or_else(|| StoreError::Corrupt(format!("guard {:?}", self.guard)))?;
        Ok(Sample {
            at: timestamp(self.at)?,
            mode,
            guard,
            power: self.power.map(Kw::new),
            used: Kwh::new(self.used),
            projected: self.projected.map(Kwh::new),
            allowed: Kwh::new(self.allowed),
            limit: Kwh::new(self.limit),
            devices: Vec::new(),
        })
    }
}

struct DeviceSampleRow {
    at: i64,
    device: String,
    kind: String,
    base: Option<f64>,
    reported: Option<f64>,
    decision: Option<f64>,
    power: Option<f64>,
    offered: Option<f64>,
    max: Option<f64>,
    limit: Option<f64>,
    shed: bool,
    overridden: bool,
}

impl DeviceSampleRow {
    fn read(r: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            at: r.get(0)?,
            device: r.get(1)?,
            kind: r.get(2)?,
            base: r.get(3)?,
            reported: r.get(4)?,
            decision: r.get(5)?,
            power: r.get(6)?,
            offered: r.get(7)?,
            max: r.get(8)?,
            limit: r.get(9)?,
            shed: r.get(10)?,
            overridden: r.get(11)?,
        })
    }

    fn into_device_sample(self) -> Result<(i64, DeviceSample), StoreError> {
        let detail = match self.kind.as_str() {
            "heater" => SampleDetail::Heater(HeaterSample {
                base: self.base.map(Celsius::new),
                reported: self.reported.map(Celsius::new),
                decision: self.decision.map(Celsius::new),
                power: self.power.map(Kw::new),
                shed: self.shed,
                overridden: self.overridden,
            }),
            "ev_charger" => SampleDetail::Charger(ChargerSample {
                power: self.power.map(Kw::new),
                offered: self.offered.map(Ampere::new),
                max: self.max.map(Ampere::new),
                limit: self.limit.map(Ampere::new),
                overridden: self.overridden,
            }),
            "monitor" => SampleDetail::Monitor(self.power.map(Kw::new)),
            other => return Err(StoreError::Corrupt(format!("device kind {other:?}"))),
        };
        Ok((
            self.at,
            DeviceSample {
                id: device_id(&self.device)?,
                detail,
            },
        ))
    }
}

/// Adds a device's part to the sample taken at `at` (`samples` is sorted by time).
fn attach(samples: &mut [Sample], at: i64, device: DeviceSample) -> Result<(), StoreError> {
    let i = samples
        .binary_search_by_key(&at, |s| s.at.as_second())
        .map_err(|_| StoreError::Corrupt(format!("device sample at {at} has no sample")))?;
    samples[i].devices.push(device);
    Ok(())
}

fn read_device_hour(r: &Row<'_>) -> rusqlite::Result<(String, i64, f64)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
}

fn read_shed_hour(r: &Row<'_>) -> rusqlite::Result<(String, i64, u32, u32)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

fn shed_hour(
    row: rusqlite::Result<(String, i64, u32, u32)>,
) -> Result<(DeviceId, HourStart, u32, u32), StoreError> {
    let (device, hour, shed, sampled) = row?;
    Ok((device_id(&device)?, hour_start(hour)?, shed, sampled))
}

fn read_plan(r: &Row<'_>) -> rusqlite::Result<(i64, i64, String)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
}

fn timestamp(s: i64) -> Result<Timestamp, StoreError> {
    Timestamp::from_second(s).map_err(|e| StoreError::Corrupt(format!("timestamp {s}: {e}")))
}

fn hour_start(s: i64) -> Result<HourStart, StoreError> {
    Ok(HourStart::containing(timestamp(s)?))
}

/// The first column of the first row, if there is a row. A named function so the caller's `?`
/// shares a line with covered code (see the coverage note in CLAUDE.md).
fn first_value<T: FromSql>(conn: &Connection, sql: &str) -> rusqlite::Result<Option<T>> {
    conn.query_row(sql, [], |r| r.get(0)).optional()
}

fn set_setting(tx: &Transaction<'_>, key: &str, value: &str) -> Result<(), StoreError> {
    tx.execute(
        "INSERT INTO settings (key, value) VALUES (?1, ?2)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value",
        [key, value],
    )?;
    Ok(())
}

/// Parses the pre-migration-4 `charger_write` setting, `"<amps> <at> <until>"` (seconds
/// since the epoch).
fn charger_write(s: &str) -> Result<ChargerWriteRecord, StoreError> {
    let corrupt = || StoreError::Corrupt(format!("charger write {s:?}"));
    let mut parts = s.split(' ');
    let (Some(current), Some(at), Some(until), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(corrupt());
    };
    let current: f64 = current.parse().map_err(|_| corrupt())?;
    let at: i64 = at.parse().map_err(|_| corrupt())?;
    let until: i64 = until.parse().map_err(|_| corrupt())?;
    Ok(ChargerWriteRecord {
        current: Ampere::new(current),
        at: timestamp(at)?,
        until: timestamp(until)?,
    })
}

/// Parses the pre-migration-4 `charger_shed_allowed` setting.
fn flag(s: &str) -> Result<bool, StoreError> {
    match s {
        "1" => Ok(true),
        "0" => Ok(false),
        other => Err(StoreError::Corrupt(format!("flag {other:?}"))),
    }
}

fn device_id(s: &str) -> Result<DeviceId, StoreError> {
    DeviceId::new(s).map_err(|e| StoreError::Corrupt(format!("device id {e}")))
}

fn quality_str(q: Quality) -> &'static str {
    match q {
        Quality::Estimated => "estimated",
        Quality::Interpolated => "interpolated",
        Quality::Measured => "measured",
    }
}

fn parse_quality(s: &str) -> Result<Quality, StoreError> {
    match s {
        "estimated" => Ok(Quality::Estimated),
        "interpolated" => Ok(Quality::Interpolated),
        "measured" => Ok(Quality::Measured),
        other => Err(StoreError::Corrupt(format!("quality {other:?}"))),
    }
}

/// A store that keeps everything in memory (engine and app tests).
#[derive(Debug, Default, Clone)]
pub struct MemoryStore {
    /// Persisted state.
    pub state: PersistedState,
    /// Every event, oldest first.
    pub events: Vec<Event>,
}

impl Store for MemoryStore {
    fn load(&self, hours_since: Timestamp) -> Result<PersistedState, StoreError> {
        let mut state = self.state.clone();
        state.hours.retain(|h, _| h.start() >= hours_since);
        Ok(state)
    }

    fn apply(&mut self, outputs: &[Output]) -> Result<(), StoreError> {
        for o in outputs {
            self.state.apply(o);
            if let Output::PersistEvent(e) = o {
                self.events.push(e.clone());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use energybrain_core::charger::{
        ChargerReading, ChargerState, ChargerStatus, ChargerTarget, ChargerWrite,
    };
    use energybrain_core::energy::Freshness;
    use energybrain_core::guard::ReleaseReason;
    use energybrain_core::io::{HeaterStatus, fixtures};
    use energybrain_core::peaks::{HourLimit, LimitBasis};
    use energybrain_core::tariff::{Tier, TierIndex};
    use energybrain_core::units::Kr;

    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn zone(id: &str) -> DeviceId {
        DeviceId::new(id).unwrap()
    }

    fn hour(s: &str) -> HourStart {
        HourStart::containing(ts(s))
    }

    fn event(at: &str, kind: EventKind) -> Output {
        Output::PersistEvent(Event {
            at: ts(at),
            mode: Mode::Observe,
            kind,
        })
    }

    /// One of every state output, some of them twice to exercise upserts.
    fn state_outputs() -> Vec<Output> {
        let e = |h: &str, kwh: f64, quality| {
            Output::PersistHour(HourEnergy {
                hour: hour(h),
                kwh: Kwh::new(kwh),
                quality,
            })
        };
        vec![
            e("2026-10-31T12:00:00Z", 3.0, Quality::Measured),
            e("2026-11-15T17:00:00Z", 4.0, Quality::Estimated),
            e("2026-11-15T17:00:00Z", 4.2, Quality::Measured),
            e("2026-11-15T18:00:00Z", 2.0, Quality::Interpolated),
            Output::PersistBase {
                device: zone("bathroom"),
                value: Celsius::new(26.5),
            },
            Output::PersistSetpointWrite {
                device: zone("bathroom"),
                value: Celsius::new(22.5),
                at: ts("2026-11-15T17:20:00Z"),
            },
            Output::PersistHeatingPower {
                device: zone("bathroom"),
                heating_kw: Kw::new(1.45),
            },
            Output::PersistShedAllowed {
                device: zone("den"),
                allowed: false,
            },
            Output::PersistOverride {
                device: zone("hallway"),
                manual: Some(Override {
                    value: Celsius::new(24.0),
                    until: ts("2026-11-15T19:00:00Z"),
                }),
            },
            Output::PersistOverride {
                device: zone("basement"),
                manual: Some(Override {
                    value: Celsius::new(18.0),
                    until: ts("2026-11-15T19:00:00Z"),
                }),
            },
            Output::PersistOverride {
                device: zone("basement"),
                manual: None,
            },
            Output::PersistDeviceHour {
                device: zone("bathroom"),
                hour: hour("2026-11-15T17:00:00Z"),
                kwh: Kwh::new(1.2),
            },
            Output::PersistRemoteBase {
                device: zone("living_room"),
                base: HeatingState::Heating(Celsius::new(22.0)),
                configured: Celsius::new(24.0),
            },
            Output::PersistSetpointWrite {
                device: zone("living_room"),
                value: Celsius::new(18.0),
                at: ts("2026-11-15T17:20:00Z"),
            },
            Output::PersistRemoteBase {
                device: zone("bedroom"),
                base: HeatingState::Heating(Celsius::new(21.0)),
                configured: Celsius::new(21.0),
            },
            Output::PersistRemoteBase {
                device: zone("bedroom"),
                base: HeatingState::NotHeating,
                configured: Celsius::new(21.0),
            },
            Output::PersistMode(Mode::Observe),
            Output::PersistMode(Mode::Active),
            Output::PersistChargerWrite {
                device: zone("car"),
                write: Some(ChargerWriteRecord {
                    current: Ampere::new(7.0),
                    at: ts("2026-11-15T17:20:00Z"),
                    until: ts("2026-11-15T17:30:00Z"),
                }),
            },
            Output::PersistShedAllowed {
                device: zone("car"),
                allowed: false,
            },
        ]
    }

    fn event_outputs() -> Vec<Output> {
        vec![
            event(
                "2026-11-15T17:20:00Z",
                EventKind::Guard {
                    event: GuardEvent::Shed {
                        device: zone("bathroom"),
                        load: Kw::new(1.5),
                        projected: Kwh::new(5.2),
                        limit: Kwh::new(4.7),
                    },
                },
            ),
            event(
                "2026-11-15T17:40:00Z",
                EventKind::Guard {
                    event: GuardEvent::Release {
                        device: zone("bathroom"),
                        reason: ReleaseReason::BelowLimit,
                    },
                },
            ),
            event(
                "2026-11-15T17:41:00Z",
                EventKind::Guard {
                    event: GuardEvent::LimitUnreachable {
                        projected: Kwh::new(9.0),
                        limit: Kwh::new(4.7),
                        available: Kwh::ZERO,
                    },
                },
            ),
            event(
                "2026-11-15T17:42:00Z",
                EventKind::Override {
                    device: zone("hallway"),
                    value: Celsius::new(24.0),
                    until: ts("2026-11-15T19:00:00Z"),
                },
            ),
            event(
                "2026-11-15T17:43:00Z",
                EventKind::OverrideExpired {
                    device: zone("hallway"),
                },
            ),
            event(
                "2026-11-15T17:44:00Z",
                EventKind::ModeChanged {
                    from: Mode::Observe,
                    to: Mode::Active,
                },
            ),
            event(
                "2026-11-15T17:45:00Z",
                EventKind::Guard {
                    event: GuardEvent::ChargerLimit {
                        device: DeviceId::new("car").unwrap(),
                        current: Ampere::new(7.0),
                        saving: Kw::new(1.8),
                        projected: Kwh::new(5.5),
                        limit: Kwh::new(4.7),
                    },
                },
            ),
            event(
                "2026-11-15T17:46:00Z",
                EventKind::Guard {
                    event: GuardEvent::ChargerRelease {
                        device: DeviceId::new("car").unwrap(),
                        reason: ReleaseReason::BelowLimit,
                    },
                },
            ),
            event(
                "2026-11-15T17:47:00Z",
                EventKind::ChargerOverride {
                    device: DeviceId::new("car").unwrap(),
                    current: Ampere::new(8.0),
                    until: ts("2026-11-15T19:47:00Z"),
                },
            ),
            event(
                "2026-11-15T17:48:00Z",
                EventKind::RemoteSeen {
                    device: DeviceId::new("living_room").unwrap(),
                    setpoint: Some(Celsius::new(22.0)),
                },
            ),
            event(
                "2026-11-15T17:49:00Z",
                EventKind::TierLost {
                    from: Kw::new(5.0),
                    to: Kw::new(10.0),
                    floor_average: Kw::new(6.1),
                },
            ),
        ]
    }

    /// One of every output.
    fn outputs() -> Vec<Output> {
        let mut all = state_outputs();
        all.extend(event_outputs());
        all.extend([
            Output::WriteSetpoint {
                device: zone("bathroom"),
                value: Celsius::new(22.5),
                reasons: vec![],
            },
            Output::WouldWriteSetpoint {
                device: zone("bathroom"),
                value: Celsius::new(22.5),
                reasons: vec![],
            },
            Output::WriteCharger {
                device: DeviceId::new("car").unwrap(),
                write: ChargerWrite {
                    current: Ampere::new(7.0),
                    until: ts("2026-11-15T17:10:00Z"),
                },
                reason: String::new(),
            },
            Output::WouldWriteCharger {
                device: DeviceId::new("car").unwrap(),
                write: ChargerWrite {
                    current: Ampere::new(7.0),
                    until: ts("2026-11-15T17:10:00Z"),
                },
                reason: String::new(),
            },
        ]);
        all
    }

    #[test]
    fn a_released_charger_write_is_forgotten() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.apply(&state_outputs()).unwrap();
        let car = |s: &SqliteStore| s.load(ts(SINCE)).unwrap().devices[&zone("car")].clone();
        assert!(car(&s).charger_write.is_some());
        s.apply(&[Output::PersistChargerWrite {
            device: zone("car"),
            write: None,
        }])
        .unwrap();
        assert_eq!(car(&s).charger_write, None);
        assert_eq!(car(&s).shed_allowed, Some(false));
    }

    /// What the engine itself would hold after the same outputs.
    fn expected(since: Timestamp) -> PersistedState {
        let mut p = PersistedState::default();
        for o in outputs() {
            p.apply(&o);
        }
        p.hours.retain(|h, _| h.start() >= since);
        p
    }

    const SINCE: &str = "2026-11-01T00:00:00Z";

    #[test]
    fn sqlite_round_trip_matches_the_engines_own_view() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        assert_eq!(s.load(ts(SINCE)).unwrap(), PersistedState::default());
        s.apply(&outputs()).unwrap();
        let loaded = s.load(ts(SINCE)).unwrap();
        assert_eq!(loaded, expected(ts(SINCE)));
        assert_eq!(
            loaded.hours.len(),
            2,
            "the October hour is outside the window"
        );
        assert_eq!(loaded.devices[&zone("basement")].manual, None);
        let pump = &loaded.devices[&zone("living_room")];
        assert_eq!(
            (pump.base, pump.remote_base),
            (
                None,
                Some((
                    HeatingState::Heating(Celsius::new(22.0)),
                    Celsius::new(24.0)
                ))
            )
        );
        assert_eq!(
            loaded.devices[&zone("bedroom")].remote_base,
            Some((HeatingState::NotHeating, Celsius::new(21.0)))
        );
    }

    #[test]
    fn memory_store_matches_sqlite() {
        let mut m = MemoryStore::default();
        m.apply(&outputs()).unwrap();
        assert_eq!(m.load(ts(SINCE)).unwrap(), expected(ts(SINCE)));
        assert_eq!(m.events.len(), 11);
    }

    #[test]
    fn events_are_queryable_newest_first() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.apply(&outputs()).unwrap();
        let all = s.events(None, 100).unwrap();
        assert_eq!(all.len(), 11);
        assert_eq!(all[0]["kind"]["type"], "tier_lost");
        assert_eq!(all[10]["kind"]["event"]["type"], "shed");
        let recent = s.events(Some(ts("2026-11-15T17:42:00Z")), 2).unwrap();
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[1]["kind"]["type"], "remote_seen");
        let kinds: Vec<String> = s
            .conn
            .prepare("SELECT kind || ':' || coalesce(device, '-') FROM events ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            kinds,
            [
                "shed:bathroom",
                "release:bathroom",
                "limit_unreachable:-",
                "override:hallway",
                "override_expired:hallway",
                "mode_changed:-",
                "charger_limit:car",
                "charger_release:car",
                "charger_override:car",
                "remote_seen:living_room",
                "tier_lost:-"
            ]
        );
        assert_eq!(s.prune_events(ts("2026-11-15T17:42:00Z")).unwrap(), 3);
        assert_eq!(s.events(None, 100).unwrap().len(), 8);
    }

    #[test]
    fn zone_hours_are_queryable() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.apply(&outputs()).unwrap();
        assert_eq!(
            s.device_hours(ts(SINCE), ts("2026-11-16T00:00:00Z"))
                .unwrap(),
            [(
                zone("bathroom"),
                hour("2026-11-15T17:00:00Z"),
                Kwh::new(1.2)
            )]
        );
        assert_eq!(
            s.device_hours(ts(SINCE), ts("2026-11-15T17:00:00Z"))
                .unwrap(),
            []
        );
    }

    /// A status at `at` with one fully known zone and one that has reported nothing.
    fn status(at: &str) -> Status {
        let at = ts(at);

        Status {
            at,
            mode: Mode::Observe,
            guard: GuardStatus::Shedding,
            hour: HourStart::containing(at),
            used: Kwh::new(1.5),
            projected: Some(Kwh::new(5.2)),
            power: Some(Kw::new(6.1)),
            freshness: Freshness::Fresh,
            meter_last_seen: Some(at),
            limit: HourLimit {
                allowed: Kwh::new(5.0),
                effective: Kwh::new(4.7),
                basis: LimitBasis::TierBound,
            },
            top_days: vec![],
            top_average: Kw::ZERO,
            tier: Tier {
                index: TierIndex(1),
                from: Kw::new(2.0),
                to: Some(Kw::new(5.0)),
                price: Kr::new(250.0),
            },
            devices: vec![
                fixtures::heater(
                    "bathroom",
                    HeaterStatus {
                        base: Some(Celsius::new(26.5)),
                        reported: Some(Celsius::new(22.5)),
                        decision: Some(Celsius::new(22.5)),
                        shed: true,
                        override_until: Some(at),
                        power: Some(Kw::new(1.4)),
                        ..fixtures::heater_status()
                    },
                ),
                fixtures::heater("basement", fixtures::heater_status()),
            ],
        }
    }

    fn charger_status() -> ChargerStatus {
        ChargerStatus {
            freshness: Freshness::Fresh,
            available: true,
            reading: Some(ChargerReading {
                at: ts("2026-11-15T17:20:50Z"),
                state: ChargerState::Charging,
                power: Kw::new(2.3),
                session_energy: Some(Kwh::new(4.1)),
                limit: Some(Ampere::new(10.0)),
                ceiling: Some(Ampere::new(15.0)),
                offered: Some(Ampere::new(10.0)),
                reachable: true,
            }),
            limit: Some(ChargerTarget::Limit(Ampere::new(10.0))),
            shed_allowed: true,
            override_until: Some(ts("2026-11-15T19:00:00Z")),
        }
    }

    /// A version 2 database keeps its samples; they have no charger part.
    #[test]
    fn migration_3_adds_the_charger_to_old_samples() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v2.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version VALUES (2);",
            )
            .unwrap();
            for sql in &MIGRATIONS[..2] {
                tx.execute_batch(sql).unwrap();
            }
            tx.execute_batch(
                "INSERT INTO samples VALUES (1794848400, 'observe', 'idle', 6.1, 1, NULL, 5, 4.7)",
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let s = SqliteStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 7);
        let samples = s.samples(Timestamp::MIN, Timestamp::MAX).unwrap();
        assert_eq!(samples.len(), 1);
        assert_eq!(samples[0].power, Some(Kw::new(6.1)));
        assert_eq!(samples[0].devices, []);
    }

    /// Migration 7 gives floors' and heat pumps' samples the heater kind, and their state
    /// loads as it was.
    #[test]
    fn migration_7_makes_floors_and_heat_pumps_heaters() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v6.db");
        {
            let mut conn = Connection::open(&path).unwrap();
            let tx = conn.transaction().unwrap();
            tx.execute_batch(
                "CREATE TABLE schema_version (version INTEGER NOT NULL);
                 INSERT INTO schema_version VALUES (6);",
            )
            .unwrap();
            for sql in &MIGRATIONS[..6] {
                tx.execute_batch(sql).unwrap();
            }
            tx.execute_batch(
                "INSERT INTO samples VALUES (1794763200, 'active', 'shedding', 6.1, 1.5, 5.2, 5, 4.7);
                 INSERT INTO device_samples VALUES
                     (1794763200, 'bathroom', 0, 'floor', 26.5, 22.5, 22.5, 1.4, NULL, NULL, NULL, 1, 0),
                     (1794763200, 'heat_pump', 1, 'heat_pump', 24.0, NULL, 20.0, NULL, NULL, NULL, NULL, 1, 0);
                 INSERT INTO devices (device, base, heating, configured_base)
                     VALUES ('heat_pump', 22.0, 1, 24.0);",
            )
            .unwrap();
            tx.commit().unwrap();
        }
        let s = SqliteStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 7);
        let samples = s.samples(Timestamp::MIN, Timestamp::MAX).unwrap();
        let heaters: Vec<_> = samples[0]
            .heaters()
            .map(|(id, h)| (id.as_str(), *h))
            .collect();
        assert_eq!(
            heaters,
            [
                (
                    "bathroom",
                    HeaterSample {
                        base: Some(Celsius::new(26.5)),
                        reported: Some(Celsius::new(22.5)),
                        decision: Some(Celsius::new(22.5)),
                        power: Some(Kw::new(1.4)),
                        shed: true,
                        overridden: false,
                    }
                ),
                (
                    "heat_pump",
                    HeaterSample {
                        base: Some(Celsius::new(24.0)),
                        reported: None,
                        decision: Some(Celsius::new(20.0)),
                        power: None,
                        shed: true,
                        overridden: false,
                    }
                ),
            ]
        );
        let state = s.load(Timestamp::MIN).unwrap();
        assert_eq!(
            state.devices[&zone("heat_pump")].remote_base,
            Some((
                HeatingState::Heating(Celsius::new(22.0)),
                Celsius::new(24.0)
            ))
        );
    }

    /// A version 3 database (before the device list) with a little of everything, in the
    /// old shapes.
    fn v3_database(path: &Path) {
        let mut conn = Connection::open(path).unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute_batch(
            "CREATE TABLE schema_version (version INTEGER NOT NULL);
             INSERT INTO schema_version VALUES (3);",
        )
        .unwrap();
        for sql in &MIGRATIONS[..3] {
            tx.execute_batch(sql).unwrap();
        }
        let old_events = [
            (
                "shed",
                Some("bathroom"),
                r#"{"at":"2026-11-15T17:20:00Z","mode":"observe","kind":{"type":"guard","event":{"type":"shed","zone":"bathroom","load":{"value":1.5,"unit":"kW"},"projected":{"value":5.2,"unit":"kWh"},"limit":{"value":4.7,"unit":"kWh"}}}}"#,
            ),
            (
                "override",
                Some("hallway"),
                r#"{"at":"2026-11-15T17:21:00Z","mode":"active","kind":{"type":"override","zone":"hallway","setpoint":{"value":24.0,"unit":"°C"},"until":"2026-11-15T19:00:00Z"}}"#,
            ),
            (
                "charger_limit",
                None,
                r#"{"at":"2026-11-15T17:22:00Z","mode":"observe","kind":{"type":"guard","event":{"type":"charger_limit","current":{"value":7.0,"unit":"A"},"saving":{"value":1.8,"unit":"kW"},"projected":{"value":5.5,"unit":"kWh"},"limit":{"value":4.7,"unit":"kWh"}}}}"#,
            ),
            (
                "charger_override",
                None,
                r#"{"at":"2026-11-15T17:23:00Z","mode":"active","kind":{"type":"charger_override","current":{"value":8.0,"unit":"A"},"until":"2026-11-15T19:23:00Z"}}"#,
            ),
            (
                "mode_changed",
                None,
                r#"{"at":"2026-11-15T17:24:00Z","mode":"active","kind":{"type":"mode_changed","from":"observe","to":"active"}}"#,
            ),
        ];
        for (kind, zone, json) in old_events {
            tx.execute(
                "INSERT INTO events (at, kind, zone, json) VALUES (1794763200, ?1, ?2, ?3)",
                params![kind, zone, json],
            )
            .unwrap();
        }
        tx.execute_batch(
            "INSERT INTO hourly_energy VALUES (1794758400, 4.2, 'measured'), (1794762000, 3.9, 'interpolated');
             INSERT INTO zones VALUES ('bathroom', 26.5, 22.5, 1794763200, 1.45, 0, 27.0, 1794770400);
             INSERT INTO zones (zone, base) VALUES ('hallway', 22.0);
             INSERT INTO zone_hourly_energy VALUES ('bathroom', 1794758400, 1.2);
             INSERT INTO settings VALUES ('mode', 'active'), ('charger_write', '7 1794763200 1794763800'),
                 ('charger_shed_allowed', '0');
             INSERT INTO samples VALUES (1794763200, 'observe', 'shedding', 6.1, 1.5, 5.2, 5, 4.7, 2.3, 10, 15, 10, 1);
             INSERT INTO samples VALUES (1794763260, 'observe', 'idle', 3.0, 1.6, 4.0, 5, 4.7, NULL, NULL, NULL, NULL, NULL);
             INSERT INTO zone_samples VALUES (1794763200, 'bathroom', 0, 26.5, 22.5, 22.5, 1.4, 1, 0);
             INSERT INTO zone_samples VALUES (1794763260, 'bathroom', 0, 26.5, 26.5, 26.5, 1.4, 0, 0);",
        )
        .unwrap();
        tx.commit().unwrap();
    }

    /// Migration 4 keeps every floor's state and history under the same ids, renames the
    /// events' `zone`, and the adoption step gives the charger's data to the configured id.
    #[test]
    fn migration_4_and_the_charger_adoption() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("v3.db");
        v3_database(&path);
        let mut s = SqliteStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 7);
        // Without a charger configured, its old data waits.
        assert_eq!(s.adopt_charger(None).unwrap(), Adopted::default());
        let car = zone("car");
        assert_eq!(
            s.adopt_charger(Some(&car)).unwrap(),
            Adopted {
                samples: 1,
                events: 2,
                settings: 2,
            }
        );
        assert_eq!(s.adopt_charger(Some(&car)).unwrap(), Adopted::default());

        let state = s.load(ts(SINCE)).unwrap();
        assert_eq!(state.mode, Some(Mode::Active));
        assert_eq!(state.hours.len(), 2);
        assert_eq!(
            state.devices[&zone("bathroom")],
            PersistedDevice {
                base: Some(Celsius::new(26.5)),
                remote_base: None,
                last_write: Some((Celsius::new(22.5), ts("2026-11-15T17:20:00Z"))),
                heating_kw: Some(Kw::new(1.45)),
                shed_allowed: Some(false),
                manual: Some(Override {
                    value: Celsius::new(27.0),
                    until: ts("2026-11-15T19:20:00Z"),
                }),
                charger_write: None,
            }
        );
        assert_eq!(
            state.devices[&zone("hallway")].base,
            Some(Celsius::new(22.0))
        );
        assert_eq!(
            state.devices[&car],
            PersistedDevice {
                shed_allowed: Some(false),
                charger_write: Some(ChargerWriteRecord {
                    current: Ampere::new(7.0),
                    at: ts("2026-11-15T17:20:00Z"),
                    until: ts("2026-11-15T17:30:00Z"),
                }),
                ..PersistedDevice::default()
            }
        );
        assert_eq!(
            s.device_hours(Timestamp::MIN, Timestamp::MAX).unwrap(),
            [(
                zone("bathroom"),
                hour("2026-11-15T16:00:00Z"),
                Kwh::new(1.2)
            )]
        );

        let samples = s.samples(Timestamp::MIN, Timestamp::MAX).unwrap();
        assert_eq!(samples.len(), 2);
        assert_eq!(
            samples[0].devices,
            [
                DeviceSample {
                    id: zone("bathroom"),
                    detail: SampleDetail::Heater(HeaterSample {
                        base: Some(Celsius::new(26.5)),
                        reported: Some(Celsius::new(22.5)),
                        decision: Some(Celsius::new(22.5)),
                        power: Some(Kw::new(1.4)),
                        shed: true,
                        overridden: false,
                    }),
                },
                DeviceSample {
                    id: car.clone(),
                    detail: SampleDetail::Charger(ChargerSample {
                        power: Some(Kw::new(2.3)),
                        offered: Some(Ampere::new(10.0)),
                        max: Some(Ampere::new(15.0)),
                        limit: Some(Ampere::new(10.0)),
                        overridden: true,
                    }),
                },
            ]
        );
        assert_eq!(samples[1].devices.len(), 1, "no charger in that minute");

        assert_migrated_events(&s, &car);
    }

    /// After migration 4 and the adoption, every event reads as the engine writes it now.
    fn assert_migrated_events(s: &SqliteStore, car: &DeviceId) {
        let at = ts("2026-11-15T17:20:00Z");
        let expected: Vec<serde_json::Value> = [
            Event {
                at,
                mode: Mode::Observe,
                kind: EventKind::Guard {
                    event: GuardEvent::Shed {
                        device: zone("bathroom"),
                        load: Kw::new(1.5),
                        projected: Kwh::new(5.2),
                        limit: Kwh::new(4.7),
                    },
                },
            },
            Event {
                at: ts("2026-11-15T17:21:00Z"),
                mode: Mode::Active,
                kind: EventKind::Override {
                    device: zone("hallway"),
                    value: Celsius::new(24.0),
                    until: ts("2026-11-15T19:00:00Z"),
                },
            },
            Event {
                at: ts("2026-11-15T17:22:00Z"),
                mode: Mode::Observe,
                kind: EventKind::Guard {
                    event: GuardEvent::ChargerLimit {
                        device: car.clone(),
                        current: Ampere::new(7.0),
                        saving: Kw::new(1.8),
                        projected: Kwh::new(5.5),
                        limit: Kwh::new(4.7),
                    },
                },
            },
            Event {
                at: ts("2026-11-15T17:23:00Z"),
                mode: Mode::Active,
                kind: EventKind::ChargerOverride {
                    device: car.clone(),
                    current: Ampere::new(8.0),
                    until: ts("2026-11-15T19:23:00Z"),
                },
            },
            Event {
                at: ts("2026-11-15T17:24:00Z"),
                mode: Mode::Active,
                kind: EventKind::ModeChanged {
                    from: Mode::Observe,
                    to: Mode::Active,
                },
            },
        ]
        .iter()
        .rev()
        .map(|e| serde_json::to_value(e).unwrap())
        .collect();
        assert_eq!(s.events(None, 100).unwrap(), expected);
        let indexed: Vec<String> = s
            .conn
            .prepare("SELECT kind || ':' || coalesce(device, '-') FROM events ORDER BY id")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(
            indexed,
            [
                "shed:bathroom",
                "override:hallway",
                "charger_limit:car",
                "charger_override:car",
                "mode_changed:-"
            ]
        );
    }

    fn publish(s: &mut SqliteStore, statuses: &[Status]) {
        let out: Vec<Output> = statuses
            .iter()
            .map(|st| Output::PublishStatus(Box::new(st.clone())))
            .collect();
        s.apply(&out).unwrap();
    }

    fn sample_times(s: &SqliteStore) -> Vec<String> {
        s.samples(Timestamp::MIN, Timestamp::MAX)
            .unwrap()
            .iter()
            .map(|x| x.at.to_string())
            .collect()
    }

    #[test]
    fn the_first_status_of_each_minute_becomes_a_sample() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        let first = status("2026-11-15T17:20:05Z");
        let mut later = status("2026-11-15T17:21:00Z");
        later.mode = Mode::Active;
        later.guard = GuardStatus::Idle;
        later.power = None;
        later.projected = None;
        later.devices.reverse();
        later
            .devices
            .push(fixtures::charger("car", charger_status()));
        later
            .devices
            .push(fixtures::monitor("heat_pump", Some(0.9)));
        later.devices.push(fixtures::write_only(
            "living_room",
            HeaterStatus {
                decision: Some(Celsius::new(20.0)),
                shed: true,
                override_until: Some(ts("2026-11-15T19:00:00Z")),
                ..fixtures::write_only_status()
            },
        ));
        publish(
            &mut s,
            &[first.clone(), status("2026-11-15T17:20:55Z"), later.clone()],
        );
        let samples = s.samples(Timestamp::MIN, Timestamp::MAX).unwrap();
        assert_eq!(samples, [Sample::of(&first), Sample::of(&later)]);
        assert_eq!(samples[0].chargers().count(), 0, "no charger configured");
        assert_eq!(
            samples[1].chargers().next().map(|(_, c)| *c),
            Some(ChargerSample {
                power: Some(Kw::new(2.3)),
                offered: Some(Ampere::new(10.0)),
                max: Some(Ampere::new(15.0)),
                limit: Some(Ampere::new(10.0)),
                overridden: true,
            })
        );
        assert_eq!(
            samples[1].devices[0].id,
            zone("basement"),
            "status order kept"
        );
        assert_eq!(
            samples[1]
                .heaters()
                .find(|(id, _)| id.as_str() == "living_room")
                .map(|(_, h)| *h),
            Some(HeaterSample {
                base: Some(Celsius::new(24.0)),
                reported: None,
                decision: Some(Celsius::new(20.0)),
                power: None,
                shed: true,
                overridden: true,
            })
        );
        let range = s
            .samples(ts("2026-11-15T17:21:00Z"), ts("2026-11-15T17:22:00Z"))
            .unwrap();
        assert_eq!(range, [Sample::of(&later)]);
        // Other outputs leave the log alone; the memory store ignores statuses.
        s.apply(&outputs()).unwrap();
        assert_eq!(sample_times(&s).len(), 2);
        let mut m = MemoryStore::default();
        m.apply(&[Output::PublishStatus(Box::new(first))]).unwrap();
        assert_eq!(m.state, PersistedState::default());
    }

    #[test]
    fn shed_minutes_count_active_sheds_per_floor_and_hour() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        let at = |t: &str, mode: Mode| {
            let mut st = status(t);
            st.mode = mode;
            st.devices.push(fixtures::charger("car", charger_status()));
            st.devices.push(fixtures::write_only(
                "living_room",
                HeaterStatus {
                    shed: true,
                    ..fixtures::write_only_status()
                },
            ));
            st
        };
        publish(
            &mut s,
            &[
                // Observe mode: sampled, but nothing was denied.
                at("2026-11-15T16:58:00Z", Mode::Observe),
                at("2026-11-15T16:59:00Z", Mode::Active),
                at("2026-11-15T17:00:00Z", Mode::Active),
                at("2026-11-15T17:01:00Z", Mode::Active),
                // Outside the range.
                at("2026-11-15T18:00:00Z", Mode::Active),
            ],
        );
        let h = |t: &str| HourStart::containing(ts(t));
        assert_eq!(
            s.shed_minutes(ts("2026-11-15T16:00:00Z"), ts("2026-11-15T18:00:00Z"))
                .unwrap(),
            [
                (zone("basement"), h("2026-11-15T16:00:00Z"), 0, 2),
                (zone("bathroom"), h("2026-11-15T16:00:00Z"), 1, 2),
                (zone("living_room"), h("2026-11-15T16:00:00Z"), 1, 2),
                (zone("basement"), h("2026-11-15T17:00:00Z"), 0, 2),
                (zone("bathroom"), h("2026-11-15T17:00:00Z"), 2, 2),
                (zone("living_room"), h("2026-11-15T17:00:00Z"), 2, 2),
            ]
        );
    }

    #[test]
    fn samples_older_than_the_retention_are_pruned_once_an_hour() {
        let mut s = SqliteStore::open_in_memory()
            .unwrap()
            .with_sample_retention(SignedDuration::from_hours(24));
        publish(
            &mut s,
            &[
                status("2026-11-14T10:00:00Z"),
                status("2026-11-14T10:30:00Z"),
            ],
        );
        // 24 h later, in a new hour: only what is older than a day goes.
        publish(&mut s, &[status("2026-11-15T10:15:00Z")]);
        assert_eq!(
            sample_times(&s),
            ["2026-11-14T10:30:00Z", "2026-11-15T10:15:00Z"]
        );
        // Same hour: no pruning, even though 10:30 yesterday is now more than a day old.
        publish(&mut s, &[status("2026-11-15T10:45:00Z")]);
        assert_eq!(sample_times(&s).len(), 3);
        publish(&mut s, &[status("2026-11-15T11:00:00Z")]);
        assert_eq!(
            sample_times(&s),
            [
                "2026-11-15T10:15:00Z",
                "2026-11-15T10:45:00Z",
                "2026-11-15T11:00:00Z"
            ]
        );
        let zones: i64 = s
            .conn
            .query_row("SELECT count(*) FROM device_samples", [], |r| r.get(0))
            .unwrap();
        assert_eq!(zones, 6, "device parts are pruned with their samples");
    }

    #[test]
    fn hours_and_events_are_queryable_by_range() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.apply(&outputs()).unwrap();
        let hours = s
            .hours(ts("2026-11-15T17:00:00Z"), ts("2026-11-15T19:00:00Z"))
            .unwrap();
        assert_eq!(
            hours
                .iter()
                .map(|h| (h.hour, h.kwh, h.quality))
                .collect::<Vec<_>>(),
            [
                (
                    hour("2026-11-15T17:00:00Z"),
                    Kwh::new(4.2),
                    Quality::Measured
                ),
                (
                    hour("2026-11-15T18:00:00Z"),
                    Kwh::new(2.0),
                    Quality::Interpolated
                )
            ]
        );
        assert_eq!(
            s.hours(ts("2026-11-15T18:00:00Z"), ts("2026-11-15T18:00:00Z"))
                .unwrap(),
            []
        );
        let events = s
            .events_between(ts("2026-11-15T17:40:00Z"), ts("2026-11-15T17:43:00Z"), 100)
            .unwrap();
        let kinds: Vec<&str> = events
            .iter()
            .map(|(_, e)| e["kind"]["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            kinds,
            ["override", "guard", "guard"],
            "newest first, end excluded"
        );
        for (at, e) in &events {
            assert_eq!(e["at"], at.to_string(), "the time is the event's own");
        }
        let (at, newest) = &s.events_between(Timestamp::MIN, Timestamp::MAX, 1).unwrap()[0];
        assert_eq!(newest["at"], at.to_string(), "a cap keeps the newest");
        assert!(*at > ts("2026-11-15T17:43:00Z"));
    }

    #[test]
    fn events_can_be_filtered_by_kind_and_device() {
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.apply(&outputs()).unwrap();
        let found = |kinds: Option<&[&str]>, device: Option<&str>| -> Vec<String> {
            s.events_matching(Timestamp::MIN, Timestamp::MAX, kinds, device, 100)
                .unwrap()
                .iter()
                .map(|(_, e)| {
                    let k = &e["kind"];
                    k["event"]["type"]
                        .as_str()
                        .or(k["type"].as_str())
                        .unwrap()
                        .to_owned()
                })
                .collect()
        };
        assert_eq!(
            found(Some(&["shed", "charger_limit"]), None),
            ["charger_limit", "shed"]
        );
        assert_eq!(
            found(None, Some("hallway")),
            ["override_expired", "override"]
        );
        assert_eq!(
            found(Some(&["override", "charger_override"]), Some("car")),
            ["charger_override"]
        );
        // A kind is matched whole, not as part of another.
        assert_eq!(found(Some(&["override"]), None), ["override"]);
        assert_eq!(found(Some(&[]), None), Vec::<String>::new());
        assert_eq!(found(None, None).len(), 11);
        assert_eq!(found(Some(&["tier_lost"]), None), ["tier_lost"]);
    }

    #[test]
    fn file_database_survives_reopening_and_migrates_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("eb.db");
        {
            let mut s = SqliteStore::open(&path).unwrap();
            assert_eq!(s.schema_version().unwrap(), 7);
            s.apply(&outputs()).unwrap();
        }
        let s = SqliteStore::open(&path).unwrap();
        assert_eq!(s.schema_version().unwrap(), 7);
        assert_eq!(s.load(ts(SINCE)).unwrap(), expected(ts(SINCE)));
    }

    #[test]
    fn house_plans_keep_every_version() {
        let s = SqliteStore::open_in_memory().unwrap();
        assert_eq!(s.latest_plan().unwrap(), None);
        let first = s
            .save_plan(ts("2026-11-28T10:00:00Z"), "version = 1")
            .unwrap();
        let second = s
            .save_plan(ts("2026-11-28T11:00:00Z"), "version = 1 # b")
            .unwrap();
        assert!(second.id > first.id);
        assert_eq!(s.latest_plan().unwrap(), Some(second));
        let n: i64 = first_value(&s.conn, "SELECT count(*) FROM house_plans")
            .unwrap()
            .unwrap();
        assert_eq!(n, 2);
        // A corrupt time is reported; a missing table fails both calls.
        s.conn
            .execute("UPDATE house_plans SET at = ?1", [i64::MAX])
            .unwrap();
        assert!(matches!(s.latest_plan(), Err(StoreError::Corrupt(_))));
        s.conn.execute_batch("DROP TABLE house_plans").unwrap();
        assert!(s.latest_plan().is_err());
        assert!(s.save_plan(ts("2026-11-28T12:00:00Z"), "").is_err());
    }

    #[test]
    fn newer_schema_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("future.db");
        drop(SqliteStore::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        conn.execute("UPDATE schema_version SET version = 99", [])
            .unwrap();
        drop(conn);
        let err = SqliteStore::open(&path).unwrap_err();
        assert_eq!(
            err.to_string(),
            "database schema version 99 is newer than this build knows (7)"
        );
    }

    #[test]
    fn every_quality_round_trips() {
        for q in [Quality::Estimated, Quality::Interpolated, Quality::Measured] {
            assert_eq!(parse_quality(quality_str(q)).unwrap(), q);
        }
    }

    #[test]
    fn corrupt_legacy_charger_settings_are_reported_on_adoption() {
        let car = zone("car");
        let corrupt = |sql: &str| {
            let mut s = SqliteStore::open_in_memory().unwrap();
            s.conn.execute_batch(sql).unwrap();
            s.adopt_charger(Some(&car)).unwrap_err().to_string()
        };
        for bad in ["", "7 1", "7 1 2 3", "x 1 2", "7 x 2", "7 1 x"] {
            assert_eq!(
                corrupt(&format!(
                    "INSERT INTO settings VALUES ('charger_write', '{bad}')"
                )),
                format!("corrupt store: charger write {bad:?}")
            );
        }
        assert!(
            corrupt("INSERT INTO settings VALUES ('charger_write', '7 1 9223372036854775807')")
                .starts_with("corrupt store: timestamp")
        );
        assert_eq!(
            corrupt("INSERT INTO settings VALUES ('charger_shed_allowed', 'yes')"),
            "corrupt store: flag \"yes\""
        );
        let s = SqliteStore::open_in_memory().unwrap();
        s.conn
            .execute_batch("INSERT INTO devices (device, charger_current, charger_at, charger_until) VALUES ('car', 7, 1, 9223372036854775807)")
            .unwrap();
        assert!(
            s.load(ts(SINCE))
                .unwrap_err()
                .to_string()
                .starts_with("corrupt store: timestamp")
        );
        // A broken database fails at every step.
        for table in [
            "legacy_charger_samples",
            "device_samples",
            "events",
            "settings",
        ] {
            let mut s = SqliteStore::open_in_memory().unwrap();
            s.conn
                .execute_batch(&format!("DROP TABLE {table}"))
                .unwrap();
            assert!(s.adopt_charger(Some(&car)).is_err(), "{table}");
        }
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.conn
            .execute_batch(
                "INSERT INTO settings VALUES ('charger_shed_allowed', '1'); DROP TABLE devices",
            )
            .unwrap();
        assert!(s.adopt_charger(Some(&car)).is_err());
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.conn
            .execute_batch(
                "INSERT INTO settings VALUES ('charger_write', '7 1 2'); DROP TABLE devices",
            )
            .unwrap();
        assert!(s.adopt_charger(Some(&car)).is_err());
    }

    #[test]
    fn a_heating_heat_pump_without_a_setpoint_is_corrupt() {
        let s = SqliteStore::open_in_memory().unwrap();
        s.conn
            .execute_batch(
                "INSERT INTO devices (device, heating, configured_base) VALUES ('living_room', 1, 24)",
            )
            .unwrap();
        assert_eq!(
            s.load(ts(SINCE)).unwrap_err().to_string(),
            "corrupt store: living_room: heating without a setpoint"
        );
    }

    #[test]
    fn corrupt_rows_are_reported() {
        let corrupt = |sql: &str| {
            let s = SqliteStore::open_in_memory().unwrap();
            s.conn.execute_batch(sql).unwrap();
            s.load(ts(SINCE)).unwrap_err().to_string()
        };
        assert_eq!(
            corrupt("INSERT INTO hourly_energy VALUES (1794848400, 1.0, 'guessed')"),
            "corrupt store: quality \"guessed\""
        );
        assert_eq!(
            corrupt("INSERT INTO settings VALUES ('mode', 'turbo')"),
            "corrupt store: mode \"turbo\""
        );
        assert!(
            corrupt("INSERT INTO devices (device) VALUES ('Bad Zone')")
                .starts_with("corrupt store: device id")
        );
        assert!(corrupt("INSERT INTO devices (device, last_write, last_write_at) VALUES ('bathroom', 1, 9223372036854775807)")
            .starts_with("corrupt store: timestamp"));
        assert!(
            corrupt("INSERT INTO hourly_energy VALUES (9223372036854775807, 1.0, 'measured')")
                .starts_with("corrupt store: timestamp")
        );
        assert!(corrupt("INSERT INTO devices (device, override_value, override_until) VALUES ('bathroom', 1, 9223372036854775807)")
            .starts_with("corrupt store: timestamp"));
        assert!(
            corrupt("INSERT INTO hourly_energy VALUES (1794848400, 'x', 'measured')")
                .starts_with("sqlite: ")
        );

        let s = SqliteStore::open_in_memory().unwrap();
        s.conn
            .execute_batch("INSERT INTO events (at, kind, json) VALUES (0, 'x', 'not json')")
            .unwrap();
        assert!(
            s.events(None, 1)
                .unwrap_err()
                .to_string()
                .starts_with("corrupt store: event json")
        );
        s.conn
            .execute_batch("INSERT INTO device_hourly_energy VALUES ('Bad Zone', 1794848400, 1.0)")
            .unwrap();
        assert!(s.device_hours(Timestamp::MIN, Timestamp::MAX).is_err());
        s.conn
            .execute_batch("INSERT INTO hourly_energy VALUES (1794848400, 1.0, 'guessed')")
            .unwrap();
        assert!(s.hours(Timestamp::MIN, Timestamp::MAX).is_err());

        let corrupt_sample = |sql: &str| {
            let s = SqliteStore::open_in_memory().unwrap();
            s.conn.execute_batch(sql).unwrap();
            s.samples(Timestamp::MIN, Timestamp::MAX)
                .unwrap_err()
                .to_string()
        };
        let sample = |mode: &str, guard: &str| {
            format!(
                "INSERT INTO samples VALUES (1794848400, '{mode}', '{guard}', NULL, 1, NULL, 5, 4.7);"
            )
        };
        assert_eq!(
            corrupt_sample(&sample("turbo", "idle")),
            "corrupt store: mode \"turbo\""
        );
        assert_eq!(
            corrupt_sample(&sample("observe", "busy")),
            "corrupt store: guard \"busy\""
        );
        assert!(corrupt_sample(&format!(
            "{} INSERT INTO device_samples VALUES (1794848400, 'Bad Zone', 0, 'heater', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0)",
            sample("observe", "idle")
        ))
        .starts_with("corrupt store: device id"));
        assert_eq!(
            corrupt_sample(&format!(
                "{} INSERT INTO device_samples VALUES (1794848460, 'bathroom', 0, 'heater', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0)",
                sample("observe", "idle")
            )),
            "corrupt store: device sample at 1794848460 has no sample"
        );
        assert_eq!(
            corrupt_sample(&format!(
                "{} INSERT INTO device_samples VALUES (1794848400, 'bathroom', 0, 'sauna', NULL, NULL, NULL, NULL, NULL, NULL, NULL, 0, 0)",
                sample("observe", "idle")
            )),
            "corrupt store: device kind \"sauna\""
        );
        assert!(corrupt_sample(&format!(
            "{} INSERT INTO device_samples VALUES (1794848400, 'bathroom', 0, 'floor', 'x', NULL, NULL, NULL, NULL, NULL, NULL, 0, 0)",
            sample("observe", "idle")
        ))
        .starts_with("sqlite: "));
        assert!(corrupt_sample(
            "INSERT INTO samples VALUES (1794848400, 'observe', 'idle', NULL, 'x', NULL, 5, 4.7)"
        )
        .starts_with("sqlite: "));
    }

    #[test]
    fn failing_sqlite_calls_surface_as_errors() {
        // A directory cannot be opened as a database.
        let dir = tempfile::tempdir().unwrap();
        assert!(
            SqliteStore::open(dir.path())
                .unwrap_err()
                .to_string()
                .starts_with("sqlite: ")
        );
        // Only the devices table missing: load fails at that step.
        let s = SqliteStore::open_in_memory().unwrap();
        s.conn.execute_batch("DROP TABLE devices").unwrap();
        assert!(
            s.load(ts(SINCE))
                .unwrap_err()
                .to_string()
                .contains("devices")
        );
        // A dropped table makes every statement fail.
        let mut s = SqliteStore::open_in_memory().unwrap();
        s.conn.execute_batch("DROP TABLE devices; DROP TABLE events; DROP TABLE device_hourly_energy; DROP TABLE hourly_energy; DROP TABLE settings").unwrap();
        for o in outputs() {
            let ignored = matches!(
                o,
                Output::WriteSetpoint { .. }
                    | Output::WouldWriteSetpoint { .. }
                    | Output::WriteCharger { .. }
                    | Output::WouldWriteCharger { .. }
                    | Output::PublishStatus(_)
            );
            assert_eq!(s.apply(&[o]).is_err(), !ignored);
        }
        assert!(
            s.apply(&[Output::PersistChargerWrite {
                device: zone("car"),
                write: None,
            }])
            .is_err()
        );
        assert!(s.load(ts(SINCE)).is_err());
        assert!(s.events(None, 1).is_err());
        assert!(s.device_hours(Timestamp::MIN, Timestamp::MAX).is_err());
        assert!(s.hours(Timestamp::MIN, Timestamp::MAX).is_err());
        assert!(s.events_between(Timestamp::MIN, Timestamp::MAX, 1).is_err());
        assert!(s.prune_events(ts(SINCE)).is_err());
        s.conn.execute_batch("DROP TABLE schema_version").unwrap();
        assert!(s.schema_version().is_err());
    }

    #[test]
    fn failing_sample_writes_and_reads_surface_as_errors() {
        let failing = |drop: &str, st: Status| {
            let mut s = SqliteStore::open_in_memory().unwrap();
            s.conn.execute_batch(drop).unwrap();
            let write = s.apply(&[Output::PublishStatus(Box::new(st))]).is_err();
            let read = s.samples(Timestamp::MIN, Timestamp::MAX).is_err();
            (write, read)
        };
        let st = status("2026-11-15T17:20:00Z");
        assert_eq!(failing("DROP TABLE samples", st.clone()), (true, true));
        assert_eq!(
            failing("DROP TABLE device_samples", st.clone()),
            (true, true)
        );
        // Without zones the insert succeeds and pruning trips over the missing table.
        let no_zones = Status {
            devices: vec![],
            ..st
        };
        assert_eq!(failing("DROP TABLE device_samples", no_zones), (true, true));
    }

    #[test]
    fn failing_shed_minutes_surface_as_errors() {
        let s = SqliteStore::open_in_memory().unwrap();
        s.conn
            .execute_batch(
                "INSERT INTO samples VALUES (1794848400, 'active', 'idle', NULL, 1, NULL, 5, 4.7);
                 INSERT INTO device_samples VALUES (1794848400, 'Bad Zone', 0, 'heater', NULL,
                     NULL, NULL, NULL, NULL, NULL, NULL, 1, 0);",
            )
            .unwrap();
        let read = || s.shed_minutes(Timestamp::MIN, Timestamp::MAX);
        assert!(
            read()
                .unwrap_err()
                .to_string()
                .starts_with("corrupt store: device id")
        );
        s.conn.execute_batch("DROP TABLE device_samples").unwrap();
        assert!(read().is_err());
    }
}
