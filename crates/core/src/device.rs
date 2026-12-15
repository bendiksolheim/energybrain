//! Devices: one list, each of a **kind**.
//!
//! A kind is what a device is and which lever it offers the guard: a [`Floor`] or a
//! [`HeatPump`] (setpoint), a [`Charger`] (TTL'd current limit), or none at all: a
//! [`Monitor`] is only read. How a
//! device is reached (its MQTT mapping) is the adapters' business; core only sees the kind's typed
//! inputs and outputs. Everything here is matched exhaustively, so a new kind is a compile
//! error wherever it must be handled.

use crate::charger::{Charger, ChargerConfig};
use crate::floor::{Floor, FloorConfig};
use crate::heat_pump::{HeatPump, HeatPumpConfig};
use crate::ids::DeviceId;
use crate::monitor::{Monitor, MonitorConfig};

/// The configuration of one device.
#[derive(Debug, Clone, PartialEq)]
pub enum DeviceConfig {
    /// A floor-heating thermostat.
    Floor(FloorConfig),
    /// A heat pump.
    HeatPump(HeatPumpConfig),
    /// An EV charger.
    Charger(ChargerConfig),
    /// A load that is only measured.
    Monitor(MonitorConfig),
}

impl DeviceConfig {
    /// The device id.
    pub fn id(&self) -> &DeviceId {
        match self {
            Self::Floor(f) => &f.id,
            Self::HeatPump(h) => &h.id,
            Self::Charger(c) => &c.id,
            Self::Monitor(m) => &m.id,
        }
    }

    /// The display name.
    pub fn name(&self) -> &str {
        match self {
            Self::Floor(f) => &f.name,
            Self::HeatPump(h) => &h.name,
            Self::Charger(c) => &c.name,
            Self::Monitor(m) => &m.name,
        }
    }

    /// Whether the guard can shed it (everything but monitors, which are only read).
    pub fn sheddable(&self) -> bool {
        match self {
            Self::Floor(_) | Self::HeatPump(_) | Self::Charger(_) => true,
            Self::Monitor(_) => false,
        }
    }

