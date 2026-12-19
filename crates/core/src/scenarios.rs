//! Replay scenarios against a closed-loop house simulation.
//!
//! The simulation stands in for the real world: a house with background load plus floor
//! heaters, a meter publishing power every 2 s and the hourly register at each boundary,
//! and thermostats that echo every write and switch their heater off when the setpoint drops
//! below what the floor needs. It can add an EV on its charger, and a heat pump that follows
//! the IR commands it receives and reports nothing. Snapshots record what the engine did, one
//! line per action.

use std::collections::BTreeMap;

use crate::charger::{ChargerConfig, ChargerReading, ChargerState};
use crate::device::DeviceConfig;
use crate::energy::HourEnergy;
use crate::energy::{MeterConfig, Quality};
use crate::engine::{Engine, EngineConfig, PersistedState};
use crate::guard::{GuardConfig, GuardEvent};
use crate::heater::{
    Access, HeaterConfig, HeaterSettings, HeatingState, ReadBackSettings, WriteOnlySettings,
};
use crate::ids::{DeviceId, GroupId};
use crate::io::{EventKind, Input, Output, Status};
use crate::mode::Mode;
use crate::peaks::LimitBasis;
use crate::tariff::{CapacityTariff, Step};
use crate::time::{HourStart, LocalCalendar};
use crate::units::{Ampere, Celsius, CelsiusDelta, Kr, Kw, Kwh};
use jiff::civil::Date;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};

const STEP: SignedDuration = SignedDuration::from_secs(2);

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn mins(n: i64) -> SignedDuration {
    SignedDuration::from_mins(n)
}

fn calendar() -> LocalCalendar {
    LocalCalendar::new(TimeZone::get("Europe/Oslo").unwrap())
}

fn tiers() -> CapacityTariff {
    let table = [
        (2.0, 150.0),
        (5.0, 250.0),
        (10.0, 400.0),
        (15.0, 600.0),
        (20.0, 800.0),
        (25.0, 1000.0),
        (50.0, 1700.0),
    ];
    let steps = table
        .iter()
        .map(|&(to, price)| Step {
            to: Kw::new(to),
            price: Kr::new(price),
        })
        .collect();
    CapacityTariff::new(steps, Kr::new(2600.0)).unwrap()
}

/// A simulated floor: draws `load` while it `needs_heat` and its setpoint is not lowered.
struct Floor {
    id: DeviceId,
    priority: u8,
    load: f64,
    wanted: f64,
    setpoint: f64,
    needs_heat: bool,
    /// Its fairness group, if any.
    group: Option<GroupId>,
}

impl Floor {
    fn heating(&self) -> bool {
        self.needs_heat && self.setpoint >= self.wanted - 0.1
    }

    fn power(&self) -> f64 {
        if self.heating() { self.load } else { 0.01 }
    }
}

/// The floors: Bathroom, Hallway and Basement need heat (3.3 kW); the others do not.
fn floors() -> Vec<Floor> {
    let spec = [
        ("bathroom", 1, 1.5, 26.5, true),
        ("kitchen", 2, 0.6, 25.0, false),
        ("hallway", 3, 1.0, 22.0, true),
        ("den", 4, 1.0, 18.0, false),
        ("dining", 5, 1.0, 18.0, false),
        ("basement", 6, 0.8, 15.0, true),
    ];
    spec.iter()
        .map(|&(id, priority, load, wanted, needs_heat)| Floor {
            id: DeviceId::new(id).unwrap(),
            priority,
            load,
            wanted,
            setpoint: wanted,
            needs_heat,
            group: None,
        })
        .collect()
}

/// A heat pump behind an IR blaster: it follows every command that reaches it (it misses
/// the next `drop` ones), draws `load` at the setpoint it is meant to hold and 0.2 kW set
/// back, and reports nothing.
struct Unit {
    id: DeviceId,
    priority: u8,
    load: f64,
    wanted: f64,
    setpoint: f64,
    on: bool,
    drop: usize,
}

impl Unit {
    fn new(priority: u8) -> Self {
        Self {
            id: DeviceId::new("heat_pump").unwrap(),
            priority,
            load: 1.0,
            wanted: 24.0,
            setpoint: 24.0,
            on: true,
            drop: 0,
        }
    }

    fn power(&self) -> f64 {
        match (self.on, self.setpoint >= self.wanted - 0.1) {
            (false, _) => 0.0,
            (true, true) => self.load,
            (true, false) => 0.2,
        }
    }

    fn config(&self) -> HeaterConfig {
        HeaterConfig {
            id: self.id.clone(),
            name: self.id.as_str().to_owned(),
            priority: self.priority,
            shed_delta: CelsiusDelta::new(4.0),
            min_setpoint: Some(Celsius::new(18.0)),
            shed_allowed: true,
            nominal_kw: Kw::new(1.0),
            min_shed_duration: SignedDuration::from_mins(10),
            settle: SignedDuration::from_secs(120),
            metered: false,
            access: Access::WriteOnly(WriteOnlySettings {
                base_setpoint: Celsius::new(24.0),
                repeat_after: SignedDuration::from_secs(60),
                resend_interval: SignedDuration::from_mins(10),
            }),
            settings: HeaterSettings::default(),
            fair_group: None,
        }
    }
}

/// A car on the charger: draws `min(demand, offered) × 230 V` (nothing below 6 A), following
/// a new offer 20 s later. The charger is polled every 30 s.
struct Ev {
    plugged: bool,
    /// What the car would take.
    demand: f64,
    /// The app's "Charger limit".
    app_limit: f64,
    /// The dynamic current and when it expires.
    dynamic: Option<(f64, Timestamp)>,
    power: f64,
    ramp_at: Option<Timestamp>,
    polled: bool,
}

impl Ev {
    fn new() -> Self {
        Self {
            plugged: false,
            demand: 15.0,
            app_limit: 15.0,
            dynamic: None,
            power: 0.0,
            ramp_at: None,
            polled: true,
        }
    }

    fn offered(&self, now: Timestamp) -> f64 {
        let dynamic = self
            .dynamic
            .filter(|&(_, until)| until > now)
            .map_or(f64::MAX, |(a, _)| a);
        self.app_limit.min(dynamic)
    }

    fn wanted_power(&self, now: Timestamp) -> f64 {
        let amps = self.offered(now).min(self.demand);
        if self.plugged && amps >= 6.0 {
            amps * 0.23
        } else {
            0.0
        }
    }

    fn step(&mut self, now: Timestamp) {
        let wanted = self.wanted_power(now);
        if (wanted - self.power).abs() < 1e-9 {
            self.ramp_at = None;
        } else if let Some(at) = self.ramp_at {
            if now >= at {
                self.power = wanted;
                self.ramp_at = None;
            }
        } else {
            self.ramp_at = Some(now + SignedDuration::from_secs(20));
        }
    }

