//! What goes into and comes out of the engine.

use jiff::Timestamp;

use crate::charger::{
    ChargerReading, ChargerStatus, ChargerTarget, ChargerWrite, ChargerWriteRecord,
};
use crate::energy::{Freshness, HourEnergy};
use crate::floor::Override;
use crate::guard::{GuardEvent, GuardStatus};
use crate::heat_pump::HeatPumpState;
use crate::ids::DeviceId;
use crate::mode::Mode;
use crate::monitor::MonitorStatus;
use crate::peaks::{DayPeak, HourLimit};
use crate::policy::Reason;
use crate::tariff::Tier;
use crate::time::HourStart;
use crate::units::{Ampere, Celsius, Kw, Kwh};

/// Something that happened in the outside world.
#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    /// Cumulative import register reading (normally hourly), at the meter's capture time.
    MeterCumulative {
        /// Capture time.
        at: Timestamp,
        /// Register value.
        total: Kwh,
    },
    /// Instant import power (every few seconds).
    MeterPower {
        /// Receive time.
        at: Timestamp,
        /// Power.
        power: Kw,
    },
    /// A floor's thermostat reported its setpoint.
    ThermostatSetpoint {
        /// The floor.
        device: DeviceId,
        /// Receive time.
        at: Timestamp,
        /// Reported setpoint.
        value: Celsius,
    },
    /// A floor reported its power.
    FloorPower {
        /// The floor.
        device: DeviceId,
        /// Receive time.
        at: Timestamp,
        /// Power.
        power: Kw,
    },
    /// A floor reported its cumulative energy counter.
    FloorEnergy {
        /// The floor.
        device: DeviceId,
        /// Receive time.
        at: Timestamp,
        /// Counter value.
        total: Kwh,
    },
    /// A command from a heat pump's own remote was seen.
    HeatPumpRemote {
        /// The heat pump.
        device: DeviceId,
        /// Receive time.
        at: Timestamp,
        /// What the remote set.
        state: HeatPumpState,
    },
    /// A monitor reported its power.
    MonitorPower {
        /// The monitor.
        device: DeviceId,
        /// Receive time.
        at: Timestamp,
        /// Power.
        power: Kw,
    },
    /// A monitor reported its cumulative energy counter.
    MonitorEnergy {
        /// The monitor.
        device: DeviceId,
        /// Receive time.
        at: Timestamp,
        /// Counter value.
        total: Kwh,
    },
    /// A reading of an EV charger.
    Charger {
        /// The charger.
        device: DeviceId,
        /// What it reported.
        reading: ChargerReading,
    },
    /// An EV charger's availability topic (a bridge's Last Will) said it is online or not.
    ChargerAvailability {
        /// The charger.
        device: DeviceId,
        /// Whether it is online.
        online: bool,
    },
    /// The user changed the mode.
    SetMode {
        /// When.
        at: Timestamp,
        /// New mode.
        mode: Mode,
    },
    /// The user allowed or forbade shedding a device.
    SetShedAllowed {
        /// The device.
        device: DeviceId,
        /// Whether shedding is allowed.
        allowed: bool,
    },
    /// Periodic evaluation.
    Tick {
        /// Now.
        at: Timestamp,
    },
}

