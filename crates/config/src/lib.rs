//! TOML configuration → validated, typed configuration.
//!
//! Devices are one `[[device]]` list: each has a `kind` (what it is: its keys sit on the
//! device). A floor's, a heat pump's and a monitor's properties are mapped to MQTT topics,
//! each in a sub-table named after the property ([`mapping`]); a charger is reached through a
//! driver, whose keys sit in a sub-table named after it (`[device.easee]`). Unknown keys, a
//! property or driver that doesn't fit the kind and a misplaced key are parse errors naming
//! the key.
//!
//! Parsing is pure ([`parse`]); [`load`] adds reading the file. Environment variables are
//! passed in as a lookup function so tests stay hermetic. Every validation error names the
//! offending key.

use std::collections::BTreeSet;
use std::fmt;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use energybrain_core::charger::ChargerConfig;
use energybrain_core::device::DeviceConfig;
use energybrain_core::energy::MeterConfig;
use energybrain_core::engine::EngineConfig;
use energybrain_core::floor::{FloorConfig, FloorSettings};
use energybrain_core::guard::GuardConfig;
use energybrain_core::heat_pump::{HeatPumpConfig, HeatPumpSettings};
use energybrain_core::ids::DeviceId;
use energybrain_core::monitor::MonitorConfig;
use energybrain_core::tariff::{CapacityTariff, Step, TariffError};
use energybrain_core::time::LocalCalendar;
use energybrain_core::units::{Ampere, Celsius, CelsiusDelta, Kr, Kw, Kwh, Volt};
use energybrain_house::{Placement, Point, RoomId};
use jiff::SignedDuration;
use jiff::tz::TimeZone;
use serde::Deserialize;

pub mod mapping;

pub use mapping::{
    Availability, ChargerRead, ChargerTopics, Condition, Field, Get, JsonPath, Read, Reading,
    Scalar, Set, Unit,
};
use mapping::{RawAvailability, RawChargerReading, RawGet, RawGetSet, RawRemote, RawSet};

/// Environment variable overriding `mqtt.username`.
pub const ENV_MQTT_USERNAME: &str = "ENERGYBRAIN_MQTT_USERNAME";
/// Environment variable overriding `mqtt.password`.
pub const ENV_MQTT_PASSWORD: &str = "ENERGYBRAIN_MQTT_PASSWORD";
/// Environment variable overriding the `easee` driver's `username` (the Easee account).
pub const ENV_EASEE_USERNAME: &str = "ENERGYBRAIN_EASEE_USERNAME";
/// Environment variable overriding the `easee` driver's `password`.
pub const ENV_EASEE_PASSWORD: &str = "ENERGYBRAIN_EASEE_PASSWORD";

/// Why the configuration was rejected.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("cannot read {path}: {source}")]
    Read {
        /// The file.
        path: PathBuf,
        /// The I/O error.
        source: std::io::Error,
    },
    /// Not valid TOML, or a key has the wrong type or is unknown.
    #[error("{0}")]
    Parse(#[from] toml::de::Error),
    /// A value is out of range or inconsistent.
    #[error("{key}: {reason}")]
    Invalid {
        /// Dotted path of the offending key.
        key: String,
        /// What is wrong.
        reason: String,
    },
}

fn invalid(key: impl Into<String>, reason: impl Into<String>) -> ConfigError {
    ConfigError::Invalid {
        key: key.into(),
        reason: reason.into(),
    }
}

/// Broker connection settings.
#[derive(Clone, PartialEq, Eq)]
pub struct MqttConfig {
    /// Broker host.
    pub host: String,
    /// Broker port.
    pub port: u16,
    /// MQTT client id.
    pub client_id: String,
    /// Keep-alive interval.
    pub keep_alive: SignedDuration,
    /// User name, if the broker needs one.
    pub username: Option<String>,
    /// Password, if the broker needs one.
    pub password: Option<String>,
}

impl fmt::Debug for MqttConfig {
    /// Never prints the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MqttConfig")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("client_id", &self.client_id)
            .field("keep_alive", &self.keep_alive)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

/// How to reach the EV charger through Easee's cloud API.
#[derive(Clone, PartialEq, Eq)]
pub struct EaseeConfig {
    /// The charger's device id.
    pub device: DeviceId,
    /// The charger's serial number (Easee's charger id).
    pub serial: String,
    /// Easee account user name (phone number or e-mail).
    pub username: String,
    /// Easee account password.
    pub password: String,
    /// API base URL, without a trailing slash.
    pub api_url: String,
    /// How often the charger is polled.
    pub poll_interval: SignedDuration,
}

impl fmt::Debug for EaseeConfig {
    /// Never prints the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EaseeConfig")
            .field("device", &self.device)
            .field("serial", &self.serial)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("api_url", &self.api_url)
            .field("poll_interval", &self.poll_interval)
            .finish()
    }
}

/// MQTT topics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TopicConfig {
    /// HAN frames.
    pub meter: String,
    /// Prefix for our own status and control topics.
    pub prefix: String,
    /// Every mapped property that is read, in configuration order.
    pub reads: Vec<Read>,
    /// Where each floor's setpoint is written, in configuration order.
    pub setpoints: Vec<(DeviceId, Set)>,
    /// Where each heat pump's command is written, in configuration order.
    pub commands: Vec<(DeviceId, Set)>,
    /// Every charger mapped to MQTT (not on the Easee driver), in configuration order.
    pub chargers: Vec<ChargerTopics>,
    /// Every device that can be shed, in configuration order: each gets
    /// `<prefix>/device/<id>/shed` and `<prefix>/device/<id>/shed_allowed` (+ `/set`).
    pub sheddable: Vec<DeviceId>,
}

/// The validated configuration.
#[derive(Debug, Clone)]
pub struct Config {
    /// Broker.
    pub mqtt: MqttConfig,
    /// Topics.
    pub topics: TopicConfig,
    /// HTTP listen address.
    pub http_listen: SocketAddr,
    /// `Host` names (or `host:port`) the MCP endpoint answers to; empty means any.
    pub mcp_allowed_hosts: Vec<String>,
    /// SQLite database file.
    pub store_path: PathBuf,
    /// How long the 1-minute samples for the history graphs are kept.
    pub sample_retention: SignedDuration,
    /// Everything the engine needs.
    pub engine: EngineConfig,
    /// The Easee charger's API settings, if a charger uses the Easee driver (its `ev_charger` device in
    /// `engine.devices` holds the guard's side).
    pub easee: Option<EaseeConfig>,
    /// Where devices are drawn on the house plan (their `room`/`position` keys), in
    /// configuration order. Presentation only: the engine never sees it.
    pub placements: Vec<Placement>,
}

impl Config {
    /// The charger, when exactly one is configured: the store's data from before chargers had
    /// ids can only be given to a charger that is the only one.
    pub fn only_charger(&self) -> Option<&DeviceId> {
        let mut chargers = self
            .engine
            .devices
            .iter()
            .filter_map(DeviceConfig::as_charger);
        match (chargers.next(), chargers.next()) {
            (Some(c), None) => Some(&c.id),
            _ => None,
        }
    }
}

/// Reads and validates a configuration file.
pub fn load(path: &Path, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_owned(),
        source,
    })?;
    parse(&text, env)
}