    fn reading(&self, now: Timestamp) -> ChargerReading {
        let state = match (self.plugged, self.power > 0.0) {
            (false, _) => ChargerState::NoCar,
            (true, true) => ChargerState::Charging,
            (true, false) => ChargerState::Connected,
        };
        ChargerReading {
            at: now,
            state,
            power: Kw::new(self.power),
            session_energy: Some(Kwh::ZERO),
            limit: self
                .dynamic
                .filter(|&(_, until)| until > now)
                .map(|(a, _)| Ampere::new(a)),
            ceiling: Some(Ampere::new(self.app_limit)),
            offered: Some(Ampere::new(if self.plugged {
                self.offered(now)
            } else {
                0.0
            })),
            reachable: true,
        }
    }
}

fn config(floors: &[Floor], charger: Option<ChargerConfig>, unit: Option<&Unit>) -> EngineConfig {
    EngineConfig {
        calendar: calendar(),
        tariff: tiers(),
        target: Kw::new(5.0),
        safety_margin: Kwh::new(0.3),
        meter: MeterConfig::default(),
        guard: GuardConfig::default(),
        devices: floors
            .iter()
            .map(|f| {
                DeviceConfig::Heater(HeaterConfig {
                    id: f.id.clone(),
                    name: f.id.as_str().to_owned(),
                    priority: f.priority,
                    shed_delta: CelsiusDelta::new(4.0),
                    min_setpoint: None,
                    shed_allowed: true,
                    nominal_kw: Kw::new(1.0),
                    min_shed_duration: SignedDuration::from_mins(5),
                    settle: SignedDuration::from_secs(90),
                    metered: true,
                    access: Access::ReadBack(ReadBackSettings::default()),
                    settings: HeaterSettings::default(),
                    fair_group: f.group.clone(),
                })
            })
            .chain(unit.map(|u| DeviceConfig::Heater(u.config())))
            .chain(charger.map(DeviceConfig::Charger))
            .collect(),
    }
}

struct Sim {
    engine: Engine,
    floors: Vec<Floor>,
    ev: Ev,
    charger: Option<ChargerConfig>,
    unit: Option<Unit>,
    now: Timestamp,
    background: f64,
    register: f64,
    meter_alive: bool,
    persisted: PersistedState,
    log: Vec<String>,
    outputs: Vec<(Timestamp, Output)>,
    status: Option<Box<Status>>,
}

impl Sim {
    fn new(start: &str, mode: Mode) -> Self {
        Self::with_state(start, mode, PersistedState::default())
    }

    fn with_state(start: &str, mode: Mode, persisted: PersistedState) -> Self {
        Self::build(start, mode, persisted, None, None)
    }

    /// A house with the EV charger (nothing plugged in yet).
    fn with_charger(start: &str, mode: Mode, charger: ChargerConfig) -> Self {
        Self::build(start, mode, PersistedState::default(), Some(charger), None)
    }

    /// A house heated by a heat pump as well (1 kW at its 24 °C), with 1 kW less background.
    fn with_heat_pump(start: &str, mode: Mode, priority: u8) -> Self {
        let mut sim = Self::build(
            start,
            mode,
            PersistedState::default(),
            None,
            Some(Unit::new(priority)),
        );
        sim.background = 0.0;
        sim
    }

    fn build(
        start: &str,
        mode: Mode,
        mut persisted: PersistedState,
        charger: Option<ChargerConfig>,
        unit: Option<Unit>,
    ) -> Self {
        persisted.mode = Some(mode);
        let now = ts(start);
        let floors = floors();
        let engine = Engine::new(
            config(&floors, charger.clone(), unit.as_ref()),
            persisted.clone(),
            now,
        );
        let mut sim = Self {
            engine,
            floors,
            ev: Ev::new(),
            charger,
            unit,
            now,
            background: 1.0,
            register: 10_000.0,
            meter_alive: true,
            persisted,
            log: Vec::new(),
            outputs: Vec::new(),
            status: None,
        };
        sim.report_thermostats();
        sim
    }

    /// What the thermostats publish (retained) when the service (re)connects.
    fn report_thermostats(&mut self) {
        for i in 0..self.floors.len() {
            let (id, setpoint, power) = {
                let f = &self.floors[i];
                (f.id.clone(), f.setpoint, f.power())
            };
            self.feed(Input::HeaterSetpoint {
                device: id.clone(),
                at: self.now,
                value: Celsius::new(setpoint),
            });
            self.feed(Input::HeaterPower {
                device: id,
                at: self.now,
                power: Kw::new(power),
            });
        }
    }

    fn house_power(&self) -> f64 {
        self.background
            + self.floors.iter().map(Floor::power).sum::<f64>()
            + self.ev.power
            + self.unit.as_ref().map_or(0.0, Unit::power)
    }

    fn unit(&mut self) -> &mut Unit {
        self.unit.as_mut().unwrap()
    }

    /// Someone uses the heat pump's remote, and the blaster sees it: `None` switches it off.
    fn remote(&mut self, setpoint: Option<f64>) {
        let what = setpoint.map_or_else(|| "off".to_owned(), |v| v.to_string());
        self.log.push(format!(
            "{} remote sets heat_pump to {what} (seen)",
            hm(self.now)
        ));
        let u = self.unit();
        u.on = setpoint.is_some();
        if let Some(v) = setpoint {
            u.wanted = v;
            u.setpoint = v;
        }
        let device = u.id.clone();
        self.feed(Input::HeaterRemote {
            device,
            at: self.now,
            state: setpoint.map_or(HeatingState::NotHeating, |v| {
                HeatingState::Heating(Celsius::new(v))
            }),
        });
    }

    fn plug_in(&mut self) {
        self.log.push(format!("{} car plugged in", hm(self.now)));
        self.ev.plugged = true;
    }

    fn unplug(&mut self) {
        self.log.push(format!("{} car unplugged", hm(self.now)));
        self.ev.plugged = false;
        self.ev.dynamic = None;
    }

    /// The user sets the app's "Temporary charging limit".
    fn user_limits_charger(&mut self, amps: f64) {
        self.log.push(format!(
            "{} user sets a temporary limit of {amps} A",
            hm(self.now)
        ));
        self.ev.dynamic = Some((amps, self.now + SignedDuration::from_hours(24)));
    }

    fn feed(&mut self, input: Input) {
        let outputs = self.engine.handle(input);
        for o in outputs {
            self.persisted.apply(&o);
            if let Some(line) = describe(self.now, &o) {
                self.log.push(line);
            }
            if let Output::WriteSetpoint { device, value, .. } = &o {
                if is_unit(device) {
                    let u = self.unit();
                    if u.drop > 0 {
                        u.drop -= 1;
                        self.log.push(format!("{} (lost)", hm(self.now)));
                    } else {
                        u.setpoint = value.value();
                    }
                } else {
                    self.thermostat_write(device, value.value());
                }
            }
            if let Output::WriteCharger { write, .. } = &o {
                self.ev.dynamic = Some((write.current.value(), write.until));
            }
            if let Output::PublishStatus(s) = &o {
                self.status = Some(s.clone());
            }
            self.outputs.push((self.now, o));
        }
    }