/// A side effect the engine asks for.
#[derive(Debug, Clone, PartialEq)]
pub enum Output {
    /// Write a setpoint to a floor's thermostat (active mode only).
    WriteSetpoint {
        /// The floor.
        device: DeviceId,
        /// Setpoint.
        value: Celsius,
        /// Why.
        reasons: Vec<Reason>,
    },
    /// Observe mode: this setpoint write would have happened.
    WouldWriteSetpoint {
        /// The floor.
        device: DeviceId,
        /// Setpoint.
        value: Celsius,
        /// Why.
        reasons: Vec<Reason>,
    },
    /// Send a heat pump a command: on, heating at `setpoint` (active mode, and the one
    /// repeat of the restore made when leaving it).
    WriteHeatPump {
        /// The heat pump.
        device: DeviceId,
        /// Setpoint.
        setpoint: Celsius,
        /// Why.
        reasons: Vec<Reason>,
    },
    /// Observe mode: this heat pump command would have been sent.
    WouldWriteHeatPump {
        /// The heat pump.
        device: DeviceId,
        /// Setpoint.
        setpoint: Celsius,
        /// Why.
        reasons: Vec<Reason>,
    },
    /// Set a charger's dynamic current (active mode only).
    WriteCharger {
        /// The charger.
        device: DeviceId,
        /// The limit and its time to live.
        write: ChargerWrite,
        /// Why.
        reason: String,
    },
    /// Observe mode: this charger write would have happened.
    WouldWriteCharger {
        /// The charger.
        device: DeviceId,
        /// The limit and its time to live.
        write: ChargerWrite,
        /// Why.
        reason: String,
    },
    /// Store our last write to a charger, or clear it once released.
    PersistChargerWrite {
        /// The charger.
        device: DeviceId,
        /// The write, or `None` once released.
        write: Option<ChargerWriteRecord>,
    },
    /// Publish the current status (MQTT, HTTP).
    PublishStatus(Box<Status>),
    /// Store an hour's energy (upsert).
    PersistHour(HourEnergy),
    /// Store our last write to a floor or a heat pump (a heat pump's repeats aren't stored).
    PersistSetpointWrite {
        /// The floor or heat pump.
        device: DeviceId,
        /// Setpoint written.
        value: Celsius,
        /// When.
        at: Timestamp,
    },
    /// Store a floor's learned base setpoint.
    PersistFloorBase {
        /// The floor.
        device: DeviceId,
        /// Base.
        value: Celsius,
    },
    /// Store a heat pump's base, learned from its remote, with the configured setpoint it
    /// was learned under.
    PersistHeatPumpBase {
        /// The heat pump.
        device: DeviceId,
        /// Base.
        base: HeatPumpState,
        /// The configured setpoint at the time.
        configured: Celsius,
    },
    /// Store or clear a floor's or heat pump's override.
    PersistOverride {
        /// The floor or heat pump.
        device: DeviceId,
        /// The override, or `None` when it ended.
        manual: Option<Override>,
    },
    /// Store a device's energy for one hour (from its own counter).
    PersistDeviceHour {
        /// The device.
        device: DeviceId,
        /// Hour.
        hour: HourStart,
        /// Energy.
        kwh: Kwh,
    },
    /// Store a floor's learned heating power.
    PersistFloorStats {
        /// The floor.
        device: DeviceId,
        /// Learned power while heating.
        heating_kw: Kw,
    },
    /// Store the mode.
    PersistMode(Mode),
    /// Store a device's runtime shed permission.
    PersistShedAllowed {
        /// The device.
        device: DeviceId,
        /// Whether shedding is allowed.
        allowed: bool,
    },
    /// Append to the event log.
    PersistEvent(Event),
}

/// An entry in the event log.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Event {
    /// When.
    pub at: Timestamp,
    /// Mode at the time (so observe-mode sheds read as "would shed").
    pub mode: Mode,
    /// What happened.
    pub kind: EventKind,
}

/// What an [`Event`] records.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    /// A guard decision.
    Guard {
        /// What the guard did.
        event: GuardEvent,
    },
    /// The user overrode a shed floor or heat pump.
    Override {
        /// The floor or heat pump.
        device: DeviceId,
        /// The user's setpoint (`setpoint` in JSON, which would otherwise read
        /// `"value": {"value": …}`).
        #[serde(rename = "setpoint")]
        value: Celsius,
        /// When it ends.
        until: Timestamp,
    },
    /// The user set a temporary limit on a charger: the guard leaves it alone.
    ChargerOverride {
        /// The charger.
        device: DeviceId,
        /// The user's limit.
        current: Ampere,
        /// When it ends.
        until: Timestamp,
    },
    /// An override ended.
    OverrideExpired {
        /// The floor or heat pump.
        device: DeviceId,
    },
    /// A command from a heat pump's remote was seen: its new base.
    RemoteSeen {
        /// The heat pump.
        device: DeviceId,
        /// The heating setpoint, or `None` for off or another mode.
        setpoint: Option<Celsius>,
    },
    /// The mode changed.
    ModeChanged {
        /// Previous mode.
        from: Mode,
        /// New mode.
        to: Mode,
    },
}

/// Everything worth showing about the current state.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Status {
    /// When this status was computed.
    pub at: Timestamp,
    /// Mode.
    pub mode: Mode,
    /// Guard state.
    pub guard: GuardStatus,
    /// Running hour.
    pub hour: HourStart,
    /// Energy used so far this hour.
    pub used: Kwh,
    /// Projection for the hour.
    pub projected: Option<Kwh>,
    /// Moving-average power.
    pub power: Option<Kw>,
    /// Meter freshness.
    pub freshness: Freshness,
    /// When the meter last reported power.
    pub meter_last_seen: Option<Timestamp>,
    /// This hour's limit.
    pub limit: HourLimit,
    /// The month's top days, highest first.
    pub top_days: Vec<DayPeak>,
    /// Their average.
    pub top_average: Kw,
    /// The tier that average falls in.
    pub tier: Tier,
    /// Every configured device, in configuration order.
    pub devices: Vec<DeviceStatus>,
}

