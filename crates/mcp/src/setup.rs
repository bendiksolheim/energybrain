//! The `setup` tool: what the configuration says, for an LLM to reason about.
//! Numbers carry their unit in the key; durations are minutes.

use energybrain_config::Config;
use energybrain_core::charger::ChargerConfig;
use energybrain_core::device::DeviceConfig;
use energybrain_core::floor::FloorConfig;
use energybrain_core::heat_pump::HeatPumpConfig;
use energybrain_core::peaks::TOP_DAYS;
use jiff::SignedDuration;
use serde::Serialize;

/// The installation as configured. Runtime state (learned heating power, shed permission set
/// from HomeKit) is in the status.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Setup {
    /// IANA time zone every local time is in.
    pub time_zone: String,
    /// The grid company's capacity tariff.
    pub capacity_tariff: Tariff,
    /// Upper bound of the tier the guard keeps the month in.
    pub target_tier_kw: f64,
    /// Subtracted from the hour's allowed energy to give the guard's limit.
    pub safety_margin_kwh: f64,
    /// Hour-wide guard tuning.
    pub guard: Guard,
    /// The devices, in configuration order.
    pub devices: Vec<Device>,
}

/// The capacity tariff.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tariff {
    /// How the monthly tier is chosen.
    pub basis: String,
    /// The tiers, lowest first.
    pub tiers: Vec<Tier>,
}

/// One tier.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Tier {
    /// Inclusive lower bound.
    pub from_kw: f64,
    /// Exclusive upper bound; `None` for the top tier.
    pub to_kw: Option<f64>,
    /// Price per month.
    pub kr_per_month: f64,
}

/// Hour-wide guard tuning.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Guard {
    /// A shed device is released only while the projection is this far below the limit.
    pub release_margin_kwh: f64,
    /// At most one release (or charger raise) per this interval.
    pub restore_stagger_min: f64,
}

/// One device.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Device {
    /// Identifier.
    pub id: String,
    /// Display name.
    pub name: String,
    /// The room on the house plan, if placed.
    pub room: Option<String>,
    /// Kind-specific settings.
    #[serde(flatten)]
    pub kind: Kind,
}

/// A device's kind and its settings.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Kind {
    /// A floor-heating thermostat.
    Floor {
        /// Shed order across all devices: lower sheds first, restored last.
        priority: u8,
        /// Whether the guard may shed it (at startup; HomeKit can change it).
        shed_allowed: bool,
        /// How far below the user's setpoint it's set while shed.
        shed_delta_c: f64,
        /// Lowest setpoint ever written.
        min_setpoint_c: f64,
        /// Highest setpoint ever written.
        max_setpoint_c: f64,
        /// Load assumed until power is measured.
        nominal_kw: f64,
        /// Stays shed at least this long.
        min_shed_duration_min: f64,
        /// How long a user's change while shed keeps it out of shedding.
        override_duration_min: f64,
    },
    /// A heat pump, set back through its setpoint, with no readings.
    HeatPump {
        /// Shed order across all devices.
        priority: u8,
        /// Whether the guard may shed it (at startup; HomeKit can change it).
        shed_allowed: bool,
        /// The normal heating setpoint, until its remote is seen setting another.
        setpoint_c: f64,
        /// How far below its base it's set while shed.
        shed_delta_c: f64,
        /// Lowest setpoint ever written.
        min_setpoint_c: f64,
        /// Highest setpoint ever written.
        max_setpoint_c: f64,
        /// Assumed draw while heating, and the saving of a shed.
        nominal_kw: f64,
        /// Stays shed at least this long.
        min_shed_duration_min: f64,
        /// How long its remote, seen while shed, keeps it out of shedding.
        override_duration_min: f64,
        /// Every command is sent again after this long.
        repeat_after_s: f64,
        /// While shed, the held setpoint is sent again this often.
        resend_interval_min: f64,
    },
    /// An EV charger, limited through its dynamic current.
    EvCharger {
        /// Shed order across all devices.
        priority: u8,
        /// Whether the guard may limit it (at startup; HomeKit can change it).
        shed_allowed: bool,
        /// Whether the guard may pause charging (0 A).
        pause_allowed: bool,
        /// Power per ampere: 230 V per phase the car charges on.
        volts: f64,
        /// The lowest current a car charges at.
        min_current_a: f64,
        /// The charger's maximum.
        max_current_a: f64,
        /// At most this many pauses per hour.
        max_pauses_per_hour: u8,
        /// How long the user's own temporary limit keeps the guard away.
        override_duration_min: f64,
    },
    /// A load that is only measured, never controlled.
    Monitor,
}