    /// A thermostat receives a write: it echoes it and reports power if its relay changed.
    fn thermostat_write(&mut self, zone: &DeviceId, value: f64) {
        let f = self.floors.iter_mut().find(|f| &f.id == zone).unwrap();
        let was = f.heating();
        f.setpoint = value;
        let (changed, power) = (was != f.heating(), f.power());
        self.feed(Input::HeaterSetpoint {
            device: zone.clone(),
            at: self.now,
            value: Celsius::new(value),
        });
        if changed {
            self.feed(Input::HeaterPower {
                device: zone.clone(),
                at: self.now,
                power: Kw::new(power),
            });
        }
    }

    /// The user changes a setpoint in the Home app.
    fn user_sets(&mut self, zone: &str, value: f64) {
        let id = DeviceId::new(zone).unwrap();
        self.log
            .push(format!("{} user sets {zone} to {value}", hm(self.now)));
        let f = self.floors.iter_mut().find(|f| f.id == id).unwrap();
        f.wanted = value;
        f.setpoint = value;
        let power = f.power();
        self.feed(Input::HeaterSetpoint {
            device: id.clone(),
            at: self.now,
            value: Celsius::new(value),
        });
        self.feed(Input::HeaterPower {
            device: id,
            at: self.now,
            power: Kw::new(power),
        });
    }

    fn set_mode(&mut self, mode: Mode) {
        self.feed(Input::SetMode { at: self.now, mode });
    }

    /// Advances the world by `dur`, 2 s at a time.
    fn run(&mut self, dur: SignedDuration) {
        let end = self.now + dur;
        while self.now < end {
            self.register += self.house_power() * STEP.as_secs_f64() / 3600.0;
            self.now += STEP;
            self.ev.step(self.now);
            if HourStart::containing(self.now).start() == self.now {
                self.feed(Input::MeterCumulative {
                    at: self.now,
                    total: Kwh::new(self.register),
                });
            }
            if self.meter_alive {
                self.feed(Input::MeterPower {
                    at: self.now,
                    power: Kw::new(self.house_power()),
                });
            }
            if self.charger.is_some() && self.ev.polled && self.now.as_second() % 30 == 0 {
                let device = self.charger.as_ref().unwrap().id.clone();
                self.feed(Input::Charger {
                    device,
                    reading: self.ev.reading(self.now),
                });
            }
            if self.now.as_second() % 10 == 0 {
                self.feed(Input::Tick { at: self.now });
            }
        }
    }

    /// Puts the floors `ids` in the fairness group "floors", from the start.
    fn fair(&mut self, ids: &[&str]) {
        for f in &mut self.floors {
            if ids.contains(&f.id.as_str()) {
                f.group = Some(GroupId::new("floors").unwrap());
            }
        }
        self.engine = Engine::new(
            config(&self.floors, self.charger.clone(), self.unit.as_ref()),
            self.persisted.clone(),
            self.now,
        );
        self.report_thermostats();
    }

    /// Restarts the engine from what the store would hold.
    fn restart(&mut self) {
        self.log.push(format!("{} restart", hm(self.now)));
        self.engine = Engine::new(
            config(&self.floors, self.charger.clone(), self.unit.as_ref()),
            self.persisted.clone(),
            self.now,
        );
        self.report_thermostats();
    }

    fn charger_writes(&self) -> usize {
        self.count(|o| matches!(o, Output::WriteCharger { .. }))
    }

    /// Writes to the floors' thermostats.
    fn writes(&self) -> usize {
        self.count(|o| matches!(o, Output::WriteSetpoint { device, .. } if !is_unit(device)))
    }

    /// Commands sent to the heat pump.
    fn sends(&self) -> usize {
        self.count(|o| matches!(o, Output::WriteSetpoint { device, .. } if is_unit(device)))
    }

    /// Would-writes to the floors' thermostats.
    fn would_writes(&self) -> usize {
        self.count(|o| matches!(o, Output::WouldWriteSetpoint { device, .. } if !is_unit(device)))
    }

    /// Commands that would have been sent to the heat pump.
    fn would_sends(&self) -> usize {
        self.count(|o| matches!(o, Output::WouldWriteSetpoint { device, .. } if is_unit(device)))
    }

    fn sheds(&self) -> usize {
        self.count(|o| {
            matches!(o, Output::PersistEvent(e) if matches!(e.kind, EventKind::Guard { event: GuardEvent::Shed { .. } }))
        })
    }

    fn count_before(&self, t: &str, f: impl Fn(&Output) -> bool) -> usize {
        self.outputs
            .iter()
            .filter(|(at, o)| *at < ts(t) && f(o))
            .count()
    }

    fn count(&self, f: impl Fn(&Output) -> bool) -> usize {
        self.outputs.iter().filter(|(_, o)| f(o)).count()
    }

    fn last_status(&self) -> &Status {
        self.status.as_deref().unwrap()
    }

    fn snapshot(&self) -> String {
        self.log.join("\n")
    }
}

/// Whether `device` is the simulated heat pump (a write-only heater).
fn is_unit(device: &DeviceId) -> bool {
    device.as_str() == "heat_pump"
}

fn hm(t: Timestamp) -> String {
    t.strftime("%m-%d %H:%M:%SZ").to_string()
}

/// One log line per interesting output.
fn describe(now: Timestamp, o: &Output) -> Option<String> {
    let t = hm(now);
    match o {
        Output::WriteSetpoint { device, value, .. } if is_unit(device) => {
            Some(format!("{t} send {device} {value}"))
        }
        Output::WouldWriteSetpoint { device, value, .. } if is_unit(device) => {
            Some(format!("{t} would send {device} {value}"))
        }
        Output::WriteSetpoint { device, value, .. } => Some(format!("{t} write {device} {value}")),
        Output::WouldWriteSetpoint { device, value, .. } => {
            Some(format!("{t} would write {device} {value}"))
        }
        Output::WriteCharger { write, .. } => Some(format!(
            "{t} write charger {} for {} min",
            write.current,
            write.until.duration_since(now).as_mins()
        )),
        Output::WouldWriteCharger { write, .. } => Some(format!(
            "{t} would write charger {} for {} min",
            write.current,
            write.until.duration_since(now).as_mins()
        )),
        Output::PersistEvent(e) => Some(format!("{t} [{}] {}", e.mode, describe_event(&e.kind))),
        Output::PersistHour(e) if e.quality != Quality::Estimated => Some(format!(
            "{t} hour {} = {:.2} ({:?})",
            hm(e.hour.start()),
            e.kwh,
            e.quality
        )),
        Output::PersistHour(_)
        | Output::PublishStatus(_)
        | Output::PersistSetpointWrite { .. }
        | Output::PersistBase { .. }
        | Output::PersistRemoteBase { .. }
        | Output::PersistOverride { .. }
        | Output::PersistDeviceHour { .. }
        | Output::PersistHeatingPower { .. }
        | Output::PersistMode(_)
        | Output::PersistShedAllowed { .. }
        | Output::PersistChargerWrite { .. } => None,
    }
}