impl Status {
    /// The floors, in configuration order.
    pub fn floors(&self) -> impl Iterator<Item = (&DeviceStatus, &FloorStatus)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            DeviceDetail::Floor(f) => Some((d, f)),
            DeviceDetail::HeatPump(_) | DeviceDetail::Charger(_) | DeviceDetail::Monitor(_) => None,
        })
    }

    /// The heat pumps, in configuration order.
    pub fn heat_pumps(&self) -> impl Iterator<Item = (&DeviceStatus, &HeatPumpStatus)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            DeviceDetail::HeatPump(h) => Some((d, h)),
            DeviceDetail::Floor(_) | DeviceDetail::Charger(_) | DeviceDetail::Monitor(_) => None,
        })
    }

    /// The chargers, in configuration order.
    pub fn chargers(&self) -> impl Iterator<Item = (&DeviceStatus, &ChargerStatus)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            DeviceDetail::Charger(c) => Some((d, c)),
            DeviceDetail::Floor(_) | DeviceDetail::HeatPump(_) | DeviceDetail::Monitor(_) => None,
        })
    }
}

/// A device's current load: measured, or the best estimate (a floor before its first power
/// report, a heat pump always).
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Load {
    /// The power.
    pub power: Kw,
    /// Whether it is an estimate rather than a reading.
    pub estimated: bool,
}

/// One device's part of [`Status`]: `{"id", "name", "priority", "load", "kind", …kind
/// fields}` in JSON.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct DeviceStatus {
    /// The device.
    pub id: DeviceId,
    /// Display name.
    pub name: String,
    /// Shed priority (lower sheds first); `None` for a device that can't be shed.
    pub priority: Option<u8>,
    /// Its current load, if known.
    pub load: Option<Load>,
    /// What its kind reports.
    #[serde(flatten)]
    pub detail: DeviceDetail,
}

/// Whether a sheddable device is shed, and whether it may be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShedState {
    /// The guard sheds it (a floor at its cap, a charger limited).
    pub shed: bool,
    /// Shedding is allowed.
    pub allowed: bool,
}

impl DeviceStatus {
    /// The device's shed state, if it can be shed.
    pub fn shed_state(&self) -> Option<ShedState> {
        match &self.detail {
            DeviceDetail::Floor(f) => Some(ShedState {
                shed: f.shed,
                allowed: f.shed_allowed,
            }),
            DeviceDetail::HeatPump(h) => Some(ShedState {
                shed: h.shed,
                allowed: h.shed_allowed,
            }),
            DeviceDetail::Charger(c) => Some(ShedState {
                shed: c.limit.is_some(),
                allowed: c.shed_allowed,
            }),
            DeviceDetail::Monitor(_) => None,
        }
    }
}

/// The kind-specific part of a [`DeviceStatus`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceDetail {
    /// A floor.
    Floor(FloorStatus),
    /// A heat pump.
    HeatPump(HeatPumpStatus),
    /// An EV charger.
    #[serde(rename = "ev_charger")]
    Charger(ChargerStatus),
    /// A monitor.
    Monitor(MonitorStatus),
}

/// A floor's part of [`Status`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct FloorStatus {
    /// The user's setpoint.
    pub base: Option<Celsius>,
    /// What the thermostat reports.
    pub reported: Option<Celsius>,
    /// What the engine wants.
    pub decision: Option<Celsius>,
    /// Why.
    pub reasons: Vec<Reason>,
    /// Whether the guard sheds it.
    pub shed: bool,
    /// Whether shedding is allowed.
    pub shed_allowed: bool,
    /// Active override end, if any.
    pub override_until: Option<Timestamp>,
    /// Last reported power.
    pub power: Option<Kw>,
    /// Learned heating power (`heating_power` in JSON, where the unit is part of the value).
    #[serde(rename = "heating_power")]
    pub heating_kw: Option<Kw>,
}

/// A heat pump's part of [`Status`].
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct HeatPumpStatus {
    /// The heating setpoint the user wants; `None` while the remote has it off or in another
    /// mode.
    pub base: Option<Celsius>,
    /// What the engine wants.
    pub decision: Option<Celsius>,
    /// Why.
    pub reasons: Vec<Reason>,
    /// Our last command (the unit can't report its setpoint).
    pub sent: Option<Celsius>,
    /// Whether the guard sheds it.
    pub shed: bool,
    /// Whether shedding is allowed.
    pub shed_allowed: bool,
    /// Active override end, if any.
    pub override_until: Option<Timestamp>,
}