    /// The floor's configuration, if this is a floor.
    pub fn as_floor(&self) -> Option<&FloorConfig> {
        match self {
            Self::Floor(f) => Some(f),
            Self::HeatPump(_) | Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The heat pump's configuration, if this is a heat pump.
    pub fn as_heat_pump(&self) -> Option<&HeatPumpConfig> {
        match self {
            Self::HeatPump(h) => Some(h),
            Self::Floor(_) | Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The charger's configuration, if this is a charger.
    pub fn as_charger(&self) -> Option<&ChargerConfig> {
        match self {
            Self::Charger(c) => Some(c),
            Self::Floor(_) | Self::HeatPump(_) | Self::Monitor(_) => None,
        }
    }
}

/// A device and what is known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub enum Device {
    /// A floor.
    Floor(Floor),
    /// A heat pump.
    HeatPump(HeatPump),
    /// An EV charger.
    Charger(Charger),
    /// A monitor.
    Monitor(Monitor),
}

impl Device {
    /// A device nothing is known about yet.
    pub fn new(config: DeviceConfig) -> Self {
        match config {
            DeviceConfig::Floor(f) => Self::Floor(Floor::new(f)),
            DeviceConfig::HeatPump(h) => Self::HeatPump(HeatPump::new(h)),
            DeviceConfig::Charger(c) => Self::Charger(Charger::new(c)),
            DeviceConfig::Monitor(m) => Self::Monitor(Monitor::new(m)),
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        match self {
            Self::Floor(f) => f.id(),
            Self::HeatPump(h) => h.id(),
            Self::Charger(c) => c.id(),
            Self::Monitor(m) => m.id(),
        }
    }

    /// The display name.
    pub fn name(&self) -> &str {
        match self {
            Self::Floor(f) => &f.config.name,
            Self::HeatPump(h) => &h.config.name,
            Self::Charger(c) => &c.config.name,
            Self::Monitor(m) => &m.config.name,
        }
    }

    /// The shed priority (lower sheds first), if the device can be shed.
    pub fn priority(&self) -> Option<u8> {
        match self {
            Self::Floor(f) => Some(f.config.priority),
            Self::HeatPump(h) => Some(h.config.priority),
            Self::Charger(c) => Some(c.config.priority),
            Self::Monitor(_) => None,
        }
    }

    /// The floor, if this is one.
    pub fn as_floor(&self) -> Option<&Floor> {
        match self {
            Self::Floor(f) => Some(f),
            Self::HeatPump(_) | Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The floor, if this is one.
    pub fn as_floor_mut(&mut self) -> Option<&mut Floor> {
        match self {
            Self::Floor(f) => Some(f),
            Self::HeatPump(_) | Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The heat pump, if this is one.
    pub fn as_heat_pump(&self) -> Option<&HeatPump> {
        match self {
            Self::HeatPump(h) => Some(h),
            Self::Floor(_) | Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The heat pump, if this is one.
    pub fn as_heat_pump_mut(&mut self) -> Option<&mut HeatPump> {
        match self {
            Self::HeatPump(h) => Some(h),
            Self::Floor(_) | Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// The charger, if this is one.
    pub fn as_charger(&self) -> Option<&Charger> {
        match self {
            Self::Charger(c) => Some(c),
            Self::Floor(_) | Self::HeatPump(_) | Self::Monitor(_) => None,
        }
    }

    /// The charger, if this is one.
    pub fn as_charger_mut(&mut self) -> Option<&mut Charger> {
        match self {
            Self::Charger(c) => Some(c),
            Self::Floor(_) | Self::HeatPump(_) | Self::Monitor(_) => None,
        }
    }

    /// The monitor, if this is one.
    pub fn as_monitor_mut(&mut self) -> Option<&mut Monitor> {
        match self {
            Self::Monitor(m) => Some(m),
            Self::Floor(_) | Self::HeatPump(_) | Self::Charger(_) => None,
        }
    }

    /// A thermostat's override slot (floors and heat pumps), to expire it.
    pub fn manual_mut(&mut self) -> Option<&mut Option<crate::floor::Override>> {
        match self {
            Self::Floor(f) => Some(&mut f.manual),
            Self::HeatPump(h) => Some(&mut h.manual),
            Self::Charger(_) | Self::Monitor(_) => None,
        }
    }

    /// Records the runtime shed permission (from HomeKit; wins over the configuration).
    /// Returns whether the device can be shed at all.
    pub fn set_shed_allowed(&mut self, allowed: bool) -> bool {
        match self {
            Self::Floor(f) => f.shed_allowed_override = Some(allowed),
            Self::HeatPump(h) => h.shed_allowed_override = Some(allowed),
            Self::Charger(c) => c.shed_allowed_override = Some(allowed),
            Self::Monitor(_) => return false,
        }
        true
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::floor::tests::config;

    pub(crate) fn monitor(id: &str) -> MonitorConfig {
        MonitorConfig {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
        }
    }

    #[test]
    fn accessors_match_the_kind() {
        let floor = DeviceConfig::Floor(config("bathroom", 1));
        let charger = DeviceConfig::Charger(ChargerConfig::default());
        let meter = DeviceConfig::Monitor(monitor("heat_pump"));
        assert_eq!(floor.id().as_str(), "bathroom");
        assert_eq!(floor.name(), "bathroom");
        assert!(floor.as_floor().is_some() && floor.as_charger().is_none());
        assert_eq!(charger.id().as_str(), "car");
        assert_eq!(charger.name(), "Car");
        assert!(charger.as_floor().is_none() && charger.as_charger().is_some());
        assert_eq!(
            (meter.id().as_str(), meter.name()),
            ("heat_pump", "heat_pump")
        );
        assert!(meter.as_floor().is_none() && meter.as_charger().is_none());
        assert_eq!(
            [&floor, &charger, &meter].map(DeviceConfig::sheddable),
            [true, true, false]
        );

        let mut f = Device::new(floor);
        let mut c = Device::new(charger);
        let mut m = Device::new(meter);
        assert_eq!(
            (f.id().as_str(), f.name(), f.priority()),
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
        assert!(f.as_floor().is_some() && f.as_charger().is_none());
        assert!(c.as_floor().is_none() && c.as_charger().is_some());
        assert!(m.as_floor().is_none() && m.as_charger().is_none());
        assert!(f.as_floor_mut().is_some() && f.as_charger_mut().is_none());
        assert!(c.as_floor_mut().is_none() && c.as_charger_mut().is_some());
        assert!(m.as_floor_mut().is_none() && m.as_charger_mut().is_none());
        assert!(m.as_monitor_mut().is_some());
        assert!(f.as_monitor_mut().is_none() && c.as_monitor_mut().is_none());
        assert!(f.manual_mut().is_some() && c.manual_mut().is_none() && m.manual_mut().is_none());
        assert!(f.set_shed_allowed(false) && c.set_shed_allowed(false));
        assert!(!m.set_shed_allowed(false));
        assert_eq!(f.as_floor().unwrap().shed_allowed_override, Some(false));
        assert_eq!(c.as_charger().unwrap().shed_allowed_override, Some(false));
    }

    #[test]
    fn heat_pump_accessors() {
        let hc = DeviceConfig::HeatPump(crate::heat_pump::tests::config("heat_pump", 7));
        assert_eq!((hc.id().as_str(), hc.name()), ("heat_pump", "heat_pump"));
        assert!(hc.sheddable() && hc.as_heat_pump().is_some());
        assert!(hc.as_floor().is_none() && hc.as_charger().is_none());
        assert!(
            DeviceConfig::Floor(config("bathroom", 1))
                .as_heat_pump()
                .is_none()
        );
        let mut h = Device::new(hc);
        assert_eq!(
            (h.id().as_str(), h.name(), h.priority()),
            ("heat_pump", "heat_pump", Some(7))
        );
        assert!(h.as_heat_pump().is_some() && h.as_heat_pump_mut().is_some());
        assert!(h.as_floor().is_none() && h.as_floor_mut().is_none());
        assert!(h.as_charger().is_none() && h.as_charger_mut().is_none());
        assert!(h.as_monitor_mut().is_none() && h.manual_mut().is_some());
        let mut f = Device::new(DeviceConfig::Floor(config("bathroom", 1)));
        assert!(f.as_heat_pump().is_none() && f.as_heat_pump_mut().is_none());
        assert!(h.set_shed_allowed(false));
        assert_eq!(h.as_heat_pump().unwrap().shed_allowed_override, Some(false));
    }
}