/// One event, as a log line.
fn describe_event(kind: &EventKind) -> String {
    match kind {
        EventKind::Guard {
            event:
                GuardEvent::Shed {
                    device,
                    load,
                    projected,
                    limit,
                },
        } => format!("shed {device} ({load:.2}; projected {projected:.2} > {limit:.2})"),
        EventKind::Guard {
            event: GuardEvent::Release { device, reason },
        } => {
            format!("release {device} ({reason:?})")
        }
        EventKind::Guard {
            event:
                GuardEvent::ChargerLimit {
                    current,
                    saving,
                    projected,
                    limit,
                    ..
                },
        } => format!(
            "limit charger to {current} (saves {saving:.2}; projected {projected:.2}, limit {limit:.2})"
        ),
        EventKind::Guard {
            event: GuardEvent::ChargerRelease { reason, .. },
        } => format!("release charger ({reason:?})"),
        EventKind::ChargerOverride { current, until, .. } => {
            format!("charger override at {current} until {}", hm(*until))
        }
        EventKind::Guard {
            event:
                GuardEvent::LimitUnreachable {
                    projected,
                    limit,
                    available,
                },
        } => format!(
            "limit unreachable (projected {projected:.2}, limit {limit:.2}, sheddable {available:.2})"
        ),
        EventKind::Override {
            device,
            value,
            until,
        } => {
            format!("override {device} at {value} until {}", hm(*until))
        }
        EventKind::OverrideExpired { device } => format!("override expired {device}"),
        EventKind::RemoteSeen { device, setpoint } => format!(
            "remote seen {device}: {}",
            setpoint.map_or_else(|| "off".to_owned(), |v| v.to_string())
        ),
        EventKind::ModeChanged { from, to } => format!("mode {from} -> {to}"),
        EventKind::TierLost {
            from,
            to,
            floor_average,
        } => format!("tier lost: aim {from} -> {to} (floor average {floor_average:.2})"),
    }
}

/// An evening: quiet, then other loads add `extra` kW from `from` for `dur`.
fn spike(mode: Mode, from: i64, dur: i64, extra: f64) -> Sim {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", mode);
    sim.run(mins(from));
    sim.background += extra;
    sim.run(mins(dur));
    sim.background -= extra;
    sim.run(mins(60 - from - dur));
    sim
}

/// The simulated thermostat, like a Z-TRM3, reports power only when a write toggles its relay.
#[test]
fn sim_thermostat_reports_power_only_when_its_relay_changes() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    let bathroom = DeviceId::new("bathroom").unwrap();
    let reported = |sim: &mut Sim| {
        sim.run(mins(1));
        let status = sim.last_status();
        status
            .heaters()
            .find(|(d, _)| d.id == bathroom)
            .unwrap()
            .1
            .power
    };
    // Load changes silently; a write that keeps the relay on reports nothing.
    sim.floors[0].load = 1.6;
    sim.thermostat_write(&bathroom, 27.0);
    assert_eq!(reported(&mut sim), Some(Kw::new(1.5)));
    sim.thermostat_write(&bathroom, 20.0);
    assert_eq!(reported(&mut sim), Some(Kw::new(0.01)));
    sim.thermostat_write(&bathroom, 27.0);
    assert_eq!(reported(&mut sim), Some(Kw::new(1.6)));
}

#[test]
fn s01_quiet_hour_does_nothing() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(60));
    assert_eq!(sim.writes(), 0);
    assert_eq!(sim.sheds(), 0);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s02_evening_spike_sheds_in_priority_order_and_restores_with_hysteresis() {
    let sim = spike(Mode::Active, 20, 25, 2.5);
    assert!(sim.sheds() >= 1);
    // Bathroom (priority 1) goes first.
    let first = sim.log.iter().find(|l| l.contains("] shed")).unwrap();
    assert!(first.contains("shed bathroom"), "{first}");
    // Everything is back at base by the end of the hour.
    for (d, z) in sim.last_status().heaters() {
        assert_eq!(z.decision, z.base, "{}", d.id);
        assert!(!z.shed);
    }
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s03_late_spike_needs_less_than_early_spike() {
    let early = spike(Mode::Active, 5, 5, 3.5);
    let late = spike(Mode::Active, 52, 5, 3.5);
    let (e, l) = (early.sheds(), late.sheds());
    assert!(e > l, "early {e} late {l}");
    insta::assert_snapshot!("s03_early", early.snapshot());
    insta::assert_snapshot!("s03_late", late.snapshot());
}

#[test]
fn s04_kettle_shorter_than_the_averaging_window_is_ignored() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.background = 0.5;
    sim.run(mins(30));
    sim.background += 2.5;
    sim.run(SignedDuration::from_secs(20));
    sim.background -= 2.5;
    sim.run(mins(29) + SignedDuration::from_secs(40));
    assert_eq!(sim.sheds(), 0);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s05_stale_meter_mid_shed_restores_everything() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(20));
    sim.background += 3.0;
    sim.run(mins(10));
    assert!(sim.sheds() >= 2);
    sim.meter_alive = false;
    sim.run(mins(10));
    for (d, z) in sim.last_status().heaters() {
        assert!(!z.shed, "{}", d.id);
        assert_eq!(z.decision, z.base);
    }
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s06_user_raising_a_shed_zone_overrides_it_for_two_hours() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(20));
    sim.background += 2.5;
    sim.run(mins(5));
    let bathroom = DeviceId::new("bathroom").unwrap();
    assert!(
        sim.last_status()
            .heaters()
            .any(|(d, z)| d.id == bathroom && z.shed)
    );
    sim.user_sets("bathroom", 27.0);
    sim.run(mins(30));
    let status = sim.last_status();
    let z = status.heaters().find(|(d, _)| d.id == bathroom).unwrap().1;
    assert!(!z.shed);
    assert_eq!(z.base, Some(Celsius::new(27.0)));
    assert_eq!(z.override_until, Some(ts("2026-11-15T19:25:00Z")));
    // The load stays high; once the override expires, bathroom is sheddable again.
    sim.run(mins(110));
    let status = sim.last_status();
    let z = status.heaters().find(|(d, _)| d.id == bathroom).unwrap().1;
    assert_eq!(z.override_until, None);
    assert!(z.shed, "sheddable again after the override");
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s07_hour_rollover_restores_staggered_without_a_forced_release() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(40));
    sim.background += 2.5;
    sim.run(mins(20));
    sim.background -= 2.5;
    sim.run(mins(20));
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s08_observe_mode_never_writes_but_reports_would_writes() {
    let sim = spike(Mode::Observe, 20, 25, 2.5);
    assert_eq!(sim.writes(), 0);
    assert!(sim.would_writes() > 0);
    insta::assert_snapshot!(sim.snapshot());
    let active = spike(Mode::Active, 20, 25, 2.5);
    assert_eq!(sim.sheds(), active.sheds(), "observe must not cascade");
}