/// A snapshot of [`Status`] kept for the history graphs (taken about once a minute).
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// When the status was computed.
    pub at: Timestamp,
    /// Mode.
    pub mode: Mode,
    /// Guard state.
    pub guard: GuardStatus,
    /// Moving-average power.
    pub power: Option<Kw>,
    /// Energy used so far in the running hour.
    pub used: Kwh,
    /// Projection for the hour.
    pub projected: Option<Kwh>,
    /// The hour's allowed energy, before the safety margin.
    pub allowed: Kwh,
    /// What the guard acts on.
    pub limit: Kwh,
    /// Per-device part, in status order.
    pub devices: Vec<DeviceSample>,
}

/// One device's part of a [`Sample`].
#[derive(Debug, Clone, PartialEq)]
pub struct DeviceSample {
    /// The device.
    pub id: DeviceId,
    /// What its kind keeps.
    pub detail: SampleDetail,
}

/// The kind-specific part of a [`DeviceSample`].
#[derive(Debug, Clone, PartialEq)]
pub enum SampleDetail {
    /// A floor.
    Floor(FloorSample),
    /// A heat pump.
    HeatPump(HeatPumpSample),
    /// An EV charger.
    Charger(ChargerSample),
    /// A monitor: its last power reading.
    Monitor(Option<Kw>),
}

/// An EV charger's part of a [`Sample`]. Reading values are `None` unless the reading is
/// fresh, so the graphs show a gap rather than an old value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChargerSample {
    /// The charger's power.
    pub power: Option<Kw>,
    /// The current the charger offers the car.
    pub offered: Option<Ampere>,
    /// The user's persistent maximum (the reading's `ceiling`).
    pub max: Option<Ampere>,
    /// The guard's limit (what it would write in observe mode); 0 A is a pause.
    pub limit: Option<Ampere>,
    /// Whether the user's temporary limit overrides the guard.
    pub overridden: bool,
}

impl ChargerSample {
    /// The parts of `status` worth graphing.
    pub fn of(status: &ChargerStatus) -> Self {
        let fresh = status
            .reading
            .filter(|_| status.freshness == Freshness::Fresh);
        Self {
            power: fresh.map(|r| r.power),
            offered: fresh.and_then(|r| r.offered),
            max: fresh.and_then(|r| r.ceiling),
            limit: status.limit.map(ChargerTarget::current),
            overridden: status.override_until.is_some(),
        }
    }
}

/// A floor's part of a [`Sample`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FloorSample {
    /// The user's setpoint.
    pub base: Option<Celsius>,
    /// What the thermostat reports.
    pub reported: Option<Celsius>,
    /// What the engine wants.
    pub decision: Option<Celsius>,
    /// Last reported power.
    pub power: Option<Kw>,
    /// Whether the guard sheds it.
    pub shed: bool,
    /// Whether a manual override is active.
    pub overridden: bool,
}

impl FloorSample {
    /// The parts of `status` worth graphing.
    pub fn of(z: &FloorStatus) -> Self {
        Self {
            base: z.base,
            reported: z.reported,
            decision: z.decision,
            power: z.power,
            shed: z.shed,
            overridden: z.override_until.is_some(),
        }
    }
}

/// A heat pump's part of a [`Sample`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeatPumpSample {
    /// The heating setpoint the user wants.
    pub base: Option<Celsius>,
    /// What the engine wants.
    pub decision: Option<Celsius>,
    /// Whether the guard sheds it.
    pub shed: bool,
    /// Whether an override is active.
    pub overridden: bool,
}

impl HeatPumpSample {
    /// The parts of `status` worth graphing.
    pub fn of(h: &HeatPumpStatus) -> Self {
        Self {
            base: h.base,
            decision: h.decision,
            shed: h.shed,
            overridden: h.override_until.is_some(),
        }
    }
}

impl DeviceSample {
    /// The parts of `status` worth graphing.
    pub fn of(status: &DeviceStatus) -> Self {
        Self {
            id: status.id.clone(),
            detail: match &status.detail {
                DeviceDetail::Floor(f) => SampleDetail::Floor(FloorSample::of(f)),
                DeviceDetail::HeatPump(h) => SampleDetail::HeatPump(HeatPumpSample::of(h)),
                DeviceDetail::Charger(c) => SampleDetail::Charger(ChargerSample::of(c)),
                DeviceDetail::Monitor(m) => SampleDetail::Monitor(m.power),
            },
        }
    }
}

impl Sample {
    /// The parts of `status` worth graphing.
    pub fn of(status: &Status) -> Self {
        Self {
            at: status.at,
            mode: status.mode,
            guard: status.guard,
            power: status.power,
            used: status.used,
            projected: status.projected,
            allowed: status.limit.allowed,
            limit: status.limit.effective,
            devices: status.devices.iter().map(DeviceSample::of).collect(),
        }
    }

