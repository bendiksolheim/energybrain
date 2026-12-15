//! The property mapping: how a device's properties are read from, and written to, MQTT.
//!
//! A kind is a set of properties (a heater's `setpoint`, `power` and `energy`). Each property
//! is a sub-table of its `[[device]]`, mapping it to topics:
//!
//! - `get`: the topic energybrain reads it from;
//! - `json`: a dotted path to a JSON number in the payload, e.g. `ENERGY.Power`; left out,
//!   the payload is a plain number;
//! - `unit`: what the device sends it in, required where the property takes more than one;
//! - `match`: conditions a JSON payload must meet to be read at all, each a dotted path and
//!   the value found there; a message that fails one is someone else's, and is ignored;
//! - `set`: the topic energybrain writes it to, for a property that is written;
//! - `template`: the payload of a write, with [`VALUE`] where the value goes; left out, a
//!   plain number.
//!
//! A heater's `setpoint` may leave out `get` (and with it `json`, `unit` and `match`): the
//! heater is then written only. A write-only heater's `remote` also has `heating`: conditions
//! that say the unit is heating, at the temperature at `json`. A matching message that fails
//! one says it is not heating.

use std::collections::BTreeMap;
use std::fmt;

use energybrain_core::charger::ChargerState;
use energybrain_core::ids::DeviceId;
use serde::Deserialize;

use crate::{ConfigError, invalid, topic};

/// The placeholder for the value in a `set` template.
pub const VALUE: &str = "{value}";

/// A unit a device sends a value in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Watt.
    W,
    /// Kilowatt.
    Kw,
    /// Watt-hour.
    Wh,
    /// Kilowatt-hour.
    Kwh,
    /// Degree Celsius.
    Celsius,
    /// Ampere.
    A,
}

impl Unit {
    /// As written in the configuration.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::W => "W",
            Self::Kw => "kW",
            Self::Wh => "Wh",
            Self::Kwh => "kWh",
            Self::Celsius => "°C",
            Self::A => "A",
        }
    }

    /// The factor from this unit to core's unit of the same quantity (kW, kWh, °C, A).
    pub fn to_core(self) -> f64 {
        match self {
            Self::W | Self::Wh => 1e-3,
            Self::Kw | Self::Kwh | Self::Celsius | Self::A => 1.0,
        }
    }
}

/// A dotted path to a value in a JSON payload, as object keys from the top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JsonPath(Vec<String>);

impl JsonPath {
    /// The keys, outermost first.
    pub fn keys(&self) -> &[String] {
        &self.0
    }

    /// A path from its dotted form; every key must be non-empty.
    pub fn parse(path: &str) -> Result<Self, String> {
        let keys: Vec<String> = path.split('.').map(str::to_owned).collect();
        if keys.iter().any(String::is_empty) {
            return Err(format!("{path:?} has an empty key"));
        }
        Ok(Self(keys))
    }
}

impl fmt::Display for JsonPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.join("."))
    }
}

/// A value a condition looks for: text (`"On"`) or a whole number (`-1`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    /// Text, equal only to a JSON string.
    Text(String),
    /// A whole number, equal only to a JSON number.
    Integer(i64),
}

/// A condition on a JSON payload: `value` is at `path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Condition {
    /// Where, from the payload's top.
    pub path: JsonPath,
    /// What must be there.
    pub value: Scalar,
}

/// Where and how a property is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Get {
    /// The topic.
    pub topic: String,
    /// Where the number is in a JSON payload; `None` for a plain number.
    pub json: Option<JsonPath>,
    /// The unit the number is in.
    pub unit: Unit,
    /// What a JSON payload must hold to be read at all (`match`); empty for every payload.
    pub matches: Vec<Condition>,
}

/// Where and how a property is written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Set {
    /// The topic.
    pub topic: String,
    /// The payload, with [`VALUE`] where the value goes; `None` for a plain number.
    pub template: Option<String>,
}

/// A property energybrain reads, by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading {
    /// A heater's reported setpoint.
    HeaterSetpoint,
    /// A heater's power.
    HeaterPower,
    /// A heater's cumulative energy.
    HeaterEnergy,
    /// A monitor's power.
    MonitorPower,
    /// A monitor's cumulative energy.
    MonitorEnergy,
    /// A write-only heater's state, as its own remote set it.
    HeaterRemote,
}