fn hour_record(at: &str, kwh: f64) -> HourEnergy {
    HourEnergy {
        hour: HourStart::containing(ts(at)),
        kwh: Kwh::new(kwh),
        quality: Quality::Measured,
    }
}

fn with_hours(hours: &[(&str, f64)]) -> PersistedState {
    PersistedState {
        hours: hours
            .iter()
            .map(|&(at, kwh)| {
                let e = hour_record(at, kwh);
                (e.hour, e)
            })
            .collect(),
        ..PersistedState::default()
    }
}

#[test]
fn s09_earlier_high_hour_today_relaxes_the_limit() {
    let run = |state: PersistedState| {
        let mut sim = Sim::with_state("2026-11-15T17:00:00Z", Mode::Active, state);
        sim.background += 2.0;
        sim.run(mins(60));
        sim
    };
    let today = run(with_hours(&[("2026-11-15T07:00:00Z", 7.0)]));
    let yesterday = run(with_hours(&[("2026-11-14T17:00:00Z", 7.0)]));
    assert_eq!(today.sheds(), 0, "today already has a 7 kWh hour");
    assert!(yesterday.sheds() > 0, "another day's peak relaxes nothing");
    assert_eq!(
        today.last_status().limit.effective,
        Kwh::new(7.0) - Kwh::new(0.3)
    );
    insta::assert_snapshot!(today.snapshot());
}

#[test]
fn s10_month_rollover_resets_the_ledger() {
    let state = with_hours(&[("2026-11-30T12:00:00Z", 7.0), ("2026-11-29T12:00:00Z", 6.0)]);
    let mut sim = Sim::with_state("2026-11-30T22:50:00Z", Mode::Active, state);
    sim.run(mins(5));
    assert_eq!(sim.last_status().top_days.len(), 2);
    assert_eq!(sim.last_status().limit.allowed, Kwh::new(7.0));
    // 23:00Z is midnight on 1 December locally.
    sim.run(mins(15));
    let s = sim.last_status();
    assert_eq!(s.top_days, Vec::<crate::peaks::DayPeak>::new());
    assert_eq!(s.limit.allowed, Kwh::new(5.0));
    assert_eq!(s.top_average, Kw::ZERO);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s34_a_lost_tier_stops_shedding_at_the_old_bound() {
    // 8.0 + 6.9 = 14.9 kWh: the month can still end below 5 kW.
    let state = with_hours(&[("2026-11-10T17:00:00Z", 8.0), ("2026-11-11T17:00:00Z", 6.9)]);
    let mut sim = Sim::with_state("2026-11-15T17:00:00Z", Mode::Active, state);
    sim.background += 2.0;
    sim.run(mins(60));
    // The guard held the hour under 5 kWh, but its third day still loses the 2–5 kW tier.
    let held = hour_energy(&sim, "2026-11-15T17:00:00Z");
    assert!((4.0..4.7).contains(&held), "{held}");
    assert!(sim.sheds() > 0);
    let sheds = sim.sheds();
    sim.run(mins(60));
    let s = sim.last_status();
    assert_eq!(s.limit.allowed, Kwh::new(10.0));
    assert!(matches!(
        s.limit.basis,
        LimitBasis::TierLost { target, .. } if target == Kw::new(5.0)
    ));
    assert_eq!(sim.sheds(), sheds, "nothing is shed against the old bound");
    assert!(hour_energy(&sim, "2026-11-15T18:00:00Z") > 5.0);
    insta::assert_snapshot!(sim.snapshot());
}

/// Runs through a local day and returns its measured hours.
fn local_day(start: &str, day: Date) -> Vec<HourEnergy> {
    let mut sim = Sim::new(start, Mode::Observe);
    sim.run(SignedDuration::from_hours(27));
    let cal = calendar();
    let mut hours: BTreeMap<HourStart, HourEnergy> = BTreeMap::new();
    for (_, o) in &sim.outputs {
        if let Output::PersistHour(e) = o {
            hours.insert(e.hour, *e);
        }
    }
    hours
        .into_values()
        .filter(|e| cal.date_of(e.hour) == day)
        .collect()
}

#[test]
fn s11_dst_days_have_23_and_25_measured_hours() {
    let spring = local_day("2026-03-28T22:00:00Z", Date::new(2026, 3, 29).unwrap());
    assert_eq!(spring.len(), 23);
    assert!(spring.iter().all(|e| e.quality == Quality::Measured));
    let autumn = local_day("2026-10-24T21:00:00Z", Date::new(2026, 10, 25).unwrap());
    assert_eq!(autumn.len(), 25);
    assert!(autumn.iter().all(|e| e.quality == Quality::Measured));
    // Every hour of the quiet house used 4.33 kWh (1 kW background, 3.3 kW of floors and
    // 3 × 10 W standby), including both 02:00 hours.
    assert!(autumn.iter().all(|e| (e.kwh.value() - 4.33).abs() < 1e-6));
}

#[test]
fn s12_restart_mid_shed_continues_and_restores_later() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(20));
    sim.background += 2.5;
    sim.run(mins(5));
    let shed_before: Vec<_> = sim
        .last_status()
        .heaters()
        .filter(|(_, z)| z.shed)
        .map(|(d, _)| d.id.clone())
        .collect();
    assert_ne!(shed_before, Vec::<DeviceId>::new());
    let writes_before = sim.writes();
    sim.restart();
    sim.run(mins(1));
    assert_eq!(
        sim.writes(),
        writes_before,
        "no restore-then-reshed flapping"
    );
    let shed_after: Vec<_> = sim
        .last_status()
        .heaters()
        .filter(|(_, z)| z.shed)
        .map(|(d, _)| d.id.clone())
        .collect();
    assert_eq!(shed_before, shed_after);
    sim.background -= 2.5;
    sim.run(mins(30));
    assert!(
        sim.last_status()
            .heaters()
            .all(|(_, z)| !z.shed && z.decision == z.base)
    );
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s13_leaving_active_restores_every_shed_zone_at_once() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(20));
    sim.background += 3.0;
    sim.run(mins(5));
    assert!(sim.sheds() >= 2);
    sim.set_mode(Mode::Observe);
    // All floors are back at their own setpoint immediately, then nothing more is written.
    assert!(sim.floors.iter().all(|f| f.setpoint == f.wanted));
    let writes = sim.writes();
    sim.run(mins(10));
    assert_eq!(sim.writes(), writes);
    assert!(
        sim.would_writes() > 0,
        "observe keeps reporting what it would do"
    );
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s14_ev_charging_makes_the_limit_unreachable_and_says_so() {
    let mut sim = Sim::new("2026-11-15T17:00:00Z", Mode::Active);
    sim.run(mins(10));
    // An 11 kW charger: shedding every floor still cannot hold 5 kWh this hour.
    sim.background += 11.0;
    sim.run(mins(30));
    sim.background -= 11.0;
    sim.run(mins(20));
    let unreachable = sim.count(|o| {
        matches!(o, Output::PersistEvent(e) if matches!(e.kind, EventKind::Guard { event: GuardEvent::LimitUnreachable { .. } }))
    });
    assert!(unreachable >= 1);
    insta::assert_snapshot!(sim.snapshot());
}