/// Parses and validates configuration text.
pub fn parse(text: &str, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
    let raw: Raw = toml::from_str(text)?;
    raw.validate(env)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    #[serde(default = "default_timezone")]
    timezone: String,
    mqtt: RawMqtt,
    #[serde(default)]
    http: RawHttp,
    #[serde(default)]
    store: RawStore,
    meter: RawMeter,
    tariff: RawTariff,
    #[serde(default)]
    guard: RawGuard,
    #[serde(default, rename = "device")]
    devices: Vec<RawDevice>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawGuard {
    release_margin_kwh: f64,
    restore_stagger_minutes: u32,
}

impl Default for RawGuard {
    fn default() -> Self {
        Self {
            release_margin_kwh: 0.3,
            restore_stagger_minutes: 2,
        }
    }
}

/// One `[[device]]`, by its `kind`.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum RawDevice {
    Floor(RawFloor),
    HeatPump(RawHeatPump),
    EvCharger(Box<RawCharger>),
    Monitor(RawMonitor),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMonitor {
    id: String,
    name: Option<String>,
    room: Option<String>,
    position: Option<[f64; 2]>,
    power: Option<RawGet>,
    energy: Option<RawGet>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFloor {
    id: String,
    name: Option<String>,
    room: Option<String>,
    position: Option<[f64; 2]>,
    priority: u8,
    #[serde(default = "yes")]
    shed_allowed: bool,
    #[serde(default = "default_shed_delta")]
    shed_delta: f64,
    #[serde(default = "default_min_setpoint")]
    min_setpoint: f64,
    #[serde(default = "default_max_setpoint")]
    max_setpoint: f64,
    #[serde(default = "default_nominal")]
    nominal_kw: f64,
    #[serde(default = "default_echo_tolerance")]
    echo_tolerance: f64,
    #[serde(default = "default_override_minutes")]
    override_minutes: u32,
    #[serde(default = "default_heating_threshold")]
    heating_threshold_kw: f64,
    #[serde(default = "default_learn_rate")]
    learn_rate: f64,
    #[serde(default = "default_min_shed")]
    min_shed_minutes: u32,
    #[serde(default = "default_settle")]
    settle_secs: u32,
    #[serde(default = "default_deadband")]
    deadband: f64,
    #[serde(default = "default_min_interval")]
    min_interval_secs: u32,
    setpoint: RawGetSet,
    power: Option<RawGet>,
    energy: Option<RawGet>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHeatPump {
    id: String,
    name: Option<String>,
    room: Option<String>,
    position: Option<[f64; 2]>,
    priority: u8,
    setpoint: f64,
    #[serde(default = "yes")]
    shed_allowed: bool,
    #[serde(default = "default_shed_delta")]
    shed_delta: f64,
    #[serde(default = "default_heat_pump_min_setpoint")]
    min_setpoint: f64,
    #[serde(default = "default_heat_pump_max_setpoint")]
    max_setpoint: f64,
    #[serde(default = "default_nominal")]
    nominal_kw: f64,
    #[serde(default = "default_override_minutes")]
    override_minutes: u32,
    #[serde(default = "default_heat_pump_min_shed")]
    min_shed_minutes: u32,
    #[serde(default = "default_heat_pump_settle")]
    settle_secs: u32,
    #[serde(default = "default_repeat_after")]
    repeat_after_secs: u32,
    #[serde(default = "default_resend")]
    resend_minutes: u32,
    command: RawSet,
    remote: Option<RawRemote>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCharger {
    id: String,
    name: Option<String>,
    room: Option<String>,
    position: Option<[f64; 2]>,
    priority: u8,
    #[serde(default = "default_phases")]
    phases: u8,
    #[serde(default = "default_min_current")]
    min_current: u8,
    #[serde(default = "default_max_current")]
    max_current: u8,
    #[serde(default)]
    pause_allowed: bool,
    #[serde(default = "yes")]
    shed_allowed: bool,
    #[serde(default = "default_ttl")]
    ttl_minutes: u32,
    #[serde(default = "default_min_change_interval")]
    min_change_interval_secs: u32,
    #[serde(default = "default_max_raise_step")]
    max_raise_step: u8,
    #[serde(default = "default_min_pause")]
    min_pause_minutes: u32,
    #[serde(default = "default_max_pauses")]
    max_pauses_per_hour: u8,
    #[serde(default = "default_ev_stale_after")]
    stale_after_secs: u32,
    #[serde(default = "default_override_minutes")]
    override_minutes: u32,
    #[serde(default = "default_ev_settle")]
    settle_secs: u32,
    #[serde(default = "default_charging_threshold")]
    charging_threshold_kw: f64,
    reading: Option<RawChargerReading>,
    limit: Option<RawSet>,
    availability: Option<RawAvailability>,
    easee: Option<RawEasee>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawEasee {
    serial: String,
    username: Option<String>,
    password: Option<String>,
    #[serde(default = "default_api_url")]
    api_url: String,
    #[serde(default = "default_poll_interval")]
    poll_interval_secs: u32,
}

fn yes() -> bool {
    true
}
fn default_shed_delta() -> f64 {
    4.0
}
fn default_min_setpoint() -> f64 {
    5.0
}
fn default_max_setpoint() -> f64 {
    35.0
}
fn default_nominal() -> f64 {
    1.0
}
fn default_echo_tolerance() -> f64 {
    0.25
}
fn default_heating_threshold() -> f64 {
    0.05
}
fn default_learn_rate() -> f64 {
    0.2
}
fn default_min_shed() -> u32 {
    5
}
fn default_settle() -> u32 {
    90
}
fn default_deadband() -> f64 {
    0.25
}
fn default_min_interval() -> u32 {
    60
}
fn default_heat_pump_min_setpoint() -> f64 {
    18.0
}
fn default_heat_pump_max_setpoint() -> f64 {
    30.0
}
fn default_heat_pump_min_shed() -> u32 {
    10
}
fn default_heat_pump_settle() -> u32 {
    120
}
fn default_repeat_after() -> u32 {
    60
}
fn default_resend() -> u32 {
    10
}
fn default_api_url() -> String {
    "https://api.easee.com".to_owned()
}
fn default_phases() -> u8 {
    1
}
fn default_min_current() -> u8 {
    6
}
fn default_max_current() -> u8 {
    32
}
fn default_poll_interval() -> u32 {
    30
}
fn default_ttl() -> u32 {
    10
}
fn default_min_change_interval() -> u32 {
    120
}
fn default_max_raise_step() -> u8 {
    4
}
fn default_min_pause() -> u32 {
    15
}
fn default_max_pauses() -> u8 {
    2
}
fn default_ev_stale_after() -> u32 {
    180
}
fn default_override_minutes() -> u32 {
    120
}
fn default_ev_settle() -> u32 {
    120
}
fn default_charging_threshold() -> f64 {
    0.5
}

fn default_timezone() -> String {
    "Europe/Oslo".to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMqtt {
    host: String,
    #[serde(default = "default_port")]
    port: u16,
    #[serde(default = "default_client_id")]
    client_id: String,
    #[serde(default = "default_keep_alive")]
    keep_alive_secs: u32,
    #[serde(default = "default_prefix")]
    prefix: String,
    username: Option<String>,
    password: Option<String>,
}

fn default_port() -> u16 {
    1883
}
fn default_client_id() -> String {
    "energybrain".to_owned()
}
fn default_keep_alive() -> u32 {
    30
}
fn default_prefix() -> String {
    "energybrain".to_owned()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawHttp {
    listen: String,
    mcp_allowed_hosts: Vec<String>,
}

impl Default for RawHttp {
    fn default() -> Self {
        Self {
            listen: "0.0.0.0:8080".to_owned(),
            mcp_allowed_hosts: Vec::new(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct RawStore {
    path: PathBuf,
    sample_retention_days: u32,
}

impl Default for RawStore {
    fn default() -> Self {
        Self {
            path: PathBuf::from("energybrain.db"),
            sample_retention_days: 90,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMeter {
    topic: String,
    #[serde(default = "default_power_window")]
    power_window_secs: u32,
    #[serde(default = "default_stale_after")]
    stale_after_secs: u32,
}

fn default_power_window() -> u32 {
    60
}
fn default_stale_after() -> u32 {
    120
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTariff {
    tiers: Vec<RawTier>,
    target_kw: f64,
    #[serde(default = "default_margin")]
    safety_margin_kwh: f64,
}

fn default_margin() -> f64 {
    0.3
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawTier {
    to_kw: Option<f64>,
    price: f64,
}

/// A finite value ≥ 0.
fn non_negative(key: &str, v: f64) -> Result<f64, ConfigError> {
    if v.is_finite() && v >= 0.0 {
        Ok(v)
    } else {
        Err(invalid(
            key,
            format!("must be a finite number ≥ 0, got {v}"),
        ))
    }
}

/// A finite value > 0.
fn positive(key: &str, v: f64) -> Result<f64, ConfigError> {
    if v.is_finite() && v > 0.0 {
        Ok(v)
    } else {
        Err(invalid(
            key,
            format!("must be a finite number > 0, got {v}"),
        ))
    }
}

/// A topic without wildcards.
fn topic(key: &str, t: &str) -> Result<String, ConfigError> {
    if t.is_empty() || t.contains(['+', '#']) {
        Err(invalid(key, "must be a non-empty topic without wildcards"))
    } else {
        Ok(t.to_owned())
    }
}

fn secs(n: u32) -> SignedDuration {
    SignedDuration::from_secs(i64::from(n))
}

fn minutes(n: u32) -> SignedDuration {
    SignedDuration::from_mins(i64::from(n))
}

impl Raw {
    fn validate(self, env: &dyn Fn(&str) -> Option<String>) -> Result<Config, ConfigError> {
        let tz = TimeZone::get(&self.timezone).map_err(|e| invalid("timezone", e.to_string()))?;
        let mqtt = self.mqtt.validate(env)?;
        let http_listen = self
            .http
            .listen
            .parse()
            .map_err(|e| invalid("http.listen", format!("{e}")))?;
        if self.store.sample_retention_days == 0 {
            return Err(invalid("store.sample_retention_days", "must be at least 1"));
        }
        let sample_retention =
            SignedDuration::from_hours(i64::from(self.store.sample_retention_days) * 24);
        let tariff = validate_tariff(&self.tariff.tiers)?;
        let target_kw = self.tariff.target_kw;
        if !tariff
            .tiers()
            .any(|t| t.to.is_some_and(|to| (to.value() - target_kw).abs() < 1e-9))
        {
            return Err(invalid(
                "tariff.target_kw",
                format!("{target_kw} is not the upper bound (to_kw) of any tier"),
            ));
        }
        let safety_margin =
            non_negative("tariff.safety_margin_kwh", self.tariff.safety_margin_kwh)?;
        let guard = GuardConfig {
            release_margin: Kwh::new(non_negative(
                "guard.release_margin_kwh",
                self.guard.release_margin_kwh,
            )?),
            restore_stagger: minutes(self.guard.restore_stagger_minutes),
        };
        let meter = MeterConfig {
            power_window: secs(self.meter.power_window_secs.max(1)),
            stale_after: secs(self.meter.stale_after_secs),
        };
        let meter_topic = topic("meter.topic", &self.meter.topic)?;

        let DeviceList {
            devices,
            reads,
            setpoints,
            commands,
            chargers,
            easee,
            placements,
        } = validate_devices(self.devices, env)?;

        Ok(Config {
            topics: TopicConfig {
                meter: meter_topic,
                prefix: mqtt.1,
                reads,
                setpoints,
                commands,
                chargers,
                sheddable: devices
                    .iter()
                    .filter(|d| d.sheddable())
                    .map(|d| d.id().clone())
                    .collect(),
            },
            mqtt: mqtt.0,
            http_listen,
            mcp_allowed_hosts: self.http.mcp_allowed_hosts,
            store_path: self.store.path,
            sample_retention,
            engine: EngineConfig {
                calendar: LocalCalendar::new(tz),
                tariff,
                target: Kw::new(target_kw),
                safety_margin: Kwh::new(safety_margin),
                meter,
                guard,
                devices,
            },
            easee,
            placements,
        })
    }
}

/// The validated `[[device]]` list, split the way the adapters need it.
struct DeviceList {
    devices: Vec<DeviceConfig>,
    reads: Vec<Read>,
    setpoints: Vec<(DeviceId, Set)>,
    commands: Vec<(DeviceId, Set)>,
    chargers: Vec<ChargerTopics>,
    easee: Option<EaseeConfig>,
    placements: Vec<Placement>,
}

impl RawDevice {
    /// The `room` and `position` keys, which every kind has.
    fn place(&mut self) -> (Option<String>, Option<[f64; 2]>) {
        let (room, position) = match self {
            Self::Floor(f) => (&mut f.room, &mut f.position),
            Self::HeatPump(h) => (&mut h.room, &mut h.position),
            Self::EvCharger(c) => (&mut c.room, &mut c.position),
            Self::Monitor(m) => (&mut m.room, &mut m.position),
        };
        (room.take(), position.take())
    }
}

/// A device's `room`/`position` keys as a placement on the house plan.
fn placement(
    key: &dyn Fn(&str) -> String,
    device: &DeviceId,
    (room, position): (Option<String>, Option<[f64; 2]>),
) -> Result<Option<Placement>, ConfigError> {
    let Some(room) = room else {
        return match position {
            Some(_) => Err(invalid(key("position"), "needs a room")),
            None => Ok(None),
        };
    };
    let room = RoomId::new(&room).map_err(|e| invalid(key("room"), e.to_string()))?;
    let position = position
        .map(|[x, y]| {
            if x.is_finite() && y.is_finite() {
                Ok(Point::new(x, y))
            } else {
                Err(invalid(key("position"), "must be finite numbers"))
            }
        })
        .transpose()?;
    Ok(Some(Placement {
        device: device.clone(),
        room,
        position,
    }))
}

fn validate_devices(
    raw: Vec<RawDevice>,
    env: &dyn Fn(&str) -> Option<String>,
) -> Result<DeviceList, ConfigError> {
    let mut ids = BTreeSet::new();
    let mut devices = Vec::new();
    let mut reads = Vec::new();
    let mut setpoints = Vec::new();
    let mut commands = Vec::new();
    let mut chargers = Vec::new();
    let mut easee: Option<EaseeConfig> = None;
    let mut placements = Vec::new();
    for (i, mut raw) in raw.into_iter().enumerate() {
        let key = |k: &str| format!("device[{i}].{k}");
        let place = raw.place();
        let device = match raw {
            RawDevice::Floor(f) => {
                let (cfg, read, set) = f.validate(&key)?;
                reads.extend(read);
                setpoints.push((cfg.id.clone(), set));
                DeviceConfig::Floor(cfg)
            }
            RawDevice::HeatPump(h) => {
                let (cfg, remote, command) = h.validate(&key)?;
                reads.extend(remote);
                commands.push((cfg.id.clone(), command));
                DeviceConfig::HeatPump(cfg)
            }
            RawDevice::EvCharger(c) => {
                let (link, cfg) = c.validate(&key, env)?;
                match link {
                    ChargerLink::Mapped(topics) => chargers.push(*topics),
                    ChargerLink::Easee(_) if easee.is_some() => {
                        return Err(invalid(
                            key("easee"),
                            "only one charger can use the Easee driver",
                        ));
                    }
                    ChargerLink::Easee(api) => easee = Some(api),
                }
                DeviceConfig::Charger(cfg)
            }
            RawDevice::Monitor(m) => {
                let (cfg, read) = m.validate(&key)?;
                reads.extend(read);
                DeviceConfig::Monitor(cfg)
            }
        };
        if !ids.insert(device.id().clone()) {
            return Err(invalid(
                key("id"),
                format!("duplicate id {:?}", device.id().as_str()),
            ));
        }
        placements.extend(placement(&key, device.id(), place)?);
        devices.push(device);
    }

    Ok(DeviceList {
        devices,
        reads,
        setpoints,
        commands,
        chargers,
        easee,
        placements,
    })
}

fn device_id(key: &dyn Fn(&str) -> String, id: &str) -> Result<DeviceId, ConfigError> {
    DeviceId::new(id).map_err(|e| invalid(key("id"), e.to_string()))
}

impl RawFloor {
    fn validate(
        self,
        key: &dyn Fn(&str) -> String,
    ) -> Result<(FloorConfig, Vec<Read>, Set), ConfigError> {
        let id = device_id(key, &self.id)?;
        let (setpoint, set) = self.setpoint.validate(
            &|k| key(&format!("setpoint.{k}")),
            &id,
            Reading::FloorSetpoint,
        )?;
        let mut reads = vec![setpoint];
        reads.extend(readings(
            key,
            &id,
            [
                (self.power, Reading::FloorPower),
                (self.energy, Reading::FloorEnergy),
            ],
        )?);
        let min = non_negative(&key("min_setpoint"), self.min_setpoint)?;
        let max = non_negative(&key("max_setpoint"), self.max_setpoint)?;
        if min > max {
            return Err(invalid(
                key("min_setpoint"),
                format!("{min} is above max_setpoint {max}"),
            ));
        }
        let learn_rate = positive(&key("learn_rate"), self.learn_rate)?;
        if learn_rate > 1.0 {
            return Err(invalid(key("learn_rate"), "must be at most 1"));
        }
        let settings = FloorSettings {
            echo_tolerance: CelsiusDelta::new(non_negative(
                &key("echo_tolerance"),
                self.echo_tolerance,
            )?),
            override_duration: minutes(self.override_minutes),
            heating_threshold: Kw::new(non_negative(
                &key("heating_threshold_kw"),
                self.heating_threshold_kw,
            )?),
            learn_rate,
            min_shed_duration: minutes(self.min_shed_minutes),
            settle: secs(self.settle_secs),
            deadband: CelsiusDelta::new(non_negative(&key("deadband"), self.deadband)?),
            min_interval: secs(self.min_interval_secs),
        };
        let cfg = FloorConfig {
            name: self.name.unwrap_or_else(|| self.id.clone()),
            id,
            priority: self.priority,
            shed_delta: CelsiusDelta::new(non_negative(&key("shed_delta"), self.shed_delta)?),
            min_setpoint: Celsius::new(min),
            max_setpoint: Celsius::new(max),
            shed_allowed: self.shed_allowed,
            nominal_kw: Kw::new(positive(&key("nominal_kw"), self.nominal_kw)?),
            settings,
        };
        Ok((cfg, reads, set))
    }
}

/// The read-only properties a device has, each with the reading it gives.
fn readings<const N: usize>(
    key: &dyn Fn(&str) -> String,
    device: &DeviceId,
    properties: [(Option<RawGet>, Reading); N],
) -> Result<Vec<Read>, ConfigError> {
    properties
        .into_iter()
        .filter_map(|(raw, reading)| raw.map(|r| (r, reading)))
        .map(|(raw, reading)| {
            raw.validate(
                &|k| key(&format!("{}.{k}", reading.property())),
                device,
                reading,
            )
        })
        .collect()
}

impl RawHeatPump {
    fn validate(
        self,
        key: &dyn Fn(&str) -> String,
    ) -> Result<(HeatPumpConfig, Option<Read>, Set), ConfigError> {
        let id = device_id(key, &self.id)?;
        let command = self.command.validate(&|k| key(&format!("command.{k}")))?;
        let remote = self
            .remote
            .map(|r| r.validate(&|k| key(&format!("remote.{k}")), &id))
            .transpose()?;
        let min = non_negative(&key("min_setpoint"), self.min_setpoint)?;
        let max = non_negative(&key("max_setpoint"), self.max_setpoint)?;
        let setpoint = non_negative(&key("setpoint"), self.setpoint)?;
        if !(min <= setpoint && setpoint <= max) {
            return Err(invalid(
                key("setpoint"),
                format!("{setpoint} is outside min_setpoint {min} – max_setpoint {max}"),
            ));
        }
        if self.repeat_after_secs == 0 {
            return Err(invalid(key("repeat_after_secs"), "must be at least 1"));
        }
        if u64::from(self.repeat_after_secs) >= u64::from(self.resend_minutes) * 60 {
            return Err(invalid(
                key("repeat_after_secs"),
                "must be shorter than resend_minutes",
            ));
        }
        let settings = HeatPumpSettings {
            override_duration: minutes(self.override_minutes),
            min_shed_duration: minutes(self.min_shed_minutes),
            settle: secs(self.settle_secs),
            repeat_after: secs(self.repeat_after_secs),
            resend_interval: minutes(self.resend_minutes),
        };
        let cfg = HeatPumpConfig {
            name: self.name.unwrap_or_else(|| self.id.clone()),
            id,
            priority: self.priority,
            setpoint: Celsius::new(setpoint),
            shed_delta: CelsiusDelta::new(non_negative(&key("shed_delta"), self.shed_delta)?),
            min_setpoint: Celsius::new(min),
            max_setpoint: Celsius::new(max),
            shed_allowed: self.shed_allowed,
            nominal_kw: Kw::new(positive(&key("nominal_kw"), self.nominal_kw)?),
            settings,
        };
        Ok((cfg, remote, command))
    }
}

impl RawMonitor {
    fn validate(
        self,
        key: &dyn Fn(&str) -> String,
    ) -> Result<(MonitorConfig, Vec<Read>), ConfigError> {
        let id = device_id(key, &self.id)?;
        let reads = readings(
            key,
            &id,
            [
                (self.power, Reading::MonitorPower),
                (self.energy, Reading::MonitorEnergy),
            ],
        )?;
        if reads.is_empty() {
            return Err(invalid(
                key("power"),
                "a monitor needs power, energy or both",
            ));
        }
        let cfg = MonitorConfig {
            name: self.name.unwrap_or_else(|| self.id.clone()),
            id,
        };
        Ok((cfg, reads))
    }
}

/// How a charger is reached.
enum ChargerLink {
    /// Mapped MQTT topics.
    Mapped(Box<ChargerTopics>),
    /// The Easee driver.
    Easee(EaseeConfig),
}

impl RawCharger {
    fn validate(
        mut self,
        key: &dyn Fn(&str) -> String,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(ChargerLink, ChargerConfig), ConfigError> {
        let id = device_id(key, &self.id)?;
        if self.stale_after_secs == 0 {
            return Err(invalid(key("stale_after_secs"), "must be at least 1"));
        }
        let link = match (
            self.easee.take(),
            self.reading.take(),
            self.limit.take(),
            self.availability.take(),
        ) {
            (Some(e), None, None, None) => ChargerLink::Easee(self.easee(e, &id, key, env)?),
            (Some(_), ..) => {
                return Err(invalid(
                    key("easee"),
                    "either easee or reading, limit and availability, not both",
                ));
            }
            (None, Some(reading), Some(limit), availability) => {
                let sub = |p: &'static str| move |k: &str| key(&format!("{p}.{k}"));
                ChargerLink::Mapped(Box::new(ChargerTopics {
                    device: id.clone(),
                    reading: reading.validate(&sub("reading"))?,
                    limit: limit.validate_limit(&sub("limit"))?,
                    availability: availability
                        .map(|a| a.validate(&sub("availability")))
                        .transpose()?,
                }))
            }
            (None, None, ..) => {
                return Err(invalid(key("reading"), "required (or easee)"));
            }
            (None, Some(_), None, _) => {
                return Err(invalid(key("limit"), "required with reading"));
            }
        };
        let charger = self.charger(id, key)?;
        Ok((link, charger))
    }

    /// The Easee driver's settings.
    fn easee(
        &self,
        e: RawEasee,
        id: &DeviceId,
        key: &dyn Fn(&str) -> String,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<EaseeConfig, ConfigError> {
        let driver = |k: &str| key(&format!("easee.{k}"));
        if e.serial.is_empty() {
            return Err(invalid(driver("serial"), "must not be empty"));
        }
        let credential = |var: &str, own: Option<String>, k: &str| {
            // An empty variable (compose's `${VAR:-}` when unset) counts as unset.
            env(var)
                .filter(|v| !v.is_empty())
                .or(own)
                .filter(|v| !v.is_empty())
                .ok_or_else(|| invalid(driver(k), format!("required (or set {var})")))
        };
        let username = credential(ENV_EASEE_USERNAME, e.username, "username")?;
        let password = credential(ENV_EASEE_PASSWORD, e.password, "password")?;
        let api_url = e.api_url.trim_end_matches('/').to_owned();
        if !(api_url.starts_with("https://") || api_url.starts_with("http://")) {
            return Err(invalid(driver("api_url"), "must be an http(s) URL"));
        }
        // Easee allows 100 observation reads per 5 minutes.
        if e.poll_interval_secs < 10 {
            return Err(invalid(driver("poll_interval_secs"), "must be at least 10"));
        }
        if self.stale_after_secs <= e.poll_interval_secs {
            return Err(invalid(
                key("stale_after_secs"),
                "must be longer than easee.poll_interval_secs",
            ));
        }
        Ok(EaseeConfig {
            device: id.clone(),
            serial: e.serial,
            username,
            password,
            api_url,
            poll_interval: secs(e.poll_interval_secs),
        })
    }

    /// The charger's own settings, whatever reaches it.
    fn charger(
        self,
        id: DeviceId,
        key: &dyn Fn(&str) -> String,
    ) -> Result<ChargerConfig, ConfigError> {
        if !(1..=3).contains(&self.phases) {
            return Err(invalid(key("phases"), "must be 1, 2 or 3"));
        }
        if self.min_current < 6 {
            return Err(invalid(key("min_current"), "must be at least 6 (A)"));
        }
        if self.max_current <= self.min_current || self.max_current > 40 {
            return Err(invalid(
                key("max_current"),
                "must be above min_current and at most 40 (A)",
            ));
        }
        if self.ttl_minutes < 2 {
            return Err(invalid(key("ttl_minutes"), "must be at least 2"));
        }
        if self.max_raise_step == 0 {
            return Err(invalid(key("max_raise_step"), "must be at least 1"));
        }
        Ok(ChargerConfig {
            name: self.name.unwrap_or_else(|| self.id.clone()),
            id,
            priority: self.priority,
            voltage: Volt::new(230.0 * f64::from(self.phases)),
            stale_after: secs(self.stale_after_secs),
            min_current: Ampere::new(f64::from(self.min_current)),
            max_current: Ampere::new(f64::from(self.max_current)),
            shed_allowed: self.shed_allowed,
            pause_allowed: self.pause_allowed,
            ttl: minutes(self.ttl_minutes),
            min_change_interval: secs(self.min_change_interval_secs),
            max_raise_step: self.max_raise_step,
            min_pause: minutes(self.min_pause_minutes),
            max_pauses_per_hour: self.max_pauses_per_hour,
            override_duration: minutes(self.override_minutes),
            settle: secs(self.settle_secs),
            charging_threshold: Kw::new(non_negative(
                &key("charging_threshold_kw"),
                self.charging_threshold_kw,
            )?),
        })
    }
}

impl RawMqtt {
    fn validate(
        self,
        env: &dyn Fn(&str) -> Option<String>,
    ) -> Result<(MqttConfig, String), ConfigError> {
        if self.host.is_empty() {
            return Err(invalid("mqtt.host", "must not be empty"));
        }
        if self.client_id.is_empty() {
            return Err(invalid("mqtt.client_id", "must not be empty"));
        }
        let prefix = topic("mqtt.prefix", &self.prefix)?;
        let cfg = MqttConfig {
            host: self.host,
            port: self.port,
            client_id: self.client_id,
            keep_alive: secs(self.keep_alive_secs.max(5)),
            username: env(ENV_MQTT_USERNAME).or(self.username),
            password: env(ENV_MQTT_PASSWORD).or(self.password),
        };
        Ok((cfg, prefix))
    }
}

fn validate_tariff(tiers: &[RawTier]) -> Result<CapacityTariff, ConfigError> {
    let Some((top, bounded)) = tiers.split_last() else {
        return Err(invalid("tariff.tiers", "must not be empty"));
    };
    if top.to_kw.is_some() {
        return Err(invalid(
            format!("tariff.tiers[{}].to_kw", tiers.len() - 1),
            "the last tier must be open-ended (no to_kw)",
        ));
    }
    let mut steps = Vec::new();
    for (i, t) in bounded.iter().enumerate() {
        let Some(to) = t.to_kw else {
            return Err(invalid(
                format!("tariff.tiers[{i}].to_kw"),
                "required on all but the last tier",
            ));
        };
        let price = non_negative(&format!("tariff.tiers[{i}].price"), t.price)?;
        steps.push(Step {
            to: Kw::new(to),
            price: Kr::new(price),
        });
    }
    let top_price = non_negative(
        &format!("tariff.tiers[{}].price", tiers.len() - 1),
        top.price,
    )?;
    CapacityTariff::new(steps, Kr::new(top_price)).map_err(|e| {
        let index = match &e {
            TariffError::InvalidBound { index, .. } | TariffError::NotIncreasing { index, .. } => {
                *index
            }
        };
        invalid(format!("tariff.tiers[{index}].to_kw"), e.to_string())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../docs/config.example.toml");

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn floors(e: &EngineConfig) -> Vec<&FloorConfig> {
        e.devices
            .iter()
            .filter_map(DeviceConfig::as_floor)
            .collect()
    }

    fn charger(e: &EngineConfig) -> Option<&ChargerConfig> {
        e.devices.iter().find_map(DeviceConfig::as_charger)
    }

    fn ok(text: &str) -> Config {
        parse(text, &no_env).unwrap()
    }

    fn err(text: &str) -> String {
        parse(text, &no_env).unwrap_err().to_string()
    }

    /// Parses `EXAMPLE` with one substitution and returns the error message.
    fn err_with(from: &str, to: &str) -> String {
        assert!(EXAMPLE.contains(from), "example lacks {from:?}");
        err(&EXAMPLE.replacen(from, to, 1))
    }

    /// The minimal settings around `devices`.
    fn minimal(devices: &str) -> String {
        format!(
            r#"
            [mqtt]
            host = "broker"
            [meter]
            topic = "han"
            [tariff]
            tiers = [{{ to_kw = 5, price = 1 }}, {{ price = 2 }}]
            target_kw = 5
            {devices}
            "#
        )
    }

    const FLOOR: &str = r#"
        [[device]]
        id = "z"
        kind = "floor"
        priority = 1
        [device.setpoint]
        get = "own/setpoint"
        set = "own/setpoint/set"
    "#;

    /// The example's charger block, uncommented.
    fn example_charger() -> String {
        let start = EXAMPLE.find("# [[device]]").unwrap();
        uncomment(&EXAMPLE[start..])
    }

    /// The example's charger block on the Easee driver instead of mapped topics, uncommented.
    fn example_easee_charger() -> String {
        let block = &EXAMPLE[EXAMPLE.find("# [[device]]").unwrap()..];
        let (head, rest) = block.split_at(block.find("# [device.reading]").unwrap());
        let rest = &rest[rest.find("# Or, instead").unwrap()..];
        uncomment(&format!("{head}{}", rest.replace("\n## ", "\n# ")))
    }

    /// Commented-out keys and tables as live ones; other comments stay.
    fn uncomment(text: &str) -> String {
        text.lines()
            .map(|l| {
                let key = l.strip_prefix("# ").unwrap_or(l);
                if key.starts_with('[') || key.contains(" = ") {
                    key.to_owned()
                } else {
                    l.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// The example with a minimal mapped charger plus `extra` keys on the device and `tables`
    /// after its reading.
    fn with_mapped(extra: &str, tables: &str) -> String {
        format!(
            "{EXAMPLE}\n[[device]]\nid = \"car\"\nkind = \"ev_charger\"\npriority = 0\n{extra}\n[device.reading]\nget = \"ev/car\"\nstate = {{ json = \"s\", map = {{ \"3\" = \"charging\" }} }}\npower = {{ json = \"p\", unit = \"W\" }}\nlimit = {{ json = \"l\", unit = \"A\" }}\n{tables}\n"
        )
    }

    const LIMIT: &str = "[device.limit]\nset = \"ev/car/set\"\ntemplate = \"{value} {until}\"";

    /// The example with a minimal Easee charger plus `extra` keys on the device and `driver`
    /// keys in its `easee` table.
    fn with_charger(extra: &str, driver: &str) -> String {
        format!(
            "{EXAMPLE}\n[[device]]\nid = \"car\"\nkind = \"ev_charger\"\npriority = 0\n{extra}\n[device.easee]\nserial = \"EH123456\"\nusername = \"u\"\npassword = \"p\"\n{driver}\n"
        )
    }

    #[test]
    fn the_example_is_valid_and_describes_the_house() {
        let c = ok(EXAMPLE);
        assert_eq!(c.mqtt.host, "192.168.1.10");
        assert_eq!(c.mqtt.port, 1883);
        assert_eq!(c.mqtt.username, None);
        assert_eq!(c.topics.meter, "tibber");
        assert_eq!(c.topics.prefix, "energybrain");
        assert_eq!(c.http_listen, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(c.mcp_allowed_hosts, ["192.168.1.20", "energybrain.lan"]);
        assert_eq!(c.store_path, PathBuf::from("/data/energybrain.db"));
        assert_eq!(c.sample_retention, SignedDuration::from_hours(90 * 24));
        let e = &c.engine;
        assert_eq!(e.calendar.time_zone().iana_name(), Some("Europe/Oslo"));
        assert_eq!(e.target, Kw::new(5.0));
        assert_eq!(e.safety_margin, Kwh::new(0.3));
        assert_eq!(e.tariff.len(), 15);
        assert_eq!(e.meter, MeterConfig::default());
        assert_eq!(e.guard, GuardConfig::default());
        assert!(
            floors(e)
                .iter()
                .all(|z| z.settings == FloorSettings::default())
        );
        let order: Vec<_> = floors(e)
            .iter()
            .map(|z| (z.id.as_str(), z.priority))
            .collect();
        assert_eq!(
            order,
            [
                ("bathroom", 1),
                ("laundry", 2),
                ("hallway", 3),
                ("guest_1", 4),
                ("guest_2", 5),
                ("basement", 6)
            ]
        );
        let bathroom = floors(e)[0];
        assert_eq!(bathroom.name, "Bathroom");
        assert_eq!(bathroom.shed_delta, CelsiusDelta::new(4.0));
        assert!(bathroom.shed_allowed);
        assert_eq!(floors(e)[1].nominal_kw, Kw::new(0.6));
        let bathroom = DeviceId::new("bathroom").unwrap();
        let get = |suffix: &str, unit| Get {
            topic: format!("zwave/Bathroom/Floor_bathroom/{suffix}"),
            json: None,
            unit,
            matches: Vec::new(),
        };
        let read = |reading, get| Read {
            device: bathroom.clone(),
            reading,
            get,
            heating: Vec::new(),
        };
        assert_eq!(
            c.topics.reads[..3],
            [
                read(
                    Reading::FloorSetpoint,
                    get("67/1/setpoint/1", Unit::Celsius)
                ),
                read(Reading::FloorPower, get("50/1/value/66049", Unit::W)),
                read(Reading::FloorEnergy, get("50/1/value/65537", Unit::Kwh)),
            ]
        );
        assert_eq!(c.topics.reads.len(), 19);
        assert_eq!(
            c.topics.setpoints[0],
            (
                bathroom.clone(),
                Set {
                    topic: "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set".to_owned(),
                    template: None,
                }
            )
        );
        assert_eq!(c.topics.setpoints.len(), 6);
        assert_eq!(charger(e), None);
        assert_eq!(c.easee, None);
        assert_eq!(c.topics.sheddable.len(), 7);
    }

    #[test]
    fn the_example_places_every_device_on_the_example_house() {
        let c = ok(EXAMPLE);
        let rooms: Vec<_> = c
            .placements
            .iter()
            .map(|p| (p.device.as_str(), p.room.as_str()))
            .collect();
        assert_eq!(
            rooms,
            [
                ("bathroom", "bathroom"),
                ("laundry", "laundry"),
                ("hallway", "hallway"),
                ("guest_1", "guest_1"),
                ("guest_2", "guest_2"),
                ("basement", "basement"),
            ]
        );
        let charger = ok(&format!("{EXAMPLE}{}", example_charger()));
        assert_eq!(
            charger.placements.last(),
            Some(&Placement {
                device: DeviceId::new("car").unwrap(),
                room: RoomId::new("driveway").unwrap(),
                position: Some(Point::new(12.5, 8.0)),
            })
        );
        let house =
            energybrain_house::parse(include_str!("../../../docs/house.example.toml")).unwrap();
        assert_eq!(
            house.warnings(&charger.placements),
            Vec::<energybrain_house::Warning>::new()
        );
    }

    #[test]
    fn placements_are_checked() {
        let with =
            |keys: &str| minimal(&FLOOR.replace("priority = 1", &format!("priority = 1\n{keys}")));
        assert_eq!(ok(&minimal(FLOOR)).placements, []);
        assert_eq!(
            ok(&with("room = \"hall\"")).placements,
            [Placement {
                device: DeviceId::new("z").unwrap(),
                room: RoomId::new("hall").unwrap(),
                position: None,
            }]
        );
        assert_eq!(
            err(&with("position = [1, 2]")),
            "device[0].position: needs a room"
        );
        assert_eq!(
            err(&with("room = \"Hall\"")),
            r#"device[0].room: "Hall" may only contain a-z, 0-9, '_' and '-'"#
        );
        assert_eq!(
            err(&with("room = \"hall\"\nposition = [nan, 2]")),
            "device[0].position: must be finite numbers"
        );
        let short = err(&with("room = \"hall\"\nposition = [1]"));
        assert!(short.contains("expected an array of length 2"), "{short}");
        let monitor = minimal(
            r#"
            [[device]]
            id = "pump"
            kind = "monitor"
            room = "laundry"
            [device.power]
            get = "p"
            unit = "W"
            "#,
        );
        assert_eq!(ok(&monitor).placements[0].room.as_str(), "laundry");
    }

    #[test]
    fn minimal_config_uses_defaults() {
        let c = ok(&minimal(FLOOR));
        assert_eq!(c.mqtt.client_id, "energybrain");
        assert_eq!(c.mqtt.keep_alive, SignedDuration::from_secs(30));
        assert_eq!(c.http_listen, "0.0.0.0:8080".parse().unwrap());
        assert_eq!(c.mcp_allowed_hosts, Vec::<String>::new());
        assert_eq!(c.store_path, PathBuf::from("energybrain.db"));
        assert_eq!(c.sample_retention, SignedDuration::from_hours(90 * 24));
        assert_eq!(
            c.engine.calendar.time_zone().iana_name(),
            Some("Europe/Oslo")
        );
        assert_eq!(c.engine.guard, GuardConfig::default());
        let z = floors(&c.engine)[0];
        assert_eq!(z.name, "z");
        assert_eq!(z.min_setpoint, Celsius::new(5.0));
        assert_eq!(z.max_setpoint, Celsius::new(35.0));
        assert_eq!(z.nominal_kw, Kw::new(1.0));
        assert_eq!(z.settings, FloorSettings::default());
        let z = DeviceId::new("z").unwrap();
        assert_eq!(
            c.topics.reads,
            [Read {
                device: z.clone(),
                reading: Reading::FloorSetpoint,
                get: Get {
                    topic: "own/setpoint".to_owned(),
                    json: None,
                    unit: Unit::Celsius,
                    matches: Vec::new(),
                },
                heating: Vec::new(),
            }]
        );
        assert_eq!(
            c.topics.setpoints,
            [(
                z,
                Set {
                    topic: "own/setpoint/set".to_owned(),
                    template: None,
                }
            )]
        );
        // No devices at all is valid too (the meter is still tracked).
        assert_eq!(ok(&minimal("")).engine.devices, []);
    }

    #[test]
    fn every_floor_has_its_own_settings() {
        let c = ok(&minimal(
            r#"
            [[device]]
            id = "z"
            kind = "floor"
            priority = 1
            echo_tolerance = 0.4
            override_minutes = 30
            heating_threshold_kw = 0.1
            learn_rate = 0.5
            min_shed_minutes = 10
            settle_secs = 60
            deadband = 0.5
            min_interval_secs = 120
            [device.setpoint]
            get = "s"
            set = "s/set"
            [[device]]
            id = "y"
            kind = "floor"
            priority = 1
            [device.setpoint]
            get = "t"
            set = "t/set"
            "#,
        ));
        let f = floors(&c.engine);
        assert_eq!(
            f[0].settings,
            FloorSettings {
                echo_tolerance: CelsiusDelta::new(0.4),
                override_duration: SignedDuration::from_mins(30),
                heating_threshold: Kw::new(0.1),
                learn_rate: 0.5,
                min_shed_duration: SignedDuration::from_mins(10),
                settle: SignedDuration::from_secs(60),
                deadband: CelsiusDelta::new(0.5),
                min_interval: SignedDuration::from_secs(120),
            }
        );
        assert_eq!(f[1].settings, FloorSettings::default());
    }

    #[test]
    fn environment_overrides_credentials_and_debug_hides_the_password() {
        let vars = [(ENV_MQTT_USERNAME, "energy"), (ENV_MQTT_PASSWORD, "s3cret")];
        let env = |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        };
        let text = EXAMPLE.replace("# username = \"\"", "username = \"file-user\"");
        let c = parse(&text, &env).unwrap();
        assert_eq!(c.mqtt.username.as_deref(), Some("energy"));
        assert_eq!(c.mqtt.password.as_deref(), Some("s3cret"));
        let dbg = format!("{:?}", c.mqtt);
        assert!(
            dbg.contains("<redacted>") && !dbg.contains("s3cret"),
            "{dbg}"
        );
        let file_only = parse(&text, &no_env).unwrap();
        assert_eq!(file_only.mqtt.username.as_deref(), Some("file-user"));
        assert!(format!("{:?}", file_only.mqtt).contains("password: None"));
    }

    #[test]
    fn load_reads_files_and_reports_missing_ones() {
        let dir = std::env::temp_dir().join(format!("energybrain-config-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.toml");
        std::fs::write(&path, EXAMPLE).unwrap();
        assert!(load(&path, &no_env).is_ok());
        let missing = dir.join("missing.toml");
        let err = load(&missing, &no_env).unwrap_err().to_string();
        assert!(
            err.starts_with("cannot read ") && err.contains("missing.toml"),
            "{err}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn syntax_and_unknown_keys_are_rejected_with_their_location() {
        let err = err_with("keep_alive_secs = 30", "keep_alive = 30");
        assert!(err.contains("unknown field `keep_alive`"), "{err}");
        let err = err_with("port = 1883", "port = \"x\"");
        assert!(err.contains("port"), "{err}");
    }

    #[test]
    fn devices_must_fit_their_kind_and_driver() {
        let cases = [
            // An unknown kind, or none.
            (
                FLOOR.replace("\"floor\"", "\"sauna\""),
                "unknown variant `sauna`",
            ),
            (
                FLOOR.replace("kind = \"floor\"\n", ""),
                "missing field `kind`",
            ),
            // The old sections are gone.
            ("[[zone]]\nid = \"z\"".to_owned(), "unknown field `zone`"),
            ("[ev]\nserial = \"x\"".to_owned(), "unknown field `ev`"),
            // A key of another kind, or a driver key on the device.
            (
                FLOOR.replace("priority = 1", "priority = 1\nphases = 1"),
                "unknown field `phases`",
            ),
            (
                FLOOR.replace("priority = 1", "priority = 1\nsetpoint_topic = \"s\""),
                "unknown field `setpoint_topic`",
            ),
            // A driver or property that doesn't fit the kind, or no setpoint.
            (
                FLOOR.replace("[device.setpoint]", "[device.easee]"),
                "unknown field `easee`",
            ),
            (
                FLOOR.replace("[device.setpoint]", "[device.zwave_thermostat]"),
                "unknown field `zwave_thermostat`",
            ),
            (
                FLOOR[..FLOOR.find("[device.setpoint]").unwrap()].to_owned(),
                "missing field `setpoint`",
            ),
            // A key a property doesn't take: power is never written.
            (
                format!("{FLOOR}\n[device.power]\nget = \"p\"\nunit = \"W\"\nset = \"q\""),
                "unknown field `set`",
            ),
            (
                FLOOR.replace("set = \"own/setpoint/set\"", "topic = \"t\""),
                "unknown field `topic`",
            ),
            // A kind key in a property table.
            (
                format!("{FLOOR}\nshed_delta = 2"),
                "unknown field `shed_delta`",
            ),
            // Required keys.
            (
                FLOOR.replace("priority = 1\n", ""),
                "missing field `priority`",
            ),
        ];
        for (devices, expected) in cases {
            let e = err(&minimal(&devices));
            assert!(e.contains(expected), "{devices}\n→ {e}");
        }
    }

    /// (text in the example, replacement, expected error prefix)
    const INVALID: &[(&str, &str, &str)] = &[
        (
            "timezone = \"Europe/Oslo\"",
            "timezone = \"Mars/Base\"",
            "timezone: ",
        ),
        (
            "host = \"192.168.1.10\"",
            "host = \"\"",
            "mqtt.host: must not be empty",
        ),
        (
            "client_id = \"energybrain\"",
            "client_id = \"\"",
            "mqtt.client_id: must not be empty",
        ),
        (
            "client_id = \"energybrain\"",
            "client_id = \"e\"\nprefix = \"a/#\"",
            "mqtt.prefix: ",
        ),
        (
            "listen = \"0.0.0.0:8080\"",
            "listen = \"nowhere\"",
            "http.listen: ",
        ),
        ("topic = \"tibber\"", "topic = \"\"", "meter.topic: "),
        (
            "sample_retention_days = 90",
            "sample_retention_days = 0",
            "store.sample_retention_days: must be at least 1",
        ),
        (
            "target_kw = 5",
            "target_kw = 6",
            "tariff.target_kw: 6 is not the upper bound",
        ),
        (
            "safety_margin_kwh = 0.3",
            "safety_margin_kwh = -1",
            "tariff.safety_margin_kwh: must be a finite number ≥ 0",
        ),
        (
            "release_margin_kwh = 0.3",
            "release_margin_kwh = nan",
            "guard.release_margin_kwh: ",
        ),
        (
            "{ to_kw = 2, price = 131 }",
            "{ price = 131 }",
            "tariff.tiers[0].to_kw: required on all but the last tier",
        ),
        (
            "{ price = 21473 }",
            "{ to_kw = 600, price = 21473 }",
            "tariff.tiers[14].to_kw: the last tier must be open-ended",
        ),
        (
            "{ to_kw = 5, price = 233 }",
            "{ to_kw = 1, price = 233 }",
            "tariff.tiers[1].to_kw: tier 1: upper bound 1 kW must be greater",
        ),
        (
            "{ to_kw = 2, price = 131 }",
            "{ to_kw = -2, price = 131 }",
            "tariff.tiers[0].to_kw: tier 0: upper bound -2 kW must be a positive",
        ),
        (
            "{ to_kw = 2, price = 131 }",
            "{ to_kw = 2, price = -1 }",
            "tariff.tiers[0].price: ",
        ),
        (
            "{ price = 21473 }",
            "{ price = -1 }",
            "tariff.tiers[14].price: ",
        ),
        (
            "id = \"bathroom\"",
            "id = \"Bathroom\"",
            "device[0].id: device id \"Bathroom\" may only contain",
        ),
        (
            "id = \"laundry\"",
            "id = \"bathroom\"",
            "device[1].id: duplicate id \"bathroom\"",
        ),
        (
            "get = \"zwave/Bathroom/Floor_bathroom/67/1/setpoint/1\"",
            "get = \"\"",
            "device[0].setpoint.get: ",
        ),
        (
            "set = \"zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set\"",
            "set = \"a/+\"",
            "device[0].setpoint.set: ",
        ),
        (
            "set = \"zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set\"",
            "set = \"s\"\nunit = \"°F\"",
            "device[0].setpoint.unit: must be °C, got \"°F\"",
        ),
        (
            "set = \"zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set\"",
            "set = \"s\"\njson = \"a..b\"",
            "device[0].setpoint.json: \"a..b\" has an empty key",
        ),
        (
            "set = \"zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set\"",
            "set = \"s\"\ntemplate = \"{}\"",
            "device[0].setpoint.template: must contain {value}",
        ),
        (
            "get = \"zwave/Bathroom/Floor_bathroom/50/1/value/66049\"",
            "get = \"x/+\"",
            "device[0].power.get: ",
        ),
        (
            "unit = \"W\"\n",
            "unit = \"kWh\"\n",
            "device[0].power.unit: must be W or kW, got \"kWh\"",
        ),
        (
            "unit = \"W\"\n",
            "",
            "device[0].power.unit: required: W or kW",
        ),
        (
            "get = \"zwave/Bathroom/Floor_bathroom/50/1/value/65537\"",
            "get = \"#\"",
            "device[0].energy.get: ",
        ),
        (
            "unit = \"kWh\"\n",
            "unit = \"W\"\n",
            "device[0].energy.unit: must be Wh or kWh, got \"W\"",
        ),
        (
            "priority = 1",
            "priority = 1\nmin_setpoint = 30\nmax_setpoint = 20",
            "device[0].min_setpoint: 30 is above max_setpoint 20",
        ),
        (
            "priority = 1",
            "priority = 1\nmax_setpoint = -5",
            "device[0].max_setpoint: ",
        ),
        (
            "priority = 1",
            "priority = 1\nmin_setpoint = -5",
            "device[0].min_setpoint: ",
        ),
        (
            "priority = 1",
            "priority = 1\nshed_delta = -4",
            "device[0].shed_delta: ",
        ),
        (
            "nominal_kw = 0.6",
            "nominal_kw = 0",
            "device[1].nominal_kw: must be a finite number > 0",
        ),
        (
            "priority = 1",
            "priority = 1\nlearn_rate = 0",
            "device[0].learn_rate: must be a finite number > 0",
        ),
        (
            "priority = 1",
            "priority = 1\nlearn_rate = 1.5",
            "device[0].learn_rate: must be at most 1",
        ),
        (
            "priority = 1",
            "priority = 1\necho_tolerance = -1",
            "device[0].echo_tolerance: ",
        ),
        (
            "priority = 1",
            "priority = 1\nheating_threshold_kw = inf",
            "device[0].heating_threshold_kw: must be a finite number ≥ 0, got inf",
        ),
        (
            "priority = 1",
            "priority = 1\ndeadband = -0.1",
            "device[0].deadband: ",
        ),
    ];

    #[test]
    fn each_invalid_value_names_its_key() {
        for &(from, to, expected) in INVALID {
            let err = err_with(from, to);
            assert!(err.starts_with(expected), "{from} → {to}: got {err:?}");
        }
    }

    #[test]
    fn empty_tier_table_is_rejected() {
        let text = r#"
            [mqtt]
            host = "b"
            [meter]
            topic = "han"
            [tariff]
            tiers = []
            target_kw = 5
        "#;
        assert_eq!(err(text), "tariff.tiers: must not be empty");
    }

    #[test]
    fn the_charger_is_optional_and_documented_with_defaults() {
        // Uncommenting the example's block (with credentials from the environment) gives
        // exactly the defaults.
        let text = format!("{EXAMPLE}{}", example_easee_charger());
        let env = |k: &str| match k {
            ENV_EASEE_USERNAME => Some("me@example.com".to_owned()),
            ENV_EASEE_PASSWORD => Some("s3cret".to_owned()),
            _ => None,
        };
        let c = parse(&text, &env).unwrap();
        // Empty variables don't hide the file's values.
        let empty = |_: &str| Some(String::new());
        assert_eq!(
            parse(&with_charger("", ""), &empty)
                .unwrap()
                .easee
                .unwrap()
                .username,
            "u"
        );
        let easee = c.easee.unwrap();
        assert_eq!(easee.device, DeviceId::new("car").unwrap());
        assert_eq!(easee.serial, "EH000000");
        assert_eq!(easee.username, "me@example.com");
        assert_eq!(easee.password, "s3cret");
        assert_eq!(easee.api_url, "https://api.easee.com");
        assert_eq!(easee.poll_interval, SignedDuration::from_secs(30));
        assert_eq!(charger(&c.engine), Some(&ChargerConfig::default()));
        assert_eq!(
            c.topics.sheddable.last(),
            Some(&DeviceId::new("car").unwrap())
        );
        assert!(!format!("{easee:?}").contains("s3cret"));
        // The name defaults to the id.
        assert_eq!(
            charger(&ok(&with_charger("", "")).engine).unwrap().name,
            "car"
        );
    }

    #[test]
    fn the_example_maps_a_charger_to_topics() {
        use energybrain_core::charger::ChargerState::{Charging, Connected, NoCar, Offline};
        let c = ok(&format!("{EXAMPLE}{}", example_charger()));
        assert_eq!(c.easee, None);
        assert_eq!(charger(&c.engine), Some(&ChargerConfig::default()));
        assert_eq!(c.topics.chargers.len(), 1);
        let topics = &c.topics.chargers[0];
        let p = |s: &str| JsonPath::parse(s).unwrap();
        let field = |s: &str, unit| Field { json: p(s), unit };
        let states = [
            ("0", Offline),
            ("1", NoCar),
            ("2", Connected),
            ("3", Charging),
            ("4", Connected),
            ("5", Offline),
            ("6", Connected),
            ("7", Connected),
            ("8", NoCar),
        ]
        .map(|(k, v)| (k.to_owned(), v))
        .into_iter()
        .collect();
        assert_eq!(
            *topics,
            ChargerTopics {
                device: DeviceId::new("car").unwrap(),
                reading: ChargerRead {
                    topic: "easee/car/reading".to_owned(),
                    matches: Vec::new(),
                    time: Some(p("observed_at")),
                    state: p("op_mode"),
                    states,
                    power: field("power", Unit::Kw),
                    limit: field("dynamic_current", Unit::A),
                    session_energy: Some(field("session_energy", Unit::Kwh)),
                    ceiling: Some(field("max_current", Unit::A)),
                    offered: Some(field("offered_current", Unit::A)),
                    reachable: Some(p("cloud_connected")),
                },
                limit: Set {
                    topic: "easee/car/limit/set".to_owned(),
                    template: Some(r#"{"current":{value},"until":"{until}"}"#.to_owned()),
                },
                availability: Some(Availability {
                    topic: "easee/car/availability".to_owned(),
                    online: "online".to_owned(),
                    offline: "offline".to_owned(),
                }),
            }
        );
        // The smallest mapping: no time, optional fields or availability.
        let c = ok(&with_mapped("", LIMIT));
        let r = &c.topics.chargers[0].reading;
        assert_eq!(
            (r.time.as_ref(), r.ceiling.as_ref(), r.reachable.as_ref()),
            (None, None, None)
        );
        assert_eq!(r.limit.unit, Unit::A);
        assert_eq!(c.topics.chargers[0].availability, None);
    }

    #[test]
    fn a_mapped_charger_is_validated() {
        let bare =
            format!("{EXAMPLE}\n[[device]]\nid = \"car\"\nkind = \"ev_charger\"\npriority = 0\n");
        assert_eq!(err(&bare), "device[7].reading: required (or easee)");
        assert_eq!(
            err(&format!("{bare}{LIMIT}")),
            "device[7].reading: required (or easee)"
        );
        let cases = [
            ("", "", "device[7].limit: required with reading"),
            (
                "",
                "[device.easee]\nserial = \"x\"",
                "device[7].easee: either easee or reading, limit and availability, not both",
            ),
            (
                "stale_after_secs = 0",
                LIMIT,
                "device[7].stale_after_secs: must be at least 1",
            ),
            (
                "",
                "[device.limit]\nset = \"t\"",
                "device[7].limit.template: required: the payload with {value} and {until}",
            ),
            (
                "",
                "[device.limit]\nset = \"t\"\ntemplate = \"{value}\"",
                "device[7].limit.template: must contain {until}",
            ),
            (
                "",
                "[device.limit]\nset = \"t\"\ntemplate = \"{until}\"",
                "device[7].limit.template: must contain {value}",
            ),
            (
                "",
                "[device.limit]\nset = \"t/#\"\ntemplate = \"{value}{until}\"",
                "device[7].limit.set: must be a non-empty topic without wildcards",
            ),
        ];
        for (extra, tables, expected) in cases {
            assert_eq!(err(&with_mapped(extra, tables)), expected, "{tables}");
        }
    }

    #[test]
    fn a_mapped_chargers_reading_keys_are_validated() {
        let reading = [
            ("get = \"ev/car\"", "get = \"\"", "device[7].reading.get: "),
            (
                "get = \"ev/car\"",
                "get = \"ev/car\"\ntime = \"a.\"",
                "device[7].reading.time: ",
            ),
            (
                "get = \"ev/car\"",
                "get = \"ev/car\"\nmatch = { \"a..b\" = 1 }",
                "device[7].reading.match: ",
            ),
            (
                "\"3\" = \"charging\"",
                "\"3\" = \"plugged\"",
                "device[7].reading.state.map: \"plugged\" is not offline, no_car, connected or charging",
            ),
            (
                "map = { \"3\" = \"charging\" }",
                "map = {}",
                "device[7].reading.state.map: must map at least one value",
            ),
            (
                "json = \"s\"",
                "json = \"\"",
                "device[7].reading.state.json: ",
            ),
            (
                "unit = \"W\"",
                "unit = \"A\"",
                "device[7].reading.power.unit: must be W or kW, got \"A\"",
            ),
            (
                "json = \"p\", unit = \"W\"",
                "json = \"p\"",
                "device[7].reading.power.unit: required: W or kW",
            ),
            (
                "json = \"l\"",
                "json = \".\"",
                "device[7].reading.limit.json: ",
            ),
            (
                "limit = {",
                "ceiling = { json = \"c\", unit = \"mA\" }\nlimit = {",
                "device[7].reading.ceiling.unit: must be A, got \"mA\"",
            ),
            (
                "limit = {",
                "session_energy = { json = \"e\" }\nlimit = {",
                "device[7].reading.session_energy.unit: required: Wh or kWh",
            ),
            (
                "limit = {",
                "offered = { json = \"o\", unit = \"W\" }\nlimit = {",
                "device[7].reading.offered.unit: must be A, got \"W\"",
            ),
            (
                "limit = {",
                "reachable = { json = \"\" }\nlimit = {",
                "device[7].reading.reachable.json: ",
            ),
        ];
        for (from, to, expected) in reading {
            let text = with_mapped("", LIMIT);
            let at = text.rfind(from).unwrap();
            let text = format!("{}{to}{}", &text[..at], &text[at + from.len()..]);
            let e = err(&text);
            assert!(e.starts_with(expected), "{to}: got {e:?}");
        }
    }

    #[test]
    fn a_chargers_availability_is_validated() {
        for (table, expected) in [
            (
                "get = \"a\"\nonline = \"\"\noffline = \"0\"",
                "device[7].availability.online: must not be empty",
            ),
            (
                "get = \"a\"\nonline = \"1\"\noffline = \"\"",
                "device[7].availability.offline: must not be empty",
            ),
            (
                "get = \"a\"\nonline = \"1\"\noffline = \"1\"",
                "device[7].availability.offline: must differ from online",
            ),
            (
                "get = \"+\"\nonline = \"1\"\noffline = \"0\"",
                "device[7].availability.get: must be a non-empty topic without wildcards",
            ),
        ] {
            let text = with_mapped("", &format!("{LIMIT}\n[device.availability]\n{table}"));
            assert_eq!(err(&text), expected);
        }
    }

    #[test]
    fn charger_settings_are_converted() {
        let c = ok(&with_charger(
            "phases = 3\npause_allowed = true\nshed_allowed = false\nttl_minutes = 4\nmax_raise_step = 2",
            "api_url = \"http://127.0.0.1:9000/\"",
        ));
        assert_eq!(c.easee.unwrap().api_url, "http://127.0.0.1:9000");
        let ch = charger(&c.engine).unwrap();
        assert_eq!(ch.voltage, Volt::new(690.0));
        assert!(ch.pause_allowed);
        assert!(!ch.shed_allowed);
        assert_eq!(ch.ttl, SignedDuration::from_mins(4));
        assert_eq!(ch.max_raise_step, 2);
    }

    #[test]
    fn the_example_heat_pump_maps_its_command_and_remote() {
        let c = ok(EXAMPLE);
        let h = c
            .engine
            .devices
            .iter()
            .find_map(DeviceConfig::as_heat_pump)
            .unwrap();
        assert_eq!(
            *h,
            HeatPumpConfig {
                id: DeviceId::new("heat_pump").unwrap(),
                name: "Heat pump".to_owned(),
                priority: 7,
                setpoint: Celsius::new(24.0),
                shed_delta: CelsiusDelta::new(4.0),
                min_setpoint: Celsius::new(18.0),
                max_setpoint: Celsius::new(30.0),
                shed_allowed: true,
                nominal_kw: Kw::new(1.0),
                settings: HeatPumpSettings::default(),
            }
        );
        let (id, command) = &c.topics.commands[0];
        assert_eq!(id, &h.id);
        assert_eq!(command.topic, "cmnd/varmepumpe/IRhvac");
        assert!(
            command
                .template
                .as_ref()
                .unwrap()
                .contains(r#""Temp":{value}"#)
        );
        let condition = |path: &str, value: &str| Condition {
            path: JsonPath::parse(path).unwrap(),
            value: Scalar::Text(value.to_owned()),
        };
        let remote = c
            .topics
            .reads
            .iter()
            .find(|r| r.reading == Reading::HeatPumpRemote)
            .unwrap();
        assert_eq!(
            *remote,
            Read {
                device: h.id.clone(),
                reading: Reading::HeatPumpRemote,
                get: Get {
                    topic: "tele/varmepumpe/RESULT".to_owned(),
                    json: Some(JsonPath::parse("IrReceived.IRHVAC.Temp").unwrap()),
                    unit: Unit::Celsius,
                    matches: vec![
                        condition("IrReceived.IRHVAC.Celsius", "On"),
                        condition("IrReceived.IRHVAC.Vendor", "MITSUBISHI_AC"),
                    ],
                },
                heating: vec![
                    condition("IrReceived.IRHVAC.Mode", "Heat"),
                    condition("IrReceived.IRHVAC.Power", "On"),
                ],
            }
        );
        assert!(c.topics.sheddable.contains(&h.id));
    }

    const HEAT_PUMP: &str = r#"
        [[device]]
        id = "hp"
        kind = "heat_pump"
        priority = 1
        setpoint = 22
        [device.command]
        set = "cmnd/hp/IRhvac"
        template = '{"Temp":{value}}'
        [device.remote]
        get = "tele/hp/RESULT"
        json = "IRHVAC.Temp"
        match = { "IRHVAC.Model" = -1 }
        heating = { "IRHVAC.Mode" = "Heat" }
    "#;

    #[test]
    fn heat_pump_defaults_and_settings() {
        let c = ok(&minimal(HEAT_PUMP));
        let h = c.engine.devices[0].as_heat_pump().unwrap();
        assert_eq!((h.name.as_str(), h.shed_allowed), ("hp", true));
        assert_eq!(h.settings, HeatPumpSettings::default());
        assert_eq!(
            c.topics.reads[0].get.matches,
            [Condition {
                path: JsonPath::parse("IRHVAC.Model").unwrap(),
                value: Scalar::Integer(-1),
            }]
        );
        // The remote is optional, and so is a command's template.
        let bare = HEAT_PUMP.split("[device.remote]").next().unwrap();
        let c = ok(&minimal(
            &bare.replace("template = '{\"Temp\":{value}}'", "").replace(
                "setpoint = 22",
                "setpoint = 22\nname = \"Stue\"\nshed_allowed = false\nroom = \"living\"\n\
             override_minutes = 30\nmin_shed_minutes = 5\nsettle_secs = 60\n\
             repeat_after_secs = 30\nresend_minutes = 5",
            ),
        ));
        assert_eq!(c.topics.reads, []);
        assert_eq!(
            c.topics.commands,
            [(
                DeviceId::new("hp").unwrap(),
                Set {
                    topic: "cmnd/hp/IRhvac".to_owned(),
                    template: None,
                }
            )]
        );
        let h = c.engine.devices[0].as_heat_pump().unwrap();
        assert_eq!((h.name.as_str(), h.shed_allowed), ("Stue", false));
        assert_eq!(
            h.settings,
            HeatPumpSettings {
                override_duration: SignedDuration::from_mins(30),
                min_shed_duration: SignedDuration::from_mins(5),
                settle: SignedDuration::from_secs(60),
                repeat_after: SignedDuration::from_secs(30),
                resend_interval: SignedDuration::from_mins(5),
            }
        );
        assert_eq!(c.placements[0].room.as_str(), "living");
    }

    /// `HEAT_PUMP` with one substitution, and its error.
    fn heat_pump_err(from: &str, to: &str) -> String {
        assert!(HEAT_PUMP.contains(from), "{from}");
        err(&minimal(&HEAT_PUMP.replacen(from, to, 1)))
    }

    #[test]
    fn invalid_heat_pump_settings_name_their_key() {
        let cases = [
            (
                "setpoint = 22",
                "setpoint = 31",
                "device[0].setpoint: 31 is outside min_setpoint 18 – max_setpoint 30",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nmin_setpoint = 25",
                "device[0].setpoint: 22 is outside min_setpoint 25 – max_setpoint 30",
            ),
            (
                "setpoint = 22",
                "setpoint = -1",
                "device[0].setpoint: must be a finite number ≥ 0, got -1",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nmin_setpoint = -1",
                "device[0].min_setpoint: ",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nmax_setpoint = -1",
                "device[0].max_setpoint: ",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nshed_delta = -1",
                "device[0].shed_delta: ",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nnominal_kw = 0",
                "device[0].nominal_kw: ",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nrepeat_after_secs = 0",
                "device[0].repeat_after_secs: must be at least 1",
            ),
            (
                "setpoint = 22",
                "setpoint = 22\nrepeat_after_secs = 600",
                "device[0].repeat_after_secs: must be shorter than resend_minutes",
            ),
            ("id = \"hp\"", "id = \"HP\"", "device[0].id: "),
        ];
        for (from, to, expected) in cases {
            let e = heat_pump_err(from, to);
            assert!(
                e.starts_with(expected),
                "{e} does not start with {expected}"
            );
        }
    }

    #[test]
    fn invalid_heat_pump_properties_name_their_key() {
        let cases = [
            ("cmnd/hp/IRhvac", "cmnd/+/IRhvac", "device[0].command.set: "),
            (
                "'{\"Temp\":{value}}'",
                "'{\"Temp\":20}'",
                "device[0].command.template: must contain {value}",
            ),
            ("tele/hp/RESULT", "", "device[0].remote.get: "),
            (
                "json = \"IRHVAC.Temp\"",
                "json = \"IRHVAC.\"",
                "device[0].remote.json: \"IRHVAC.\" has an empty key",
            ),
            (
                "json = \"IRHVAC.Temp\"",
                "json = \"IRHVAC.Temp\"\nunit = \"W\"",
                "device[0].remote.unit: must be °C, got \"W\"",
            ),
            (
                "\"IRHVAC.Model\"",
                "\"IRHVAC..Model\"",
                "device[0].remote.match: \"IRHVAC..Model\" has an empty key",
            ),
            (
                "\"IRHVAC.Mode\"",
                "\"\"",
                "device[0].remote.heating: \"\" has an empty key",
            ),
        ];
        for (from, to, expected) in cases {
            let e = heat_pump_err(from, to);
            assert!(
                e.starts_with(expected),
                "{e} does not start with {expected}"
            );
        }
        for (from, to) in [
            // A remote is required to say where its temperature is.
            ("json = \"IRHVAC.Temp\"\n", ""),
            // A command is only written, and a remote only read.
            (
                "set = \"cmnd/hp/IRhvac\"",
                "set = \"cmnd/hp/IRhvac\"\nget = \"x\"",
            ),
            (
                "get = \"tele/hp/RESULT\"",
                "get = \"tele/hp/RESULT\"\nset = \"x\"",
            ),
            // Condition values are strings or whole numbers.
            ("\"IRHVAC.Model\" = -1", "\"IRHVAC.Model\" = 1.5"),
            ("[device.command]", "[device.tasmota_ir]"),
        ] {
            let e = heat_pump_err(from, to);
            assert!(e.contains("TOML parse error"), "{to}: {e}");
        }
        let no_command = HEAT_PUMP.replace(
            "[device.command]\n        set = \"cmnd/hp/IRhvac\"\n        template = '{\"Temp\":{value}}'",
            "",
        );
        assert!(err(&minimal(&no_command)).contains("missing field `command`"));
    }

    #[test]
    fn match_needs_a_json_payload() {
        let monitor = |json: &str| {
            minimal(&format!(
                "[[device]]\nid = \"m\"\nkind = \"monitor\"\n[device.power]\n\
                 get = \"t\"\nunit = \"W\"\n{json}match = {{ \"id\" = \"m\" }}\n"
            ))
        };
        assert_eq!(
            err(&monitor("")),
            "device[0].power.match: needs json: a plain number has no fields"
        );
        let c = ok(&monitor("json = \"power\"\n"));
        assert_eq!(c.topics.reads[0].get.matches.len(), 1);
    }

    #[test]
    fn monitors_map_power_and_energy() {
        let c = ok(&minimal(
            r#"
            [[device]]
            id = "heat_pump"
            name = "Heat pump"
            kind = "monitor"
            [device.power]
            get = "shelly/heat_pump/power"
            unit = "kW"
            [[device]]
            id = "sauna"
            kind = "monitor"
            [device.energy]
            get = "sauna/energy"
            unit = "Wh"
            "#,
        ));
        assert_eq!(
            c.engine.devices,
            [
                DeviceConfig::Monitor(MonitorConfig {
                    id: DeviceId::new("heat_pump").unwrap(),
                    name: "Heat pump".to_owned(),
                }),
                DeviceConfig::Monitor(MonitorConfig {
                    id: DeviceId::new("sauna").unwrap(),
                    name: "sauna".to_owned(),
                }),
            ]
        );
        let read = |id: &str, reading, topic: &str, unit| Read {
            device: DeviceId::new(id).unwrap(),
            reading,
            get: Get {
                topic: topic.to_owned(),
                json: None,
                unit,
                matches: Vec::new(),
            },
            heating: Vec::new(),
        };
        assert_eq!(
            c.topics.reads,
            [
                read(
                    "heat_pump",
                    Reading::MonitorPower,
                    "shelly/heat_pump/power",
                    Unit::Kw
                ),
                read("sauna", Reading::MonitorEnergy, "sauna/energy", Unit::Wh),
            ]
        );
        assert_eq!(c.topics.setpoints, []);
        assert_eq!(c.topics.sheddable, [], "monitors are never shed");
        let monitor = |properties: &str| {
            minimal(&format!(
                "[[device]]\nid = \"m\"\nkind = \"monitor\"\n{properties}"
            ))
        };
        assert_eq!(
            err(&monitor("")),
            "device[0].power: a monitor needs power, energy or both"
        );
        assert!(
            err(&monitor("[device.power]\nget = \"a/#\"\nunit = \"W\""))
                .starts_with("device[0].power.get: ")
        );
        assert!(
            err(&monitor("[device.energy]\nget = \"e\""))
                .starts_with("device[0].energy.unit: required: Wh or kWh")
        );
        assert!(
            err(&monitor("[device.setpoint]\nget = \"s\"\nset = \"t\""))
                .contains("unknown field `setpoint`")
        );
        assert!(
            err(&monitor(
                "priority = 1\n[device.power]\nget = \"p\"\nunit = \"W\""
            ))
            .contains("unknown field `priority`")
        );
        assert!(
            err(&minimal(
                "[[device]]\nid = \"M\"\nkind = \"monitor\"\n[device.power]\nget = \"p\"\nunit = \"W\""
            ))
            .starts_with("device[0].id: ")
        );
    }

    #[test]
    fn a_property_can_be_read_from_json_and_written_with_a_template() {
        let c = ok(&minimal(
            r#"
            [[device]]
            id = "z"
            kind = "floor"
            priority = 1
            [device.setpoint]
            get = "zigbee2mqtt/z"
            json = "current_heating_setpoint"
            unit = "°C"
            set = "zigbee2mqtt/z/set"
            template = '{"current_heating_setpoint": {value}}'
            [device.power]
            get = "zigbee2mqtt/z"
            json = "a.power"
            unit = "W"
            "#,
        ));
        let gets: Vec<_> = c
            .topics
            .reads
            .iter()
            .map(|r| {
                (
                    r.get.topic.as_str(),
                    r.get.json.as_ref().map(ToString::to_string),
                )
            })
            .collect();
        assert_eq!(
            gets,
            [
                ("zigbee2mqtt/z", Some("current_heating_setpoint".to_owned())),
                ("zigbee2mqtt/z", Some("a.power".to_owned())),
            ]
        );
        assert_eq!(
            c.topics.setpoints[0].1.template.as_deref(),
            Some(r#"{"current_heating_setpoint": {value}}"#)
        );
    }

    #[test]
    fn ids_are_one_namespace_and_chargers_can_be_many() {
        let text = with_charger("", "").replace("id = \"car\"", "id = \"hallway\"");
        assert_eq!(err(&text), "device[7].id: duplicate id \"hallway\"");
        let two = format!(
            "{}{}",
            with_charger("", ""),
            with_charger("", "")[EXAMPLE.len()..].replace("\"car\"", "\"van\"")
        );
        assert_eq!(
            err(&two),
            "device[8].easee: only one charger can use the Easee driver"
        );
        // Mapped chargers can be many, next to one on Easee.
        let van = with_mapped("", LIMIT)[EXAMPLE.len()..].replace("\"car\"", "\"van\"");
        let truck = with_charger("", "")[EXAMPLE.len()..].replace("\"car\"", "\"truck\"");
        let three = format!("{}{van}{truck}", with_mapped("", LIMIT));
        let c = ok(&three);
        let ids: Vec<_> = c
            .topics
            .chargers
            .iter()
            .map(|t| t.device.as_str())
            .collect();
        assert_eq!(ids, ["car", "van"]);
        assert_eq!(c.only_charger(), None, "three chargers");
        assert_eq!(c.easee.unwrap().device.as_str(), "truck");
        let one = ok(&with_mapped("", LIMIT));
        assert_eq!(one.only_charger().map(DeviceId::as_str), Some("car"));
        assert_eq!(ok(EXAMPLE).only_charger(), None, "no charger");
        assert!(
            err(&with_charger("", "").replace("id = \"car\"", "id = \"Car\""))
                .starts_with("device[7].id: device id")
        );
    }

    #[test]
    fn invalid_charger_settings_name_their_key() {
        let device = [
            ("phases = 0", "device[7].phases: "),
            ("phases = 4", "device[7].phases: "),
            ("min_current = 5", "device[7].min_current: "),
            ("max_current = 6", "device[7].max_current: "),
            ("max_current = 41", "device[7].max_current: "),
            ("stale_after_secs = 30", "device[7].stale_after_secs: "),
            ("ttl_minutes = 1", "device[7].ttl_minutes: "),
            ("max_raise_step = 0", "device[7].max_raise_step: "),
            (
                "charging_threshold_kw = -1",
                "device[7].charging_threshold_kw: ",
            ),
        ];
        for (line, expected) in device {
            let e = err(&with_charger(line, ""));
            assert!(e.starts_with(expected), "{line}: got {e:?}");
        }
        let driver = [
            ("serial = \"\"", "device[7].easee.serial: must not be empty"),
            (
                "username = \"\"",
                "device[7].easee.username: required (or set ENERGYBRAIN_EASEE_USERNAME)",
            ),
            (
                "password = \"\"",
                "device[7].easee.password: required (or set ENERGYBRAIN_EASEE_PASSWORD)",
            ),
            ("api_url = \"ftp://x\"", "device[7].easee.api_url: "),
            (
                "poll_interval_secs = 9",
                "device[7].easee.poll_interval_secs: ",
            ),
        ];
        for (line, expected) in driver {
            let key = line.split(" = ").next().unwrap();
            let base = with_charger("", "");
            let text = match base.find(&format!("\n{key} = ")) {
                Some(at) if at > EXAMPLE.len() => {
                    let start = at + 1;
                    let end = start + base[start..].find('\n').unwrap();
                    format!("{}{line}{}", &base[..start], &base[end..])
                }
                _ => format!("{base}{line}\n"),
            };
            let e = err(&text);
            assert!(e.starts_with(expected), "{line}: got {e:?}");
        }
    }
}