impl Reading {
    /// The property's name, as its sub-table is named.
    pub fn property(self) -> &'static str {
        match self {
            Self::HeaterSetpoint => "setpoint",
            Self::HeaterPower | Self::MonitorPower => "power",
            Self::HeaterEnergy | Self::MonitorEnergy => "energy",
            Self::HeaterRemote => "remote",
        }
    }

    /// The units the property can be sent in.
    fn units(self) -> &'static [Unit] {
        match self {
            Self::HeaterSetpoint | Self::HeaterRemote => &[Unit::Celsius],
            Self::HeaterPower | Self::MonitorPower => &[Unit::W, Unit::Kw],
            Self::HeaterEnergy | Self::MonitorEnergy => &[Unit::Wh, Unit::Kwh],
        }
    }
}

/// One property of one device, read from a topic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Read {
    /// The device.
    pub device: DeviceId,
    /// The property.
    pub reading: Reading,
    /// Where and how.
    pub get: Get,
    /// What says the unit is heating (`heating`). Only a write-only heater's remote has any.
    pub heating: Vec<Condition>,
}

/// A property that is only read.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawGet {
    get: String,
    json: Option<String>,
    unit: Option<String>,
    #[serde(default)]
    r#match: BTreeMap<String, Scalar>,
}

/// A property that is written, and read too when it has `get`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawGetSet {
    get: Option<String>,
    json: Option<String>,
    unit: Option<String>,
    #[serde(default)]
    r#match: BTreeMap<String, Scalar>,
    set: String,
    template: Option<String>,
}

/// A property that is only written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawSet {
    set: String,
    template: Option<String>,
}

/// A write-only heater's remote: read like a [`RawGet`] whose `json` is required, plus
/// `heating`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawRemote {
    get: String,
    json: String,
    unit: Option<String>,
    #[serde(default)]
    r#match: BTreeMap<String, Scalar>,
    #[serde(default)]
    heating: BTreeMap<String, Scalar>,
}

/// Conditions from their table of dotted paths and values; `key` names the table.
fn conditions(key: &str, raw: BTreeMap<String, Scalar>) -> Result<Vec<Condition>, ConfigError> {
    raw.into_iter()
        .map(|(path, value)| {
            let path = JsonPath::parse(&path).map_err(|e| invalid(key, e))?;
            Ok(Condition { path, value })
        })
        .collect()
}

/// The unit `given` for a property that takes `units`; it may be left out when there is only
/// one. `key` names a key of the property's table.
fn unit(
    key: &dyn Fn(&str) -> String,
    units: &[Unit],
    given: Option<String>,
) -> Result<Unit, ConfigError> {
    let names = units
        .iter()
        .map(|u| u.as_str())
        .collect::<Vec<_>>()
        .join(" or ");
    match (given, units) {
        (None, [only]) => Ok(*only),
        (None, _) => Err(invalid(key("unit"), format!("required: {names}"))),
        (Some(u), _) => units
            .iter()
            .find(|x| x.as_str() == u)
            .copied()
            .ok_or_else(|| invalid(key("unit"), format!("must be {names}, got {u:?}"))),
    }
}

impl RawGet {
    /// `key` names a key of this property's table.
    pub(crate) fn validate(
        self,
        key: &dyn Fn(&str) -> String,
        device: &DeviceId,
        reading: Reading,
    ) -> Result<Read, ConfigError> {
        let unit = unit(key, reading.units(), self.unit)?;
        let json = self
            .json
            .map(|p| JsonPath::parse(&p).map_err(|e| invalid(key("json"), e)))
            .transpose()?;
        if json.is_none() && !self.r#match.is_empty() {
            return Err(invalid(
                key("match"),
                "needs json: a plain number has no fields",
            ));
        }
        Ok(Read {
            device: device.clone(),
            reading,
            get: Get {
                topic: topic(&key("get"), &self.get)?,
                json,
                unit,
                matches: conditions(&key("match"), self.r#match)?,
            },
            heating: Vec::new(),
        })
    }
}

impl RawSet {
    pub(crate) fn validate(self, key: &dyn Fn(&str) -> String) -> Result<Set, ConfigError> {
        if let Some(t) = &self.template
            && !t.contains(VALUE)
        {
            return Err(invalid(key("template"), format!("must contain {VALUE}")));
        }
        Ok(Set {
            topic: topic(&key("set"), &self.set)?,
            template: self.template,
        })
    }
}

impl RawRemote {
    pub(crate) fn validate(
        self,
        key: &dyn Fn(&str) -> String,
        device: &DeviceId,
    ) -> Result<Read, ConfigError> {
        let get = RawGet {
            get: self.get,
            json: Some(self.json),
            unit: self.unit,
            r#match: self.r#match,
        };
        let read = get.validate(key, device, Reading::HeaterRemote)?;
        Ok(Read {
            heating: conditions(&key("heating"), self.heating)?,
            ..read
        })
    }
}