// ---- EV charger ----

fn is_charger_limit(o: &Output) -> bool {
    matches!(o, Output::PersistEvent(e) if matches!(e.kind, EventKind::Guard { event: GuardEvent::ChargerLimit { .. } }))
}

fn hour_energy(sim: &Sim, hour: &str) -> f64 {
    sim.outputs
        .iter()
        .rev()
        .find_map(|(_, o)| match o {
            Output::PersistHour(e) if e.hour == HourStart::containing(ts(hour)) => Some(e.kwh),
            _ => None,
        })
        .unwrap()
        .value()
}

fn charger_limit(sim: &Sim) -> Option<f64> {
    sim.last_status()
        .chargers()
        .next()
        .unwrap()
        .1
        .limit
        .map(|l| l.current().value())
}

/// A car plugged in at 15 A mid-evening: stepping the charger down is enough, and the
/// floors stay warm.
#[test]
fn s15_ev_is_stepped_down_and_the_floors_stay_untouched() {
    let mut sim = Sim::with_charger(
        "2026-11-15T17:00:00Z",
        Mode::Active,
        ChargerConfig::default(),
    );
    sim.background = 0.3;
    sim.run(mins(30));
    sim.plug_in();
    sim.run(mins(31));
    let floor_sheds = sim.count_before("2026-11-15T18:00:00Z", |o| {
        matches!(o, Output::PersistEvent(e) if matches!(e.kind, EventKind::Guard { event: GuardEvent::Shed { .. } }))
    });
    assert_eq!(floor_sheds, 0, "no floor was shed this hour");
    assert!(sim.charger_writes() >= 1);
    assert!(hour_energy(&sim, "2026-11-15T17:00:00Z") <= 5.0);
    insta::assert_snapshot!(sim.snapshot());
}

/// A car at 15 A on top of a cold house: the charger is limited first, and floors are shed
/// only for what it can't cover even at 6 A. After the car is full the floors come back before the charger is released.
#[test]
fn s16_floors_are_shed_only_after_the_charger_reaches_its_floor() {
    let mut sim = Sim::with_charger(
        "2026-11-15T17:00:00Z",
        Mode::Active,
        ChargerConfig::default(),
    );
    sim.plug_in();
    sim.run(mins(30));
    let first_charger = sim
        .outputs
        .iter()
        .position(|(_, o)| is_charger_limit(o))
        .unwrap();
    let first_floor = sim
        .outputs
        .iter()
        .position(|(_, o)| matches!(o, Output::PersistEvent(e) if matches!(e.kind, EventKind::Guard { event: GuardEvent::Shed { .. } })))
        .unwrap();
    assert!(first_charger < first_floor);
    // 6 A plus the floors is still 0.98 kW too much, so a floor has to go; with bathroom
    // shed, 7 A is enough.
    assert_eq!(charger_limit(&sim), Some(7.0));
    sim.ev.demand = 0.0;
    sim.run(mins(40));
    assert!(hour_energy(&sim, "2026-11-15T17:00:00Z") <= 5.0);
    assert_eq!(charger_limit(&sim), None, "released once there is room");
    assert!(sim.last_status().heaters().all(|(_, z)| !z.shed));
    insta::assert_snapshot!(sim.snapshot());
}

/// The same evening with pausing allowed: the charger is paused instead of shedding floors.
#[test]
fn s17_pausing_when_allowed_spares_the_floors() {
    let run = |pause_allowed| {
        let cfg = ChargerConfig {
            pause_allowed,
            ..ChargerConfig::default()
        };
        let mut sim = Sim::with_charger("2026-11-15T17:00:00Z", Mode::Active, cfg);
        sim.plug_in();
        sim.run(mins(60));
        sim
    };
    let paused = run(true);
    let at_six = run(false);
    assert!(
        paused.sheds() < at_six.sheds(),
        "{} vs {}",
        paused.sheds(),
        at_six.sheds()
    );
    assert!(
        paused
            .log
            .iter()
            .any(|l| l.contains("limit charger to 0 A"))
    );
    assert!(
        !at_six
            .log
            .iter()
            .any(|l| l.contains("limit charger to 0 A"))
    );
    insta::assert_snapshot!(paused.snapshot());
}

/// The charger stops answering: it is released by the guard (its limit expires by
/// itself) and the floors carry the load.
#[test]
fn s18_a_stale_charger_leaves_the_floors_to_guard_alone() {
    let mut sim = Sim::with_charger(
        "2026-11-15T17:00:00Z",
        Mode::Active,
        ChargerConfig::default(),
    );
    sim.background = 0.3;
    sim.run(mins(20));
    sim.plug_in();
    sim.run(mins(5));
    assert!(charger_limit(&sim).is_some());
    sim.ev.polled = false;
    // The last reading stays fresh for 3 minutes (a refresh may still go out); after that
    // nothing reaches the charger, and its limit expires by itself.
    sim.run(mins(4));
    let writes = sim.charger_writes();
    sim.run(mins(30));
    assert_eq!(
        sim.charger_writes(),
        writes,
        "nothing is written to an unreachable charger"
    );
    assert!(
        sim.log
            .iter()
            .any(|l| l.contains("release charger (ChargerUnavailable)"))
    );
    assert!(sim.sheds() > 0);
    insta::assert_snapshot!(sim.snapshot());
}

/// Observe mode with the car charging: nothing is written, the charger would be limited,
/// and the floors are not shed more than in active mode.
#[test]
fn s19_observe_mode_with_the_ev_does_not_cascade() {
    let run = |mode| {
        let mut sim = Sim::with_charger("2026-11-15T17:00:00Z", mode, ChargerConfig::default());
        sim.plug_in();
        sim.run(mins(60));
        sim
    };
    let observe = run(Mode::Observe);
    let active = run(Mode::Active);
    assert_eq!(observe.charger_writes() + observe.writes(), 0);
    assert!(observe.count(|o| matches!(o, Output::WouldWriteCharger { .. })) > 0);
    assert!(
        observe.sheds() <= active.sheds(),
        "{} vs {}",
        observe.sheds(),
        active.sheds()
    );
    insta::assert_snapshot!(observe.snapshot());
}

/// Unplugging clears the charger's limit by itself: no release write, no retries.
#[test]
fn s20_unplugging_a_limited_car_needs_no_write() {
    let mut sim = Sim::with_charger(
        "2026-11-15T17:00:00Z",
        Mode::Active,
        ChargerConfig::default(),
    );
    sim.plug_in();
    sim.run(mins(10));
    assert!(charger_limit(&sim).is_some());
    sim.unplug();
    let writes = sim.charger_writes();
    sim.run(mins(30));
    assert_eq!(sim.charger_writes(), writes);
    assert_eq!(charger_limit(&sim), None);
    assert_eq!(
        sim.persisted.devices[&DeviceId::new("car").unwrap()].charger_write,
        None
    );
    insta::assert_snapshot!(sim.snapshot());
}

