//! Devices: one list, each of a **kind** (PLAN.md §11).
//!
//! A kind is what a device is and which lever it offers the guard: a [`Floor`] (setpoint),
//! a [`Charger`] (TTL'd current limit). How a device is reached (its driver) is the
//! adapters' business; core only sees the kind's typed inputs and outputs. Everything here
//! is matched exhaustively, so a new kind is a compile error wherever it must be handled.

use crate::charger::{Charger, ChargerConfig};
use crate::floor::{Floor, FloorConfig};
use crate::ids::DeviceId;

/// The configuration of one device.
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceConfig {
    /// A floor-heating thermostat.
    Floor(FloorConfig),
    /// An EV charger.
    Charger(ChargerConfig),
}

impl DeviceConfig {
    /// The device id.
    pub fn id(&self) -> &DeviceId {
        match self {
            Self::Floor(f) => &f.id,
            Self::Charger(c) => &c.id,
        }
    }

    /// The display name.
    pub fn name(&self) -> &str {
        match self {
            Self::Floor(f) => &f.name,
            Self::Charger(c) => &c.name,
        }
    }

    /// The floor's configuration, if this is a floor.
    pub fn as_floor(&self) -> Option<&FloorConfig> {
        match self {
            Self::Floor(f) => Some(f),
            Self::Charger(_) => None,
        }
    }

    /// The charger's configuration, if this is a charger.
    pub fn as_charger(&self) -> Option<&ChargerConfig> {
        match self {
            Self::Floor(_) => None,
            Self::Charger(c) => Some(c),
        }
    }
}

/// A device and what is known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum Device {
    /// A floor.
    Floor(Floor),
    /// An EV charger.
    Charger(Charger),
}

impl Device {
    /// A device nothing is known about yet.
    pub fn new(config: DeviceConfig) -> Self {
        match config {
            DeviceConfig::Floor(f) => Self::Floor(Floor::new(f)),
            DeviceConfig::Charger(c) => Self::Charger(Charger::new(c)),
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        match self {
            Self::Floor(f) => f.id(),
            Self::Charger(c) => c.id(),
        }
    }

    /// The display name.
    pub fn name(&self) -> &str {
        match self {
            Self::Floor(f) => &f.config.name,
            Self::Charger(c) => &c.config.name,
        }
    }

    /// The shed priority (lower sheds first).
    pub fn priority(&self) -> u8 {
        match self {
            Self::Floor(f) => f.config.priority,
            Self::Charger(c) => c.config.priority,
        }
    }

    /// The floor, if this is one.
    pub fn as_floor(&self) -> Option<&Floor> {
        match self {
            Self::Floor(f) => Some(f),
            Self::Charger(_) => None,
        }
    }

    /// The floor, if this is one.
    pub fn as_floor_mut(&mut self) -> Option<&mut Floor> {
        match self {
            Self::Floor(f) => Some(f),
            Self::Charger(_) => None,
        }
    }

    /// The charger, if this is one.
    pub fn as_charger(&self) -> Option<&Charger> {
        match self {
            Self::Floor(_) => None,
            Self::Charger(c) => Some(c),
        }
    }

    /// The charger, if this is one.
    pub fn as_charger_mut(&mut self) -> Option<&mut Charger> {
        match self {
            Self::Floor(_) => None,
            Self::Charger(c) => Some(c),
        }
    }

    /// Records the runtime shed permission (from HomeKit; wins over the configuration).
    pub fn set_shed_allowed(&mut self, allowed: bool) {
        match self {
            Self::Floor(f) => f.shed_allowed_override = Some(allowed),
            Self::Charger(c) => c.shed_allowed_override = Some(allowed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floor::tests::config;

    #[test]
    fn accessors_match_the_kind() {
        let floor = DeviceConfig::Floor(config("bathroom", 1));
        let charger = DeviceConfig::Charger(ChargerConfig::default());
        assert_eq!(floor.id().as_str(), "bathroom");
        assert_eq!(floor.name(), "bathroom");
        assert!(floor.as_floor().is_some() && floor.as_charger().is_none());
        assert_eq!(charger.id().as_str(), "car");
        assert_eq!(charger.name(), "Car");
        assert!(charger.as_floor().is_none() && charger.as_charger().is_some());

        let mut f = Device::new(floor);
        let mut c = Device::new(charger);
        assert_eq!(
            (f.id().as_str(), f.name(), f.priority()),
            ("bathroom", "bathroom", 1)
        );
        assert_eq!((c.id().as_str(), c.name(), c.priority()), ("car", "Car", 0));
        assert!(f.as_floor().is_some() && f.as_charger().is_none());
        assert!(c.as_floor().is_none() && c.as_charger().is_some());
        assert!(f.as_floor_mut().is_some() && f.as_charger_mut().is_none());
        assert!(c.as_floor_mut().is_none() && c.as_charger_mut().is_some());
        f.set_shed_allowed(false);
        c.set_shed_allowed(false);
        assert_eq!(f.as_floor().unwrap().shed_allowed_override, Some(false));
        assert_eq!(c.as_charger().unwrap().shed_allowed_override, Some(false));
    }
}