impl RawGetSet {
    /// Whether the property is read (has `get`).
    pub(crate) fn is_read(&self) -> bool {
        self.get.is_some()
    }

    /// The property's read, if it has `get`, and its write. Without `get`, the keys that say
    /// how to read it are rejected.
    pub(crate) fn validate(
        self,
        key: &dyn Fn(&str) -> String,
        device: &DeviceId,
        reading: Reading,
    ) -> Result<(Option<Read>, Set), ConfigError> {
        if self.get.is_none() {
            let reading_keys = [
                ("json", self.json.is_some()),
                ("unit", self.unit.is_some()),
                ("match", !self.r#match.is_empty()),
            ];
            if let Some((k, _)) = reading_keys.iter().find(|(_, given)| *given) {
                return Err(invalid(key(k), "needs get: the property is not read"));
            }
        }
        let read = self
            .get
            .map(|get| {
                RawGet {
                    get,
                    json: self.json,
                    unit: self.unit,
                    r#match: self.r#match,
                }
                .validate(key, device, reading)
            })
            .transpose()?;
        let set = RawSet {
            set: self.set,
            template: self.template,
        }
        .validate(key)?;
        Ok((read, set))
    }
}

/// The placeholder for a charger limit's end time in its `set` template.
pub const UNTIL: &str = "{until}";

/// A number in a charger's reading: where it is, and its unit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    /// Where, from the payload's top.
    pub json: JsonPath,
    /// The unit it is in.
    pub unit: Unit,
}

/// How a charger's reading is read: one JSON snapshot, a field per property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargerRead {
    /// The topic.
    pub topic: String,
    /// What a payload must hold to be read at all (`match`).
    pub matches: Vec<Condition>,
    /// Where the reading's own RFC 3339 time is; `None` for the receive time.
    pub time: Option<JsonPath>,
    /// Where the state is.
    pub state: JsonPath,
    /// The device's state values (as strings) and the kind's state each means.
    pub states: BTreeMap<String, ChargerState>,
    /// Power.
    pub power: Field,
    /// The volatile limit in force.
    pub limit: Field,
    /// Session energy.
    pub session_energy: Option<Field>,
    /// The user's persistent maximum.
    pub ceiling: Option<Field>,
    /// What the car is offered.
    pub offered: Option<Field>,
    /// Where a JSON boolean says whether a write can reach the charger.
    pub reachable: Option<JsonPath>,
}

/// An availability topic (a Last Will): the payloads that mean online and offline.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Availability {
    /// The topic.
    pub topic: String,
    /// The payload that means online.
    pub online: String,
    /// The payload that means offline.
    pub offline: String,
}

/// How one charger is read and written over MQTT.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChargerTopics {
    /// The charger.
    pub device: DeviceId,
    /// Its reading.
    pub reading: ChargerRead,
    /// Where its limit is written; the template has [`VALUE`] and [`UNTIL`].
    pub limit: Set,
    /// Its availability topic, if it has one.
    pub availability: Option<Availability>,
}

/// A charger's `reading`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawChargerReading {
    get: String,
    time: Option<String>,
    #[serde(default)]
    r#match: BTreeMap<String, Scalar>,
    state: RawState,
    power: RawField,
    limit: RawField,
    session_energy: Option<RawField>,
    ceiling: Option<RawField>,
    offered: Option<RawField>,
    reachable: Option<RawFlag>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawState {
    json: String,
    map: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawField {
    json: String,
    unit: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFlag {
    json: String,
}

/// A charger's `availability`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawAvailability {
    get: String,
    online: String,
    offline: String,
}

fn path(key: &str, p: &str) -> Result<JsonPath, ConfigError> {
    JsonPath::parse(p).map_err(|e| invalid(key, e))
}

impl RawField {
    fn validate(self, key: &dyn Fn(&str) -> String, units: &[Unit]) -> Result<Field, ConfigError> {
        Ok(Field {
            json: path(&key("json"), &self.json)?,
            unit: unit(key, units, self.unit)?,
        })
    }
}

/// The kind's state a `map` value names.
fn kind_state(name: &str) -> Option<ChargerState> {
    [
        ChargerState::Offline,
        ChargerState::NoCar,
        ChargerState::Connected,
        ChargerState::Charging,
    ]
    .into_iter()
    .find(|s| state_name(*s) == name)
}

/// A state as `map` names it.
pub fn state_name(s: ChargerState) -> &'static str {
    match s {
        ChargerState::Offline => "offline",
        ChargerState::NoCar => "no_car",
        ChargerState::Connected => "connected",
        ChargerState::Charging => "charging",
    }
}