/// The user sets a temporary limit in the app while the guard limits the charger: the guard
/// leaves the charger alone (no write over the user's limit) and sheds floors instead.
#[test]
fn s21_a_temporary_limit_from_the_app_is_an_override() {
    let mut sim = Sim::with_charger(
        "2026-11-15T17:00:00Z",
        Mode::Active,
        ChargerConfig::default(),
    );
    sim.plug_in();
    sim.run(mins(10));
    sim.user_limits_charger(12.0);
    let writes = sim.charger_writes();
    sim.run(mins(30));
    assert_eq!(sim.charger_writes(), writes);
    let status = *sim.last_status().chargers().next().unwrap().1;
    assert_eq!(status.limit, None);
    assert_eq!(status.override_until, Some(ts("2026-11-15T19:10:30Z")));
    assert!(sim.sheds() > 0);
    insta::assert_snapshot!(sim.snapshot());
}

/// Leaving active mode releases the charger at once; a restart mid-limit keeps it.
#[test]
fn s22_restart_keeps_and_leaving_active_releases_the_charger_limit() {
    let mut sim = Sim::with_charger(
        "2026-11-15T17:00:00Z",
        Mode::Active,
        ChargerConfig::default(),
    );
    sim.plug_in();
    sim.run(mins(10));
    let limited = charger_limit(&sim);
    assert!(limited.is_some());
    let writes = sim.charger_writes();
    sim.restart();
    sim.run(mins(1));
    assert_eq!(
        sim.charger_writes(),
        writes,
        "no release-then-limit flapping"
    );
    assert_eq!(charger_limit(&sim), limited);
    sim.set_mode(Mode::Observe);
    assert_eq!(sim.charger_writes(), writes + 1);
    assert!(sim.log.last().unwrap().contains("mode active -> observe"));
    assert!(
        sim.ev.offered(sim.now) >= 15.0,
        "back to the app's own limit"
    );
    insta::assert_snapshot!(sim.snapshot());
}

// ---- one priority order across kinds ----

/// Index of the first output matching `f`.
fn first(sim: &Sim, f: impl Fn(&Output) -> bool) -> Option<usize> {
    sim.outputs.iter().position(|(_, o)| f(o))
}

/// Index of the last output matching `f`.
fn last(sim: &Sim, f: impl Fn(&Output) -> bool) -> Option<usize> {
    sim.outputs.iter().rposition(|(_, o)| f(o))
}

fn guard_event(o: &Output) -> Option<&GuardEvent> {
    let Output::PersistEvent(crate::io::Event {
        kind: EventKind::Guard { event },
        ..
    }) = o
    else {
        return None;
    };
    Some(event)
}

fn shed_of(device: &'static str) -> impl Fn(&Output) -> bool {
    move |o| matches!(guard_event(o), Some(GuardEvent::Shed { device: d, .. }) if d.as_str() == device)
}

fn release_of(device: &'static str) -> impl Fn(&Output) -> bool {
    move |o| matches!(guard_event(o), Some(GuardEvent::Release { device: d, .. }) if d.as_str() == device)
}

fn charger_released(o: &Output) -> bool {
    matches!(guard_event(o), Some(GuardEvent::ChargerRelease { .. }))
}

/// The car charging at 15 A on a cold evening, at `priority` in the shed order, with `extra`
/// kW of other loads.
fn car_at(priority: u8, extra: f64, minutes: i64) -> Sim {
    let cfg = ChargerConfig {
        priority,
        ..ChargerConfig::default()
    };
    let mut sim = Sim::with_charger("2026-11-15T17:00:00Z", Mode::Active, cfg);
    sim.background += extra;
    sim.plug_in();
    sim.run(mins(minutes));
    sim
}

/// The car after bathroom (1) and hallway (3): both floors are shed before its current is
/// touched, and nothing after it is.
#[test]
fn s23_two_floors_go_before_the_car() {
    let sim = car_at(4, 0.0, 30);
    let bathroom = first(&sim, shed_of("bathroom")).unwrap();
    let hallway = first(&sim, shed_of("hallway")).unwrap();
    let car = first(&sim, is_charger_limit).unwrap();
    assert!(bathroom < car && hallway < car, "{}", sim.snapshot());
    assert_eq!(first(&sim, shed_of("basement")), None);
    insta::assert_snapshot!(sim.snapshot());
}

/// The car last, with the oven on: every floor that draws is shed first, and the car is
/// limited only for what they can't cover.
#[test]
fn s24_the_car_last() {
    let sim = car_at(7, 1.5, 30);
    let car = first(&sim, is_charger_limit).unwrap();
    for floor in ["bathroom", "hallway", "basement"] {
        assert!(first(&sim, shed_of(floor)).unwrap() < car, "{floor}");
    }
    insta::assert_snapshot!(sim.snapshot());
}

/// The car after bathroom, both held while the oven is on. Once there is room again the car,
/// only partly limited, comes back step by step and is released before bathroom (earlier in
/// the order) is restored.
#[test]
fn s25_a_partly_limited_car_is_restored_before_earlier_devices() {
    let cfg = ChargerConfig {
        priority: 2,
        ..ChargerConfig::default()
    };
    let mut sim = Sim::with_charger("2026-11-15T17:00:00Z", Mode::Active, cfg);
    sim.background = 0.2;
    for f in &mut sim.floors {
        f.needs_heat = f.id.as_str() == "bathroom";
    }
    sim.report_thermostats();
    sim.plug_in();
    sim.run(mins(10));
    sim.background += 1.5;
    sim.run(mins(15));
    assert!(sim.last_status().heaters().any(|(_, z)| z.shed));
    let limited = charger_limit(&sim).unwrap();
    assert!((6.0..15.0).contains(&limited), "{limited}");
    sim.background -= 1.5;
    sim.run(mins(35));
    let released = first(&sim, charger_released).unwrap();
    let bathroom = last(&sim, release_of("bathroom")).unwrap();
    assert!(released < bathroom, "{}", sim.snapshot());
    insta::assert_snapshot!(sim.snapshot());
}

/// An evening with the heat pump first in the order: quiet, then `extra` kW from `from` for
/// `dur`.
fn heat_pump_spike(mode: Mode, priority: u8, extra: f64) -> Sim {
    let mut sim = Sim::with_heat_pump("2026-11-15T17:00:00Z", mode, priority);
    sim.run(mins(15));
    sim.background += extra;
    sim.run(mins(25));
    sim.background -= extra;
    sim.run(mins(20));
    sim
}

fn heat_pump_status(sim: &Sim) -> crate::io::HeaterStatus {
    let (_, h) = sim
        .last_status()
        .heaters()
        .find(|(d, _)| is_unit(&d.id))
        .unwrap();
    h.clone()
}

