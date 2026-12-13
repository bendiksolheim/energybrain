//! The property mapping: how a device's properties are read from, and written to, MQTT.
//!
//! A kind is a set of properties (a floor's `setpoint`, `power` and `energy`). Each property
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
//! A heat pump's `remote` also has `heating`: conditions that say the unit is heating, at the
//! temperature at `json`. A matching message that fails one says it is not heating.

use std::collections::BTreeMap;
use std::fmt;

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
        }
    }

    /// The factor from this unit to core's unit of the same quantity (kW, kWh, °C).
    pub fn to_core(self) -> f64 {
        match self {
            Self::W | Self::Wh => 1e-3,
            Self::Kw | Self::Kwh | Self::Celsius => 1.0,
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
    /// A floor's reported setpoint.
    FloorSetpoint,
    /// A floor's power.
    FloorPower,
    /// A floor's cumulative energy.
    FloorEnergy,
    /// A monitor's power.
    MonitorPower,
    /// A monitor's cumulative energy.
    MonitorEnergy,
    /// A heat pump's state, as its own remote set it.
    HeatPumpRemote,
}

impl Reading {
    /// The property's name, as its sub-table is named.
    pub fn property(self) -> &'static str {
        match self {
            Self::FloorSetpoint => "setpoint",
            Self::FloorPower | Self::MonitorPower => "power",
            Self::FloorEnergy | Self::MonitorEnergy => "energy",
            Self::HeatPumpRemote => "remote",
        }
    }

    /// The units the property can be sent in.
    fn units(self) -> &'static [Unit] {
        match self {
            Self::FloorSetpoint | Self::HeatPumpRemote => &[Unit::Celsius],
            Self::FloorPower | Self::MonitorPower => &[Unit::W, Unit::Kw],
            Self::FloorEnergy | Self::MonitorEnergy => &[Unit::Wh, Unit::Kwh],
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
    /// What says the unit is heating (`heating`). Only a heat pump's remote has any.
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

/// A property that is read and written.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawGetSet {
    get: String,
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

/// A heat pump's remote: read like a [`RawGet`] whose `json` is required, plus `heating`.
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

impl RawGet {
    /// `key` names a key of this property's table.
    pub(crate) fn validate(
        self,
        key: &dyn Fn(&str) -> String,
        device: &DeviceId,
        reading: Reading,
    ) -> Result<Read, ConfigError> {
        let units = reading.units();
        let names = units
            .iter()
            .map(|u| u.as_str())
            .collect::<Vec<_>>()
            .join(" or ");
        let unit = match (self.unit, units) {
            (None, [only]) => *only,
            (None, _) => return Err(invalid(key("unit"), format!("required: {names}"))),
            (Some(u), _) => *units
                .iter()
                .find(|x| x.as_str() == u)
                .ok_or_else(|| invalid(key("unit"), format!("must be {names}, got {u:?}")))?,
        };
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
        let read = get.validate(key, device, Reading::HeatPumpRemote)?;
        Ok(Read {
            heating: conditions(&key("heating"), self.heating)?,
            ..read
        })
    }
}

impl RawGetSet {
    pub(crate) fn validate(
        self,
        key: &dyn Fn(&str) -> String,
        device: &DeviceId,
        reading: Reading,
    ) -> Result<(Read, Set), ConfigError> {
        let get = RawGet {
            get: self.get,
            json: self.json,
            unit: self.unit,
            r#match: self.r#match,
        };
        let read = get.validate(key, device, reading)?;
        let set = RawSet {
            set: self.set,
            template: self.template,
        }
        .validate(key)?;
        Ok((read, set))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_read_as_written_and_scale_to_core_units() {
        let all = [Unit::W, Unit::Kw, Unit::Wh, Unit::Kwh, Unit::Celsius];
        let names: Vec<_> = all.iter().map(|u| u.as_str()).collect();
        assert_eq!(names, ["W", "kW", "Wh", "kWh", "°C"]);
        let factors: Vec<_> = all.iter().map(|u| u.to_core()).collect();
        assert_eq!(factors, [1e-3, 1.0, 1e-3, 1.0, 1.0]);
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
            Reading::FloorSetpoint,
            Reading::FloorPower,
            Reading::FloorEnergy,
            Reading::MonitorPower,
            Reading::MonitorEnergy,
            Reading::HeatPumpRemote,
        ]
        .map(Reading::property);
        assert_eq!(
            names,
            ["setpoint", "power", "energy", "power", "energy", "remote"]
        );
    }
}