impl RawChargerReading {
    pub(crate) fn validate(self, key: &dyn Fn(&str) -> String) -> Result<ChargerRead, ConfigError> {
        let sub = |p: &'static str| move |k: &str| key(&format!("{p}.{k}"));
        let map_key = key("state.map");
        if self.state.map.is_empty() {
            return Err(invalid(map_key, "must map at least one value"));
        }
        let states = self
            .state
            .map
            .into_iter()
            .map(|(from, to)| {
                kind_state(&to).map(|s| (from, s)).ok_or_else(|| {
                    invalid(
                        &map_key,
                        format!("{to:?} is not offline, no_car, connected or charging"),
                    )
                })
            })
            .collect::<Result<_, _>>()?;
        let optional = |f: Option<RawField>, p: &'static str, units: &[Unit]| {
            f.map(|f| f.validate(&sub(p), units)).transpose()
        };
        Ok(ChargerRead {
            topic: topic(&key("get"), &self.get)?,
            matches: conditions(&key("match"), self.r#match)?,
            time: self.time.map(|t| path(&key("time"), &t)).transpose()?,
            state: path(&key("state.json"), &self.state.json)?,
            states,
            power: self.power.validate(&sub("power"), &[Unit::W, Unit::Kw])?,
            limit: self.limit.validate(&sub("limit"), &[Unit::A])?,
            session_energy: optional(
                self.session_energy,
                "session_energy",
                &[Unit::Wh, Unit::Kwh],
            )?,
            ceiling: optional(self.ceiling, "ceiling", &[Unit::A])?,
            offered: optional(self.offered, "offered", &[Unit::A])?,
            reachable: self
                .reachable
                .map(|r| path(&key("reachable.json"), &r.json))
                .transpose()?,
        })
    }
}

impl RawAvailability {
    pub(crate) fn validate(
        self,
        key: &dyn Fn(&str) -> String,
    ) -> Result<Availability, ConfigError> {
        for (k, v) in [("online", &self.online), ("offline", &self.offline)] {
            if v.is_empty() {
                return Err(invalid(key(k), "must not be empty"));
            }
        }
        if self.offline == self.online {
            return Err(invalid(key("offline"), "must differ from online"));
        }
        Ok(Availability {
            topic: topic(&key("get"), &self.get)?,
            online: self.online,
            offline: self.offline,
        })
    }
}

impl RawSet {
    /// A charger's limit: the template is required and must hold both placeholders.
    pub(crate) fn validate_limit(self, key: &dyn Fn(&str) -> String) -> Result<Set, ConfigError> {
        match &self.template {
            None => {
                return Err(invalid(
                    key("template"),
                    format!("required: the payload with {VALUE} and {UNTIL}"),
                ));
            }
            Some(t) if !t.contains(UNTIL) => {
                return Err(invalid(key("template"), format!("must contain {UNTIL}")));
            }
            Some(_) => {}
        }
        self.validate(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_read_as_written_and_scale_to_core_units() {
        let all = [
            Unit::W,
            Unit::Kw,
            Unit::Wh,
            Unit::Kwh,
            Unit::Celsius,
            Unit::A,
        ];
        let names: Vec<_> = all.iter().map(|u| u.as_str()).collect();
        assert_eq!(names, ["W", "kW", "Wh", "kWh", "°C", "A"]);
        let factors: Vec<_> = all.iter().map(|u| u.to_core()).collect();
        assert_eq!(factors, [1e-3, 1.0, 1e-3, 1.0, 1.0, 1.0]);
    }

    #[test]
    fn json_paths_are_dotted_keys() {
        let p = JsonPath::parse("ENERGY.Power").unwrap();
        assert_eq!(p.keys(), ["ENERGY", "Power"]);
        assert_eq!(p.to_string(), "ENERGY.Power");
        for bad in ["", "a.", ".a", "a..b"] {
            assert_eq!(
                JsonPath::parse(bad),
                Err(format!("{bad:?} has an empty key"))
            );
        }
    }

    #[test]
    fn readings_name_their_property() {
        let names = [
            Reading::HeaterSetpoint,
            Reading::HeaterPower,
            Reading::HeaterEnergy,
            Reading::MonitorPower,
            Reading::MonitorEnergy,
            Reading::HeaterRemote,
        ]
        .map(Reading::property);
        assert_eq!(
            names,
            ["setpoint", "power", "energy", "power", "energy", "remote"]
        );
    }
}