#[test]
fn s26_a_heat_pump_is_set_back_resent_while_held_and_restored_with_repeats() {
    let sim = heat_pump_spike(Mode::Active, 0, 1.5);
    let first = sim.log.iter().find(|l| l.contains("] shed")).unwrap();
    assert!(first.contains("shed heat_pump"), "{first}");
    // Set back, its repeat, a resend while held, the restore and its repeat.
    assert!(sim.sends() >= 5, "{}", sim.sends());
    let h = heat_pump_status(&sim);
    assert!(!h.shed);
    assert_eq!(h.sent, Some(Celsius::new(24.0)));
    assert_eq!(sim.unit.as_ref().unwrap().setpoint, 24.0);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s27_a_lost_restore_is_recovered_by_its_repeat() {
    let mut sim = Sim::with_heat_pump("2026-11-15T17:00:00Z", Mode::Active, 0);
    sim.run(mins(15));
    sim.background += 1.5;
    sim.run(mins(15));
    assert!(heat_pump_status(&sim).shed);
    sim.background -= 1.5;
    // The restore is lost; its repeat a minute later gets through.
    sim.unit().drop = 1;
    sim.run(mins(30));
    assert_eq!(sim.unit().drop, 0, "a command was dropped");
    assert_eq!(sim.unit().setpoint, 24.0);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s28_the_remote_seen_while_shed_overrides_the_heat_pump() {
    let mut sim = Sim::with_heat_pump("2026-11-15T17:00:00Z", Mode::Active, 0);
    sim.run(mins(15));
    sim.background += 1.5;
    sim.run(mins(5));
    assert!(heat_pump_status(&sim).shed);
    sim.remote(Some(25.0));
    let sends = sim.sends();
    sim.run(mins(60));
    assert_eq!(sim.sends(), sends, "the remote's setting is left alone");
    let h = heat_pump_status(&sim);
    assert!(!h.shed);
    assert_eq!(h.base, Some(Celsius::new(25.0)));
    assert_eq!(h.override_until, Some(ts("2026-11-15T19:20:00Z")));
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s29_a_heat_pump_switched_off_from_the_remote_is_never_written() {
    let mut sim = Sim::with_heat_pump("2026-11-15T17:00:00Z", Mode::Active, 0);
    sim.remote(None);
    sim.run(mins(15));
    sim.background += 2.5;
    sim.run(mins(25));
    sim.background -= 2.5;
    sim.run(mins(20));
    assert_eq!(sim.sends(), 0);
    assert!(sim.sheds() > 0, "the floors are shed instead");
    let h = heat_pump_status(&sim);
    assert_eq!((h.base, h.decision), (None, None));
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s30_leaving_active_restores_the_heat_pump_and_repeats_once() {
    let mut sim = Sim::with_heat_pump("2026-11-15T17:00:00Z", Mode::Active, 0);
    sim.run(mins(15));
    sim.background += 1.5;
    sim.run(mins(5));
    assert!(heat_pump_status(&sim).shed);
    sim.set_mode(Mode::Observe);
    assert_eq!(
        sim.unit().setpoint,
        24.0,
        "restored as the last act of Active"
    );
    let sends = sim.sends();
    sim.run(mins(20));
    assert_eq!(sim.sends(), sends + 1, "exactly one repeat in observe mode");
    assert!(sim.would_writes() + sim.would_sends() > 0);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s31_restart_mid_shed_keeps_the_heat_pump_set_back() {
    let mut sim = Sim::with_heat_pump("2026-11-15T17:00:00Z", Mode::Active, 0);
    sim.run(mins(15));
    sim.background += 1.5;
    sim.run(mins(15));
    assert!(heat_pump_status(&sim).shed);
    sim.restart();
    sim.run(mins(1));
    assert!(
        heat_pump_status(&sim).shed,
        "no restore-then-reshed flapping"
    );
    assert_eq!(sim.unit().setpoint, 20.0);
    sim.background -= 1.5;
    sim.run(mins(30));
    assert_eq!(sim.unit().setpoint, 24.0);
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s32_the_heat_pump_after_the_floors() {
    let sim = heat_pump_spike(Mode::Active, 7, 4.0);
    let order: Vec<_> = sim
        .log
        .iter()
        .filter_map(|l| l.split("] shed ").nth(1))
        .filter_map(|l| l.split(' ').next())
        .collect();
    assert_eq!(order.last(), Some(&"heat_pump"), "{order:?}");
    insta::assert_snapshot!(sim.snapshot());
}

#[test]
fn s33_observe_mode_reports_would_sends_without_a_cascade() {
    let sim = heat_pump_spike(Mode::Observe, 0, 1.5);
    assert_eq!(sim.sends(), 0);
    let would = sim.would_sends();
    assert!(would >= 2, "{would}");
    // The heat pump's unseen saving is credited, so observe mode sheds no more than active.
    let active = heat_pump_spike(Mode::Active, 0, 1.5);
    assert!(
        sim.sheds() <= active.sheds(),
        "{} > {}",
        sim.sheds(),
        active.sheds()
    );
    insta::assert_snapshot!(sim.snapshot());
}

// ---- fairness groups ----

/// An evening of `cycles` busy spells: an extra 1 kW on for 20 minutes, then off for 20,
/// with the three heated floors (bathroom 1, hallway 3, basement 6) and the heat pump after
/// them (9). Returns each floor's shed minutes, sampled every minute.
fn busy_evening(group: bool, cycles: usize) -> (Sim, BTreeMap<String, u32>) {
    let mut sim = Sim::with_heat_pump("2026-11-15T16:00:00Z", Mode::Active, 9);
    if group {
        sim.fair(&["bathroom", "hallway", "basement"]);
    }
    let mut shed: BTreeMap<String, u32> = BTreeMap::new();
    for _ in 0..cycles {
        for extra in [1.0, 0.0] {
            sim.background = extra;
            for _ in 0..20 {
                sim.run(mins(1));
                for (d, h) in sim.last_status().heaters() {
                    if h.shed {
                        *shed.entry(d.id.as_str().to_owned()).or_default() += 1;
                    }
                }
            }
        }
    }
    (sim, shed)
}

/// Without a group the first floor in the order takes nearly every spell; in one group the
/// spells go round by shed debt. The heat pump, after the group, is never shed.
#[test]
fn s34_a_fairness_group_shares_the_shedding() {
    let floors = ["bathroom", "hallway", "basement"];
    let (_, fixed) = busy_evening(false, 9);
    let (sim, fair) = busy_evening(true, 9);
    let minutes = |m: &BTreeMap<String, u32>| floors.map(|f| m.get(f).copied().unwrap_or(0));
    let (fixed, fair) = (minutes(&fixed), minutes(&fair));
    assert!(fixed[0] > 4 * (fixed[1] + fixed[2]), "{fixed:?}");
    let (lo, hi) = (fair.iter().min().unwrap(), fair.iter().max().unwrap());
    assert!(
        *lo > 0 && f64::from(*hi) <= 1.5 * f64::from(*lo),
        "{fair:?}"
    );
    assert!(!heat_pump_status(&sim).shed);
    assert_eq!(
        first(&sim, shed_of("heat_pump")),
        None,
        "{}",
        sim.snapshot()
    );
}