    /// The floors' parts, in status order.
    pub fn floors(&self) -> impl Iterator<Item = (&DeviceId, &FloorSample)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            SampleDetail::Floor(f) => Some((&d.id, f)),
            SampleDetail::HeatPump(_) | SampleDetail::Charger(_) | SampleDetail::Monitor(_) => None,
        })
    }

    /// The heat pumps' parts, in status order.
    pub fn heat_pumps(&self) -> impl Iterator<Item = (&DeviceId, &HeatPumpSample)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            SampleDetail::HeatPump(h) => Some((&d.id, h)),
            SampleDetail::Floor(_) | SampleDetail::Charger(_) | SampleDetail::Monitor(_) => None,
        })
    }

    /// The chargers' parts, in status order.
    pub fn chargers(&self) -> impl Iterator<Item = (&DeviceId, &ChargerSample)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            SampleDetail::Charger(c) => Some((&d.id, c)),
            SampleDetail::Floor(_) | SampleDetail::HeatPump(_) | SampleDetail::Monitor(_) => None,
        })
    }

    /// The monitors' last power readings, in status order.
    pub fn monitors(&self) -> impl Iterator<Item = (&DeviceId, Option<Kw>)> {
        self.devices.iter().filter_map(|d| match &d.detail {
            SampleDetail::Monitor(p) => Some((&d.id, *p)),
            SampleDetail::Floor(_) | SampleDetail::HeatPump(_) | SampleDetail::Charger(_) => None,
        })
    }
}

/// Status building blocks for tests in downstream crates.
#[cfg(feature = "test-support")]
#[allow(clippy::unwrap_used, clippy::missing_panics_doc)]
pub mod fixtures {
    use super::{ChargerStatus, DeviceDetail, DeviceId, DeviceStatus, FloorStatus, HeatPumpStatus};

    /// A floor that has reported nothing yet, with shedding allowed.
    pub fn floor_status() -> FloorStatus {
        FloorStatus {
            base: None,
            reported: None,
            decision: None,
            reasons: vec![],
            shed: false,
            shed_allowed: true,
            override_until: None,
            power: None,
            heating_kw: None,
        }
    }

    /// A floor's entry, named after its id, with no load.
    pub fn floor(id: &str, status: FloorStatus) -> DeviceStatus {
        DeviceStatus {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority: Some(1),
            load: None,
            detail: DeviceDetail::Floor(status),
        }
    }

    /// A heat pump at 24 °C, not shed, with shedding allowed.
    pub fn heat_pump_status() -> HeatPumpStatus {
        HeatPumpStatus {
            base: Some(crate::units::Celsius::new(24.0)),
            decision: Some(crate::units::Celsius::new(24.0)),
            reasons: vec![],
            sent: None,
            shed: false,
            shed_allowed: true,
            override_until: None,
        }
    }

    /// A heat pump's entry, named after its id, with a 1 kW estimated load.
    pub fn heat_pump(id: &str, status: HeatPumpStatus) -> DeviceStatus {
        DeviceStatus {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority: Some(7),
            load: Some(super::Load {
                power: crate::units::Kw::new(1.0),
                estimated: true,
            }),
            detail: DeviceDetail::HeatPump(status),
        }
    }

    /// A charger's entry, named after its id, with no load.
    pub fn charger(id: &str, status: ChargerStatus) -> DeviceStatus {
        DeviceStatus {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority: Some(0),
            load: None,
            detail: DeviceDetail::Charger(status),
        }
    }

    /// A monitor's entry, named after its id, measuring `power`.
    pub fn monitor(id: &str, power: Option<f64>) -> DeviceStatus {
        let power = power.map(crate::units::Kw::new);
        DeviceStatus {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority: None,
            load: power.map(|power| super::Load {
                power,
                estimated: false,
            }),
            detail: DeviceDetail::Monitor(super::MonitorStatus { power }),
        }
    }

