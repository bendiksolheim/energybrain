//! Devices: one list, each of a **kind**.
//!
//! A kind is what a device is and which lever it offers the guard: a [`Heater`] (setpoint),
//! a [`Charger`] (TTL'd current limit), or none at all: a [`Monitor`] is only read. How a
//! device is reached (its MQTT mapping) is the adapters' business; core only sees the kind's typed
//! inputs and outputs. Everything here is matched exhaustively, so a new kind is a compile
//! error wherever it must be handled.

use crate::charger::{Charger, ChargerConfig};
use crate::heater::{Heater, HeaterConfig, Override};
use crate::ids::DeviceId;
use crate::monitor::{Monitor, MonitorConfig};

/// The configuration of one device.
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceConfig {
    /// A heater: a floor-heating thermostat, a heat pump.
    Heater(HeaterConfig),
    /// An EV charger.
    Charger(ChargerConfig),
    /// A load that is only measured.
    Monitor(MonitorConfig),
}

impl DeviceConfig {
    /// The device id.
    pub fn id(&self) -> &DeviceId {
        match self {
            Self::Heater(h) => &h.id,
            Self::Charger(c) => &c.id,
            Self::Monitor(m) => &m.id,
        }
    }

    /// The display name.
    pub fn name(&self) -> &str {
        match self {
            Self::Heater(h) => &h.name,
            Self::Charger(c) => &c.name,
            Self::Monitor(m) => &m.name,
        }
    }

    /// Whether the guard can shed it (everything but monitors, which are only read).
    pub fn sheddable(&self) -> bool {
        match self {
            Self::Heater(_) | Self::Charger(_) => true,
            Self::Monitor(_) => false,
        }
    }

    /// The heater's configuration, if this is a heater.
    pub fn as_heater(&self) -> Option<&HeaterConfig> {
        match self {
            Self::Heater(h) => Some(h),
            Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The charger's configuration, if this is a charger.
    pub fn as_charger(&self) -> Option<&ChargerConfig> {
        match self {
            Self::Charger(c) => Some(c),
            Self::Heater(_) | Self::Monitor(_) => None,
        }
    }
}

/// A device and what is known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum Device {
    /// A heater.
    Heater(Heater),
    /// An EV charger.
    Charger(Charger),
    /// A monitor.
    Monitor(Monitor),
}

impl Device {
    /// A device nothing is known about yet.
    pub fn new(config: DeviceConfig) -> Self {
        match config {
            DeviceConfig::Heater(h) => Self::Heater(Heater::new(h)),
            DeviceConfig::Charger(c) => Self::Charger(Charger::new(c)),
            DeviceConfig::Monitor(m) => Self::Monitor(Monitor::new(m)),
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        match self {
            Self::Heater(h) => h.id(),
            Self::Charger(c) => c.id(),
            Self::Monitor(m) => m.id(),
        }
    }

    /// The display name.
    pub fn name(&self) -> &str {
        match self {
            Self::Heater(h) => &h.config.name,
            Self::Charger(c) => &c.config.name,
            Self::Monitor(m) => &m.config.name,
        }
    }

    /// The shed priority (lower sheds first), if the device can be shed.
    pub fn priority(&self) -> Option<u8> {
        match self {
            Self::Heater(h) => Some(h.config.priority),
            Self::Charger(c) => Some(c.config.priority),
            Self::Monitor(_) => None,
        }
    }

    /// The heater, if this is one.
    pub fn as_heater(&self) -> Option<&Heater> {
        match self {
            Self::Heater(h) => Some(h),
            Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The heater, if this is one.
    pub fn as_heater_mut(&mut self) -> Option<&mut Heater> {
        match self {
            Self::Heater(h) => Some(h),
            Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The charger, if this is one.
    pub fn as_charger(&self) -> Option<&Charger> {
        match self {
            Self::Charger(c) => Some(c),
            Self::Heater(_) | Self::Monitor(_) => None,
        }
    }

    /// The charger, if this is one.
    pub fn as_charger_mut(&mut self) -> Option<&mut Charger> {
        match self {
            Self::Charger(c) => Some(c),
            Self::Heater(_) | Self::Monitor(_) => None,
        }
    }

    /// The monitor, if this is one.
    pub fn as_monitor_mut(&mut self) -> Option<&mut Monitor> {
        match self {
            Self::Monitor(m) => Some(m),
            Self::Heater(_) | Self::Charger(_) => None,
        }
    }

    /// A heater's override slot, to expire it.
    pub fn manual_mut(&mut self) -> Option<&mut Option<Override>> {
        self.as_heater_mut().map(|h| &mut h.manual)
    }

    /// Records the runtime shed permission (from HomeKit; wins over the configuration).
    /// Returns whether the device can be shed at all.
    pub fn set_shed_allowed(&mut self, allowed: bool) -> bool {
        match self {
            Self::Heater(h) => h.shed_allowed_override = Some(allowed),
            Self::Charger(c) => c.shed_allowed_override = Some(allowed),
            Self::Monitor(_) => return false,
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::heater::tests::config;

    pub(crate) fn monitor(id: &str) -> MonitorConfig {
        MonitorConfig {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
        }
    }

    #[test]
    fn accessors_match_the_kind() {
        let heater = DeviceConfig::Heater(config("bathroom", 1));
        let charger = DeviceConfig::Charger(ChargerConfig::default());
        let meter = DeviceConfig::Monitor(monitor("heat_pump"));
        assert_eq!(heater.id().as_str(), "bathroom");
        assert_eq!(heater.name(), "bathroom");
        assert!(heater.as_heater().is_some() && heater.as_charger().is_none());
        assert_eq!(charger.id().as_str(), "car");
        assert_eq!(charger.name(), "Car");
        assert!(charger.as_heater().is_none() && charger.as_charger().is_some());
        assert_eq!(
            (meter.id().as_str(), meter.name()),
            ("heat_pump", "heat_pump")
        );
        assert!(meter.as_heater().is_none() && meter.as_charger().is_none());
        assert_eq!(
            [&heater, &charger, &meter].map(DeviceConfig::sheddable),
            [true, true, false]
        );

        let mut h = Device::new(heater);
        let mut c = Device::new(charger);
        let mut m = Device::new(meter);
        assert_eq!(
            (h.id().as_str(), h.name(), h.priority()),
            ("bathroom", "bathroom", Some(1))
        );
        assert_eq!(
            (c.id().as_str(), c.name(), c.priority()),
            ("car", "Car", Some(0))
        );
        assert_eq!(
            (m.id().as_str(), m.name(), m.priority()),
            ("heat_pump", "heat_pump", None)
        );
        assert!(h.as_heater().is_some() && h.as_charger().is_none());
        assert!(c.as_heater().is_none() && c.as_charger().is_some());
        assert!(m.as_heater().is_none() && m.as_charger().is_none());
        assert!(h.as_heater_mut().is_some() && h.as_charger_mut().is_none());
        assert!(c.as_heater_mut().is_none() && c.as_charger_mut().is_some());
        assert!(m.as_heater_mut().is_none() && m.as_charger_mut().is_none());
        assert!(m.as_monitor_mut().is_some());
        assert!(h.as_monitor_mut().is_none() && c.as_monitor_mut().is_none());
        assert!(h.manual_mut().is_some() && c.manual_mut().is_none() && m.manual_mut().is_none());
        assert!(h.set_shed_allowed(false) && c.set_shed_allowed(false));
        assert!(!m.set_shed_allowed(false));
        assert_eq!(h.as_heater().unwrap().shed_allowed_override, Some(false));
        assert_eq!(c.as_charger().unwrap().shed_allowed_override, Some(false));
    }
}