/// The setup from a validated configuration.
pub fn setup(config: &Config) -> Setup {
    let e = &config.engine;
    let room = |id: &energybrain_core::ids::DeviceId| {
        config
            .placements
            .iter()
            .find(|p| &p.device == id)
            .map(|p| p.room.as_str().to_owned())
    };
    Setup {
        time_zone: e
            .calendar
            .time_zone()
            .iana_name()
            .unwrap_or("UTC")
            .to_owned(),
        capacity_tariff: Tariff {
            basis: format!(
                "The month's tier is set by the average of its {TOP_DAYS} highest days, each day \
                 counting with its highest hour's energy (kWh in one hour = average kW)."
            ),
            tiers: e
                .tariff
                .tiers()
                .map(|t| Tier {
                    from_kw: t.from.value(),
                    to_kw: t.to.map(energybrain_core::units::Kw::value),
                    kr_per_month: t.price.value(),
                })
                .collect(),
        },
        target_tier_kw: e.target.value(),
        safety_margin_kwh: e.safety_margin.value(),
        guard: Guard {
            release_margin_kwh: e.guard.release_margin.value(),
            restore_stagger_min: minutes(e.guard.restore_stagger),
        },
        devices: e
            .devices
            .iter()
            .map(|d| Device {
                id: d.id().as_str().to_owned(),
                name: d.name().to_owned(),
                room: room(d.id()),
                kind: kind(d),
            })
            .collect(),
    }
}

fn kind(device: &DeviceConfig) -> Kind {
    match device {
        DeviceConfig::Floor(f) => floor(f),
        DeviceConfig::HeatPump(h) => heat_pump(h),
        DeviceConfig::Charger(c) => charger(c),
        DeviceConfig::Monitor(_) => Kind::Monitor,
    }
}

fn floor(f: &FloorConfig) -> Kind {
    Kind::Floor {
        priority: f.priority,
        shed_allowed: f.shed_allowed,
        shed_delta_c: f.shed_delta.value(),
        min_setpoint_c: f.min_setpoint.value(),
        max_setpoint_c: f.max_setpoint.value(),
        nominal_kw: f.nominal_kw.value(),
        min_shed_duration_min: minutes(f.settings.min_shed_duration),
        override_duration_min: minutes(f.settings.override_duration),
    }
}

fn heat_pump(h: &HeatPumpConfig) -> Kind {
    Kind::HeatPump {
        priority: h.priority,
        shed_allowed: h.shed_allowed,
        setpoint_c: h.setpoint.value(),
        shed_delta_c: h.shed_delta.value(),
        min_setpoint_c: h.min_setpoint.value(),
        max_setpoint_c: h.max_setpoint.value(),
        nominal_kw: h.nominal_kw.value(),
        min_shed_duration_min: minutes(h.settings.min_shed_duration),
        override_duration_min: minutes(h.settings.override_duration),
        repeat_after_s: h.settings.repeat_after.as_secs_f64(),
        resend_interval_min: minutes(h.settings.resend_interval),
    }
}

fn charger(c: &ChargerConfig) -> Kind {
    Kind::EvCharger {
        priority: c.priority,
        shed_allowed: c.shed_allowed,
        pause_allowed: c.pause_allowed,
        volts: c.voltage.value(),
        min_current_a: c.min_current.value(),
        max_current_a: c.max_current.value(),
        max_pauses_per_hour: c.max_pauses_per_hour,
        override_duration_min: minutes(c.override_duration),
    }
}

fn minutes(d: SignedDuration) -> f64 {
    d.as_secs_f64() / 60.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXAMPLE: &str = include_str!("../../../docs/config.example.toml");

    fn example() -> Config {
        let monitor = format!(
            "{EXAMPLE}\n[[device]]\nid = \"sauna\"\nkind = \"monitor\"\n\
             [device.power]\nget = \"shellies/sauna/power\"\nunit = \"W\"\n\
             [[device]]\nid = \"car\"\nkind = \"ev_charger\"\npriority = 0\nroom = \"garage\"\n\
             [device.reading]\nget = \"ev/car\"\nstate = {{ json = \"s\", map = {{ \"3\" = \"charging\" }} }}\n\
             power = {{ json = \"p\", unit = \"W\" }}\nlimit = {{ json = \"l\", unit = \"A\" }}\n\
             [device.limit]\nset = \"ev/car/set\"\ntemplate = \"{{value}} {{until}}\"\n"
        );
        energybrain_config::parse(&monitor, &|_| None).unwrap()
    }

    #[test]
    fn the_example_setup() {
        insta::assert_json_snapshot!(setup(&example()));
    }

    #[test]
    fn a_fixed_offset_zone_reads_as_utc() {
        let mut config = example();
        config.engine.calendar = energybrain_core::time::LocalCalendar::new(
            jiff::tz::TimeZone::fixed(jiff::tz::offset(1)),
        );
        assert_eq!(setup(&config).time_zone, "UTC");
    }
}