    /// A status at 2026-11-15 17:20 UTC in Observe mode: 1.5 kWh used, 5.25 kWh projected
    /// against a 4.7 kWh limit, with the bathroom floor shed.
    pub fn status() -> super::Status {
        use crate::energy::Freshness;
        use crate::guard::GuardStatus;
        use crate::mode::Mode;
        use crate::peaks::{DayPeak, HourLimit, LimitBasis};
        use crate::tariff::{Tier, TierIndex};
        use crate::time::HourStart;
        use crate::units::{Celsius, Kr, Kw, Kwh};

        let ts = |s: &str| s.parse::<jiff::Timestamp>().unwrap();
        let hour = HourStart::containing(ts("2026-11-15T17:00:00Z"));
        super::Status {
            at: ts("2026-11-15T17:20:00Z"),
            mode: Mode::Observe,
            guard: GuardStatus::Shedding,
            hour,
            used: Kwh::new(1.5),
            projected: Some(Kwh::new(5.25)),
            power: Some(Kw::new(6.0)),
            freshness: Freshness::Fresh,
            meter_last_seen: Some(ts("2026-11-15T17:19:58Z")),
            limit: HourLimit {
                allowed: Kwh::new(5.0),
                effective: Kwh::new(4.7),
                basis: LimitBasis::TierBound,
            },
            top_days: vec![DayPeak {
                date: jiff::civil::date(2026, 11, 14),
                hour,
                kwh: Kwh::new(4.5),
            }],
            top_average: Kw::new(4.5),
            tier: Tier {
                index: TierIndex(1),
                from: Kw::new(2.0),
                to: Some(Kw::new(5.0)),
                price: Kr::new(233.0),
            },
            devices: vec![floor(
                "bathroom",
                FloorStatus {
                    base: Some(Celsius::new(26.5)),
                    reported: Some(Celsius::new(22.5)),
                    decision: Some(Celsius::new(22.5)),
                    shed: true,
                    power: Some(Kw::new(0.1)),
                    heating_kw: Some(Kw::new(1.5)),
                    ..floor_status()
                },
            )],
        }
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;

    use super::*;
    use crate::charger::ChargerState;
    use crate::energy::Quality;
    use crate::floor::tests::ts;
    use crate::guard::ReleaseReason;
    use crate::peaks::LimitBasis;
    use crate::policy::PolicyName;
    use crate::tariff::TierIndex;
    use crate::units::Ampere;
    use crate::units::Kr;

    fn zone() -> DeviceId {
        DeviceId::new("bathroom").unwrap()
    }

    fn json<T: serde::Serialize>(v: &T) -> String {
        serde_json::to_string_pretty(v).unwrap()
    }

    fn status() -> Status {
        let hour = HourStart::containing(ts("2026-11-15T17:00:00Z"));
        Status {
            at: ts("2026-11-15T17:20:00Z"),
            mode: Mode::Observe,
            guard: GuardStatus::Shedding,
            hour,
            used: Kwh::new(1.5),
            projected: Some(Kwh::new(5.2)),
            power: Some(Kw::new(6.1)),
            freshness: Freshness::Fresh,
            meter_last_seen: Some(ts("2026-11-15T17:19:58Z")),
            limit: HourLimit {
                allowed: Kwh::new(7.0),
                effective: Kwh::new(6.7),
                basis: LimitBasis::TodayAlreadyHigher {
                    today_max: Kwh::new(7.0),
                },
            },
            top_days: vec![crate::peaks::DayPeak {
                date: date(2026, 11, 15),
                hour,
                kwh: Kwh::new(7.0),
            }],
            top_average: Kw::new(7.0),
            tier: Tier {
                index: TierIndex(2),
                from: Kw::new(5.0),
                to: Some(Kw::new(10.0)),
                price: Kr::new(397.0),
            },
            devices: vec![
                DeviceStatus {
                    id: zone(),
                    name: "Bathroom".to_owned(),
                    priority: Some(2),
                    load: Some(Load {
                        power: Kw::new(1.5),
                        estimated: false,
                    }),
                    detail: DeviceDetail::Floor(bathroom()),
                },
                DeviceStatus {
                    id: DeviceId::new("car").unwrap(),
                    name: "Car".to_owned(),
                    priority: Some(1),
                    load: Some(Load {
                        power: Kw::new(2.3),
                        estimated: false,
                    }),
                    detail: DeviceDetail::Charger(ChargerStatus {
                        freshness: Freshness::Fresh,
                        available: true,
                        reading: Some(ChargerReading {
                            at: ts("2026-11-15T17:19:40Z"),
                            state: ChargerState::Charging,
                            power: Kw::new(2.3),
                            session_energy: Some(Kwh::new(4.1)),
                            limit: None,
                            ceiling: Some(Ampere::new(15.0)),
                            offered: Some(Ampere::new(10.0)),
                            reachable: true,
                        }),
                        limit: Some(ChargerTarget::Limit(Ampere::new(10.0))),
                        shed_allowed: true,
                        override_until: None,
                    }),
                },
                DeviceStatus {
                    id: DeviceId::new("heat_pump").unwrap(),
                    name: "Heat pump".to_owned(),
                    priority: None,
                    load: Some(Load {
                        power: Kw::new(0.9),
                        estimated: false,
                    }),
                    detail: DeviceDetail::Monitor(MonitorStatus {
                        power: Some(Kw::new(0.9)),
                    }),
                },
                DeviceStatus {
                    id: DeviceId::new("living_room").unwrap(),
                    name: "Living room".to_owned(),
                    priority: Some(7),
                    load: Some(Load {
                        power: Kw::new(1.0),
                        estimated: true,
                    }),
                    detail: DeviceDetail::HeatPump(HeatPumpStatus {
                        base: Some(Celsius::new(24.0)),
                        decision: Some(Celsius::new(20.0)),
                        reasons: vec![],
                        sent: Some(Celsius::new(20.0)),
                        shed: true,
                        shed_allowed: true,
                        override_until: None,
                    }),
                },
            ],
        }
    }

    fn bathroom() -> FloorStatus {
        FloorStatus {
            base: Some(Celsius::new(26.5)),
            reported: Some(Celsius::new(26.5)),
            decision: Some(Celsius::new(22.5)),
            reasons: vec![Reason {
                policy: PolicyName::PeakGuard,
                detail: "shed to 22.5 °C".to_owned(),
            }],
            shed: true,
            shed_allowed: true,
            override_until: None,
            power: Some(Kw::new(1.5)),
            heating_kw: Some(Kw::new(1.45)),
        }
    }

    fn charger(s: &Status) -> ChargerStatus {
        *s.chargers().next().unwrap().1
    }

    #[test]
    fn status_json() {
        let status = status();
        insta::assert_snapshot!(json(&status));
        let shed: Vec<_> = status
            .devices
            .iter()
            .map(DeviceStatus::shed_state)
            .collect();
        assert_eq!(
            shed,
            [
                Some(ShedState {
                    shed: true,
                    allowed: true
                }),
                Some(ShedState {
                    shed: true,
                    allowed: true
                }),
                None,
                Some(ShedState {
                    shed: true,
                    allowed: true
                }),
            ]
        );
        let (d, h) = status.heat_pumps().next().unwrap();
        assert_eq!(
            (d.id.as_str(), h.sent),
            ("living_room", Some(Celsius::new(20.0)))
        );
        assert_eq!(status.floors().count(), 1);
        assert_eq!(status.chargers().count(), 1);
        let tier_bound = json(&LimitBasis::TierBound);
        assert_eq!(tier_bound, "{\n  \"type\": \"tier_bound\"\n}");
    }

    #[test]
    fn a_sample_keeps_what_the_graphs_need() {
        let mut status = status();
        status.devices[0].detail = DeviceDetail::Floor(FloorStatus {
            override_until: Some(ts("2026-11-15T19:00:00Z")),
            ..bathroom()
        });
        let sample = Sample::of(&status);
        assert_eq!(sample.floors().count(), 1);
        assert_eq!(sample.chargers().next().unwrap().0.as_str(), "car");
        let monitors: Vec<_> = sample.monitors().map(|(id, p)| (id.as_str(), p)).collect();
        assert_eq!(monitors, [("heat_pump", Some(Kw::new(0.9)))]);
        let pumps: Vec<_> = sample.heat_pumps().map(|(id, _)| id.as_str()).collect();
        assert_eq!(pumps, ["living_room"]);
        assert_eq!(
            sample,
            Sample {
                at: ts("2026-11-15T17:20:00Z"),
                mode: Mode::Observe,
                guard: GuardStatus::Shedding,
                power: Some(Kw::new(6.1)),
                used: Kwh::new(1.5),
                projected: Some(Kwh::new(5.2)),
                allowed: Kwh::new(7.0),
                limit: Kwh::new(6.7),
                devices: vec![
                    DeviceSample {
                        id: zone(),
                        detail: SampleDetail::Floor(FloorSample {
                            base: Some(Celsius::new(26.5)),
                            reported: Some(Celsius::new(26.5)),
                            decision: Some(Celsius::new(22.5)),
                            power: Some(Kw::new(1.5)),
                            shed: true,
                            overridden: true,
                        }),
                    },
                    DeviceSample {
                        id: DeviceId::new("car").unwrap(),
                        detail: SampleDetail::Charger(ChargerSample {
                            power: Some(Kw::new(2.3)),
                            offered: Some(Ampere::new(10.0)),
                            max: Some(Ampere::new(15.0)),
                            limit: Some(Ampere::new(10.0)),
                            overridden: false,
                        }),
                    },
                    DeviceSample {
                        id: DeviceId::new("heat_pump").unwrap(),
                        detail: SampleDetail::Monitor(Some(Kw::new(0.9))),
                    },
                    DeviceSample {
                        id: DeviceId::new("living_room").unwrap(),
                        detail: SampleDetail::HeatPump(HeatPumpSample {
                            base: Some(Celsius::new(24.0)),
                            decision: Some(Celsius::new(20.0)),
                            shed: true,
                            overridden: false,
                        }),
                    },
                ],
            }
        );
    }

    #[cfg(feature = "test-support")]
    #[test]
    fn heat_pump_fixtures() {
        let d = fixtures::heat_pump("heat_pump", fixtures::heat_pump_status());
        let h = Status {
            devices: vec![d.clone()],
            ..status()
        };
        let h = h.heat_pumps().next().unwrap().1;
        assert_eq!((h.base, h.shed), (Some(Celsius::new(24.0)), false));
        assert_eq!(d.load.map(|l| l.estimated), Some(true));
    }

    #[test]
    fn a_charger_sample_leaves_out_stale_readings() {
        let mut charger = charger(&status());
        charger.freshness = Freshness::Stale;
        charger.limit = Some(ChargerTarget::Pause);
        charger.override_until = Some(ts("2026-11-15T19:00:00Z"));
        assert_eq!(
            ChargerSample::of(&charger),
            ChargerSample {
                power: None,
                offered: None,
                max: None,
                limit: Some(Ampere::ZERO),
                overridden: true,
            }
        );
    }

    #[test]
    fn event_json() {
        let at = ts("2026-11-15T17:20:00Z");
        let kinds = vec![
            EventKind::Guard {
                event: GuardEvent::Shed {
                    device: zone(),
                    load: Kw::new(1.5),
                    projected: Kwh::new(5.2),
                    limit: Kwh::new(4.7),
                },
            },
            EventKind::Guard {
                event: GuardEvent::Release {
                    device: zone(),
                    reason: ReleaseReason::BelowLimit,
                },
            },
            EventKind::Guard {
                event: GuardEvent::LimitUnreachable {
                    projected: Kwh::new(9.0),
                    limit: Kwh::new(4.7),
                    available: Kwh::new(1.0),
                },
            },
            EventKind::Override {
                device: zone(),
                value: Celsius::new(27.0),
                until: ts("2026-11-15T19:20:00Z"),
            },
            EventKind::OverrideExpired { device: zone() },
            EventKind::Guard {
                event: GuardEvent::ChargerLimit {
                    device: DeviceId::new("car").unwrap(),
                    current: Ampere::new(9.0),
                    saving: Kw::new(1.4),
                    projected: Kwh::new(5.4),
                    limit: Kwh::new(4.7),
                },
            },
            EventKind::Guard {
                event: GuardEvent::ChargerRelease {
                    device: DeviceId::new("car").unwrap(),
                    reason: ReleaseReason::CarDisconnected,
                },
            },
            EventKind::ChargerOverride {
                device: DeviceId::new("car").unwrap(),
                current: Ampere::new(8.0),
                until: ts("2026-11-15T19:20:00Z"),
            },
            EventKind::ModeChanged {
                from: Mode::Active,
                to: Mode::Off,
            },
            EventKind::RemoteSeen {
                device: DeviceId::new("living_room").unwrap(),
                setpoint: Some(Celsius::new(22.0)),
            },
            EventKind::RemoteSeen {
                device: DeviceId::new("living_room").unwrap(),
                setpoint: None,
            },
        ];
        let events: Vec<_> = kinds
            .into_iter()
            .map(|kind| Event {
                at,
                mode: Mode::Active,
                kind,
            })
            .collect();
        insta::assert_snapshot!(json(&events));
    }

    #[test]
    fn remaining_enums_serialize_in_snake_case() {
        let all = [
            json(&GuardStatus::Idle),
            json(&GuardStatus::LimitUnreachable),
            json(&GuardStatus::MeterStale),
            json(&GuardStatus::Disabled),
            json(&Freshness::NoData),
            json(&Freshness::Stale),
            json(&ReleaseReason::MeterStale),
            json(&ReleaseReason::NotSheddable),
            json(&ReleaseReason::GuardOff),
            json(&ReleaseReason::ChargerUnavailable),
            json(&PolicyName::UserSetpointBase),
            json(&PolicyName::ManualOverride),
            json(&Mode::Active),
            json(&Quality::Estimated),
            json(&Quality::Interpolated),
            json(&Quality::Measured),
        ];
        assert_eq!(
            all.join(" "),
            r#""idle" "limit_unreachable" "meter_stale" "disabled" "no_data" "stale" "meter_stale" "not_sheddable" "guard_off" "charger_unavailable" "user_setpoint_base" "manual_override" "active" "estimated" "interpolated" "measured""#
        );
        let e = crate::energy::HourEnergy {
            hour: HourStart::containing(ts("2026-11-15T17:00:00Z")),
            kwh: Kwh::new(4.2),
            quality: Quality::Measured,
        };
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"hour":"2026-11-15T17:00:00Z","energy":{"value":4.2,"unit":"kWh"},"quality":"measured"}"#
        );
    }
}
