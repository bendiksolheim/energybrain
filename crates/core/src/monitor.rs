//! Monitors (the `monitor` kind): power and/or energy readings of a load that is never
//! written, so the breakdown and the history show where the power goes (PLAN.md §11).

use jiff::Timestamp;

use crate::energy::HourlyCounter;
use crate::ids::DeviceId;
use crate::time::HourStart;
use crate::units::{Kw, Kwh};

/// Static configuration of one monitor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonitorConfig {
    /// Identifier, used in topics and storage.
    pub id: DeviceId,
    /// Human-readable name.
    pub name: String,
}

/// A monitor and its latest readings.
#[derive(Debug, Clone, PartialEq)]
pub struct Monitor {
    /// Static configuration.
    pub config: MonitorConfig,
    /// Last power reading (a last-known value, like a floor's).
    pub power: Option<(Kw, Timestamp)>,
    energy: HourlyCounter,
}

impl Monitor {
    /// A monitor nothing has been heard from yet.
    pub fn new(config: MonitorConfig) -> Self {
        Self {
            config,
            power: None,
            energy: HourlyCounter::default(),
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        &self.config.id
    }

    /// Records a power reading.
    pub fn on_power(&mut self, at: Timestamp, power: Kw) {
        self.power = Some((power, at));
    }

    /// Records the energy counter; returns the previous hour's energy once it is complete.
    pub fn on_energy(&mut self, at: Timestamp, total: Kwh) -> Option<(HourStart, Kwh)> {
        self.energy.record(at, total)
    }
}

/// A monitor's part of the status.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct MonitorStatus {
    /// Last power reading.
    pub power: Option<Kw>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floor::tests::ts;

    #[test]
    fn keeps_the_last_power_and_closes_hours() {
        let mut m = Monitor::new(MonitorConfig {
            id: DeviceId::new("heat_pump").unwrap(),
            name: "Heat pump".to_owned(),
        });
        assert_eq!(m.id().as_str(), "heat_pump");
        m.on_power(ts("2026-11-15T17:00:00Z"), Kw::new(1.2));
        assert_eq!(m.power, Some((Kw::new(1.2), ts("2026-11-15T17:00:00Z"))));
        assert_eq!(
            m.on_energy(ts("2026-11-15T17:00:10Z"), Kwh::new(10.0)),
            None
        );
        assert_eq!(
            m.on_energy(ts("2026-11-15T18:00:10Z"), Kwh::new(11.5)),
            Some((
                HourStart::containing(ts("2026-11-15T17:00:00Z")),
                Kwh::new(11.5) - Kwh::new(10.0)
            ))
        );
    }
}
