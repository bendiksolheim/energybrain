//! The engine: single owner of all state. `handle` turns one [`Input`] into [`Output`]s.
//!
//! Only `Tick` evaluates the guard and the policies; other inputs just update state (and
//! persist what they learned). Time always comes from the input.

use std::collections::BTreeMap;

use jiff::Timestamp;

use crate::actuator::Actuation;
use crate::arbiter::{Decision, arbitrate};
use crate::charger::{Charger, ChargerActuation, ChargerTarget, ChargerWriteRecord};
use crate::device::{Device, DeviceConfig};
use crate::energy::{HourEnergy, Meter, MeterConfig, MeterSnapshot};
use crate::guard::{GuardConfig, GuardInput, GuardState, ReleaseReason};
use crate::heater::{Heater, HeatingState, Link, Override, RemoteReport, Sent, SetpointReport};
use crate::ids::DeviceId;
use crate::io::{
    DeviceDetail, DeviceStatus, Event, EventKind, HeaterStatus, Input, Load, Output, Status,
};
use crate::ladder::{Hold, Shed};
use crate::mode::Mode;
use crate::monitor::MonitorStatus;
use crate::peaks::{self, HourLimit, MonthLedger, hour_limit};
use crate::policy::{Context, ManualOverride, PeakGuardCaps, Policy, Proposal, UserSetpointBase};
use crate::tariff::CapacityTariff;
use crate::time::{HourStart, LocalCalendar};
use crate::units::{Celsius, Kw, Kwh};

/// Everything the engine is configured with.
#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Local calendar for day/month bucketing.
    pub calendar: LocalCalendar,
    /// The capacity tariff: the month's tier, and the next tier's bound once the target is
    /// lost.
    pub tariff: CapacityTariff,
    /// Upper bound of the target tier.
    pub target: Kw,
    /// Subtracted from the allowed energy to get the effective limit.
    pub safety_margin: Kwh,
    /// Meter model tuning.
    pub meter: MeterConfig,
    /// Guard tuning (hour-wide; each device has its own settings).
    pub guard: GuardConfig,
    /// The devices, in configuration order (ids are unique).
    pub devices: Vec<DeviceConfig>,
}

/// What is persisted for one device. Each kind uses its own fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersistedDevice {
    /// Runtime shed permission (any sheddable kind).
    pub shed_allowed: Option<bool>,
    /// A read-back heater's learned base setpoint.
    pub base: Option<Celsius>,
    /// A write-only heater's base learned from its remote, and the configured setpoint it
    /// was learned under.
    pub remote_base: Option<(HeatingState, Celsius)>,
    /// Our last write to a heater.
    pub last_write: Option<(Celsius, Timestamp)>,
    /// A heater's learned heating power.
    pub heating_kw: Option<Kw>,
    /// A heater's override.
    pub manual: Option<Override>,
    /// Our last write to a charger, until released.
    pub charger_write: Option<ChargerWriteRecord>,
}

/// State loaded at startup.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersistedState {
    /// Last mode; `None` on first ever start (then `Observe`).
    pub mode: Option<Mode>,
    /// Stored hours (at least the current month).
    pub hours: BTreeMap<HourStart, HourEnergy>,
    /// Stored device state.
    pub devices: BTreeMap<DeviceId, PersistedDevice>,
}

impl PersistedState {
    /// Applies the persistence part of an output (what a store does), ignoring the rest.
    /// Useful for in-memory stores and restart tests.
    pub fn apply(&mut self, output: &Output) {
        match output {
            Output::PersistHour(e) => {
                self.hours.insert(e.hour, *e);
            }
            Output::PersistSetpointWrite { device, value, at } => {
                self.device(device).last_write = Some((*value, *at));
            }
            Output::PersistBase { device, value } => self.device(device).base = Some(*value),
            Output::PersistRemoteBase {
                device,
                base,
                configured,
            } => self.device(device).remote_base = Some((*base, *configured)),
            Output::PersistOverride { device, manual } => self.device(device).manual = *manual,
            Output::PersistHeatingPower { device, heating_kw } => {
                self.device(device).heating_kw = Some(*heating_kw);
            }
            Output::PersistMode(mode) => self.mode = Some(*mode),
            Output::PersistShedAllowed { device, allowed } => {
                self.device(device).shed_allowed = Some(*allowed);
            }
            Output::PersistChargerWrite { device, write } => {
                self.device(device).charger_write = *write;
            }
            Output::WriteSetpoint { .. }
            | Output::WouldWriteSetpoint { .. }
            | Output::WriteCharger { .. }
            | Output::WouldWriteCharger { .. }
            | Output::PublishStatus(_)
            | Output::PersistDeviceHour { .. }
            | Output::PersistEvent(_) => {}
        }
    }

    fn device(&mut self, id: &DeviceId) -> &mut PersistedDevice {
        self.devices.entry(id.clone()).or_default()
    }
}

/// The decision core.
pub struct Engine {
    cfg: EngineConfig,
    mode: Mode,
    meter: Meter,
    ledger: MonthLedger,
    devices: BTreeMap<DeviceId, Device>,
    guard: GuardState,
    policies: Vec<Box<dyn Policy + Send + Sync>>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("mode", &self.mode)
            .field("devices", &self.devices.len())
            .field("guard", &self.guard)
            .finish_non_exhaustive()
    }
}

/// Restores a heater's persisted state. A write-only heater's base learned from its remote
/// holds only while the configured `base_setpoint` is the one it was learned under: a changed
/// configuration wins. Startup safety: in `Active` mode, a heater whose last write is its
/// shed cap is taken back into the shed set (shed since that write), so the guard decides
/// whether to keep or release it; a write-only heater's command then counts as repeated.
fn restore_heater(
    h: &mut Heater,
    p: &PersistedDevice,
    resume: bool,
    now: Timestamp,
) -> Option<Shed> {
    h.heating_kw = p.heating_kw;
    h.shed_allowed_override = p.shed_allowed;
    h.manual = p.manual;
    match &mut h.link {
        Link::ReadBack(link) => {
            h.base = p.base;
            link.last_write = p.last_write;
        }
        Link::WriteOnly(link) => {
            if let Some((base, configured)) = p.remote_base
                && configured == link.settings.base_setpoint
            {
                h.base = base.setpoint();
            }
            link.sent = p.last_write.map(|(value, at)| Sent {
                value,
                at,
                last: at,
                repeated: true,
            });
        }
    }
    let deadband = h.config.settings.deadband;
    let close = |a: Celsius, b: Celsius| (a - b).abs() <= deadband;
    let (w, since) = p.last_write?;
    let (cap, base, load) = (h.shed_cap()?, h.base?, h.load()?);
    (resume && close(w, cap) && !close(w, base) && h.sheddable(now)).then(|| Shed {
        device: h.id().clone(),
        since,
        changed: since,
        hold: Hold::Setpoint { load },
        reason: "still shed when the service restarted".to_owned(),
    })
}

/// Restores a charger's persisted state. Startup safety, as for heaters: a limit of ours
/// still in force goes back to the guard, which keeps or raises it.
fn restore_charger(
    c: &mut Charger,
    p: &PersistedDevice,
    resume: bool,
    now: Timestamp,
) -> Option<Shed> {
    c.last_write = p.charger_write;
    c.shed_allowed_override = p.shed_allowed;
    let w = c
        .last_write
        .filter(|w| resume && w.until > now && w.current < c.config.max_current)?;
    Some(Shed {
        device: c.id().clone(),
        since: w.at,
        changed: w.at,
        hold: Hold::Charger {
            target: ChargerTarget::at(w.current),
            step: Kw::ZERO,
        },
        reason: "still limited when the service restarted".to_owned(),
    })
}

impl Engine {
    /// Builds the engine from configuration and persisted state (see [`restore_heater`] and
    /// [`restore_charger`] for what survives a restart).
    pub fn new(cfg: EngineConfig, persisted: PersistedState, now: Timestamp) -> Self {
        let mode = persisted.mode.unwrap_or_default();
        let mut ledger = MonthLedger::new(cfg.calendar.month_of(HourStart::containing(now)));
        for e in persisted.hours.into_values() {
            ledger.upsert(&cfg.calendar, e);
        }
        let resume = mode == Mode::Active;
        let none = PersistedDevice::default();
        let mut guard = GuardState::default();
        let mut devices = BTreeMap::new();
        for dc in &cfg.devices {
            let mut d = Device::new(dc.clone());
            let p = persisted.devices.get(dc.id()).unwrap_or(&none);
            let held = match &mut d {
                Device::Heater(h) => restore_heater(h, p, resume, now),
                Device::Charger(c) => restore_charger(c, p, resume, now),
                Device::Monitor(_) => None,
            };
            guard.shed.extend(held);
            devices.insert(d.id().clone(), d);
        }
        let policies: Vec<Box<dyn Policy + Send + Sync>> = vec![
            Box::new(UserSetpointBase),
            Box::new(PeakGuardCaps),
            Box::new(ManualOverride),
        ];
        Self {
            meter: Meter::new(cfg.meter),
            cfg,
            mode,
            ledger,
            devices,
            guard,
            policies,
        }
    }

    /// The current mode.
    pub fn mode(&self) -> Mode {
        self.mode
    }

    fn heater_mut(&mut self, id: &DeviceId) -> Option<&mut Heater> {
        self.devices.get_mut(id).and_then(Device::as_heater_mut)
    }

    /// Processes one input.
    pub fn handle(&mut self, input: Input) -> Vec<Output> {
        match input {
            Input::MeterPower { at, power } => {
                self.meter.record_power(at, power);
                Vec::new()
            }
            Input::MeterCumulative { at, total } => {
                let settled = self.meter.record_cumulative(at, total);
                settled
                    .into_iter()
                    .flat_map(|e| self.record_hour(at, e))
                    .collect()
            }
            Input::HeaterSetpoint { device, at, value } => self.on_setpoint(&device, at, value),
            Input::HeaterPower { device, at, power } => self
                .heater_mut(&device)
                .and_then(|z| z.on_power(at, power))
                .map(|heating_kw| Output::PersistHeatingPower { device, heating_kw })
                .into_iter()
                .collect(),
            Input::HeaterEnergy { device, at, total } => self
                .heater_mut(&device)
                .and_then(|z| z.on_energy(at, total))
                .map(|(hour, kwh)| Output::PersistDeviceHour { device, hour, kwh })
                .into_iter()
                .collect(),
            Input::HeaterRemote { device, at, state } => self.on_remote(&device, at, state),
            Input::MonitorPower { device, at, power } => {
                if let Some(m) = self
                    .devices
                    .get_mut(&device)
                    .and_then(Device::as_monitor_mut)
                {
                    m.on_power(at, power);
                }
                Vec::new()
            }
            Input::MonitorEnergy { device, at, total } => self
                .devices
                .get_mut(&device)
                .and_then(Device::as_monitor_mut)
                .and_then(|m| m.on_energy(at, total))
                .map(|(hour, kwh)| Output::PersistDeviceHour { device, hour, kwh })
                .into_iter()
                .collect(),
            Input::Charger { device, reading } => {
                let charger = self
                    .devices
                    .get_mut(&device)
                    .and_then(Device::as_charger_mut);
                let (hour, detected) = charger.map_or((None, None), |c| {
                    (c.on_energy(&reading), c.on_reading(reading))
                });
                let hour = hour.map(|(hour, kwh)| Output::PersistDeviceHour {
                    device: device.clone(),
                    hour,
                    kwh,
                });
                let event = detected.map(|o| {
                    self.event(
                        reading.at,
                        EventKind::ChargerOverride {
                            device,
                            current: o.current,
                            until: o.until,
                        },
                    )
                });
                hour.into_iter().chain(event).collect()
            }
            Input::ChargerAvailability { device, online } => {
                if let Some(c) = self
                    .devices
                    .get_mut(&device)
                    .and_then(Device::as_charger_mut)
                {
                    c.online = online;
                }
                Vec::new()
            }
            Input::SetMode { at, mode } => self.set_mode(at, mode),
            Input::SetShedAllowed { device, allowed } => {
                let applies = self
                    .devices
                    .get_mut(&device)
                    .is_some_and(|d| d.set_shed_allowed(allowed));
                applies
                    .then_some(Output::PersistShedAllowed { device, allowed })
                    .into_iter()
                    .collect()
            }
            Input::Tick { at } => self.evaluate(at),
        }
    }

    /// Records a settled hour, and reports the target or a later aim lost by it.
    fn record_hour(&mut self, at: Timestamp, e: HourEnergy) -> Vec<Output> {
        let (tariff, target) = (&self.cfg.tariff, self.cfg.target);
        let before = peaks::aim(&self.ledger, tariff, target);
        self.ledger.upsert(&self.cfg.calendar, e);
        let after = peaks::aim(&self.ledger, tariff, target);
        let mut out = vec![Output::PersistHour(e)];
        if after > before {
            out.push(self.event(
                at,
                EventKind::TierLost {
                    from: before,
                    to: after,
                    floor_average: self.ledger.floor_average(),
                },
            ));
        }
        out
    }

    fn event(&self, at: Timestamp, kind: EventKind) -> Output {
        Output::PersistEvent(Event {
            at,
            mode: self.mode,
            kind,
        })
    }

    fn on_setpoint(&mut self, id: &DeviceId, at: Timestamp, value: Celsius) -> Vec<Output> {
        let shed = self.guard.is_shed(id);
        let Some(z) = self.heater_mut(id) else {
            return Vec::new();
        };
        let cap = if shed { z.shed_cap() } else { None };
        match z.on_setpoint(at, value, cap) {
            None | Some(SetpointReport::Echo) => Vec::new(),
            Some(SetpointReport::NewBase(value)) => vec![Output::PersistBase {
                device: id.clone(),
                value,
            }],
            Some(SetpointReport::Override(o)) => vec![
                Output::PersistBase {
                    device: id.clone(),
                    value: o.value,
                },
                Output::PersistOverride {
                    device: id.clone(),
                    manual: Some(o),
                },
                self.event(
                    at,
                    EventKind::Override {
                        device: id.clone(),
                        value: o.value,
                        until: o.until,
                    },
                ),
            ],
        }
    }

    fn on_remote(&mut self, id: &DeviceId, at: Timestamp, state: HeatingState) -> Vec<Output> {
        let shed = self.guard.is_shed(id);
        let Some(h) = self.heater_mut(id) else {
            return Vec::new();
        };
        let cap = if shed { h.shed_cap() } else { None };
        let configured = h.write_only().map(|w| w.settings.base_setpoint);
        // A heater that reports its setpoint has no remote to see.
        let Some((report, configured)) = h.on_remote(at, state, cap).zip(configured) else {
            return Vec::new();
        };
        let mut out = vec![
            Output::PersistRemoteBase {
                device: id.clone(),
                base: state,
                configured,
            },
            self.event(
                at,
                EventKind::RemoteSeen {
                    device: id.clone(),
                    setpoint: state.setpoint(),
                },
            ),
        ];
        if let RemoteReport::Override(o) = report {
            out.push(Output::PersistOverride {
                device: id.clone(),
                manual: Some(o),
            });
            out.push(self.event(
                at,
                EventKind::Override {
                    device: id.clone(),
                    value: o.value,
                    until: o.until,
                },
            ));
        }
        out
    }

    /// When the earliest pending repeat of a write-only heater's command is due, if any.
    /// After [`Engine::shutdown`], the service waits for it and sends
    /// [`Engine::final_repeat`].
    pub fn pending_repeat(&self) -> Option<Timestamp> {
        self.devices
            .values()
            .filter_map(Device::as_heater)
            .filter_map(Heater::pending_repeat)
            .min()
    }

    /// The pending repeats of write-only heaters' commands, due or not: the last thing sent
    /// before the service stops.
    pub fn final_repeat(&mut self, at: Timestamp) -> Vec<Output> {
        self.devices
            .values_mut()
            .filter_map(Device::as_heater_mut)
            .filter_map(|h| {
                let value = h.final_repeat(at)?;
                Some(Output::WriteSetpoint {
                    device: h.id().clone(),
                    value,
                    reasons: Vec::new(),
                })
            })
            .collect()
    }

    /// Restores every shed device before the service stops (Active mode only; otherwise
    /// nothing was written). The persisted mode is unchanged, and the guard sheds again after
    /// a restart if it still needs to.
    pub fn shutdown(&mut self, at: Timestamp) -> Vec<Output> {
        if self.mode != Mode::Active {
            return Vec::new();
        }
        let mut out: Vec<Output> = self
            .guard
            .release_all(ReleaseReason::GuardOff)
            .into_iter()
            .map(|event| self.event(at, EventKind::Guard { event }))
            .collect();
        let decisions = self.decide(at);
        out.extend(self.actuate_all(at, &decisions, Mode::Active));
        out
    }

    fn set_mode(&mut self, at: Timestamp, new: Mode) -> Vec<Output> {
        let old = self.mode;
        if new == old {
            return Vec::new();
        }
        // Undo every shed as the last act of Active mode.
        let mut out = self.shutdown(at);
        if new == Mode::Active {
            for d in self.devices.values_mut() {
                match d {
                    Device::Heater(h) => h.last_would_write = None,
                    Device::Charger(c) => c.last_would_write = None,
                    Device::Monitor(_) => {}
                }
            }
        }
        self.mode = new;
        out.push(Output::PersistMode(new));
        out.push(self.event(at, EventKind::ModeChanged { from: old, to: new }));
        out
    }

    fn evaluate(&mut self, now: Timestamp) -> Vec<Output> {
        let mut out = Vec::new();
        if let Some(e) = self.meter.advance(now) {
            out.extend(self.record_hour(now, e));
        }
        let hour = HourStart::containing(now);
        self.ledger.roll_to(self.cfg.calendar.month_of(hour));

        let expired: Vec<DeviceId> = self
            .devices
            .iter_mut()
            .filter_map(|(id, d)| {
                let manual = d.manual_mut()?;
                manual.take_if(|o| o.until <= now).map(|_| id.clone())
            })
            .collect();
        for device in expired {
            out.push(Output::PersistOverride {
                device: device.clone(),
                manual: None,
            });
            out.push(self.event(now, EventKind::OverrideExpired { device }));
        }

        let snap = self.meter.snapshot(now);
        let limit = hour_limit(
            &self.ledger,
            &self.cfg.calendar,
            &self.cfg.tariff,
            hour,
            self.cfg.target,
            self.cfg.safety_margin,
        );
        let input = GuardInput {
            now,
            meter: &snap,
            limit: &limit,
            devices: &self.devices,
            enabled: self.mode != Mode::Off,
            writes: self.mode == Mode::Active,
        };
        let events = self.guard.update(&self.cfg.guard, &input);
        for g in events {
            out.push(self.event(now, EventKind::Guard { event: g }));
        }

        let decisions = self.decide(now);
        out.extend(self.actuate_all(now, &decisions, self.mode));
        out.push(Output::PublishStatus(Box::new(
            self.status(now, &snap, limit, &decisions),
        )));
        out
    }

    fn decide(&self, now: Timestamp) -> BTreeMap<DeviceId, Decision> {
        let ctx = Context {
            now,
            devices: &self.devices,
            guard: &self.guard,
        };
        let proposals: Vec<Proposal> = self.policies.iter().flat_map(|p| p.propose(&ctx)).collect();
        ctx.heaters()
            .filter_map(|t| {
                let mine = proposals.iter().filter(|p| &p.zone == t.id());
                arbitrate(mine).map(|d| (t.id().clone(), d))
            })
            .collect()
    }

    /// Actuates every device: heaters towards their decisions, chargers towards the guard's
    /// target.
    fn actuate_all(
        &mut self,
        now: Timestamp,
        decisions: &BTreeMap<DeviceId, Decision>,
        mode: Mode,
    ) -> Vec<Output> {
        let mut out = Vec::new();
        for d in self.devices.values_mut() {
            match d {
                Device::Heater(h) => {
                    let shed = self.guard.is_shed(h.id());
                    out.extend(actuate_heater(h, decisions.get(h.id()), shed, now, mode));
                }
                Device::Charger(c) => out.extend(actuate_charger(c, &self.guard, now, mode)),
                Device::Monitor(_) => {}
            }
        }
        out
    }

    fn status(
        &self,
        now: Timestamp,
        snap: &MeterSnapshot,
        limit: HourLimit,
        decisions: &BTreeMap<DeviceId, Decision>,
    ) -> Status {
        let top_average = self.ledger.top_average();
        let devices = self
            .cfg
            .devices
            .iter()
            .filter_map(|dc| self.devices.get(dc.id()))
            .map(|d| self.device_status(d, now, decisions))
            .collect();
        Status {
            at: now,
            mode: self.mode,
            guard: self.guard.status,
            hour: snap.hour,
            used: snap.used,
            projected: snap.projected,
            power: snap.power,
            freshness: snap.freshness,
            meter_last_seen: snap.last_seen,
            limit,
            top_days: self.ledger.top_days(),
            top_average,
            tier: self.cfg.tariff.tier_for(top_average),
            devices,
        }
    }

    fn device_status(
        &self,
        d: &Device,
        now: Timestamp,
        decisions: &BTreeMap<DeviceId, Decision>,
    ) -> DeviceStatus {
        let (load, detail) = match d {
            Device::Heater(h) => {
                let decision = decisions.get(h.id());
                let load = h.load().map(|power| Load {
                    power,
                    estimated: !h.config.metered || h.power.is_none(),
                });
                let status = HeaterStatus {
                    base: h.base,
                    reported: h.read_back().and_then(|r| r.reported),
                    sent: h.write_only().and_then(|w| w.sent).map(|s| s.value),
                    decision: decision.map(|d| d.value),
                    reasons: decision.map(|d| d.reasons.clone()).unwrap_or_default(),
                    shed: self.guard.is_shed(h.id()),
                    shed_allowed: h.shed_allowed(),
                    override_until: h.active_override(now).map(|o| o.until),
                    metered: h.config.metered,
                    power: h.power.map(|(p, _)| p),
                    heating_kw: h.heating_kw,
                    shed_debt: self.guard.debt(h.id()),
                };
                (load, DeviceDetail::Heater(status))
            }
            Device::Charger(c) => {
                let status = c.status(now, self.guard.charger_target(c.id()));
                let load = status.reading.filter(|_| status.available).map(|r| Load {
                    power: r.power,
                    estimated: false,
                });
                (load, DeviceDetail::Charger(status))
            }
            Device::Monitor(m) => {
                let power = m.power.map(|(p, _)| p);
                let load = power.map(|power| Load {
                    power,
                    estimated: false,
                });
                (load, DeviceDetail::Monitor(MonitorStatus { power }))
            }
        };
        DeviceStatus {
            id: d.id().clone(),
            name: d.name().to_owned(),
            priority: d.priority(),
            load,
            detail,
        }
    }
}

/// Writes (or would write) a heater's decided setpoint, or repeats or resends a write-only
/// heater's last command.
fn actuate_heater(
    h: &mut Heater,
    d: Option<&Decision>,
    shed: bool,
    now: Timestamp,
    mode: Mode,
) -> Vec<Output> {
    let device = h.id().clone();
    let reasons = d.map(|d| d.reasons.clone()).unwrap_or_default();
    match h.actuate(mode, d.map(|d| d.value), shed, now) {
        Actuation::None => Vec::new(),
        Actuation::Write(value) => vec![
            Output::WriteSetpoint {
                device: device.clone(),
                value,
                reasons,
            },
            Output::PersistSetpointWrite {
                device,
                value,
                at: now,
            },
        ],
        Actuation::Repeat(value) => vec![Output::WriteSetpoint {
            device,
            value,
            reasons,
        }],
        Actuation::WouldWrite(value) => vec![Output::WouldWriteSetpoint {
            device,
            value,
            reasons,
        }],
    }
}

/// Writes (or would write) the guard's target for a charger; no target releases it.
fn actuate_charger(c: &mut Charger, guard: &GuardState, now: Timestamp, mode: Mode) -> Vec<Output> {
    let target = guard.charger_target(c.id());
    let reason = guard
        .find(c.id())
        .map_or_else(|| "no limit needed".to_owned(), |s| s.reason.clone());
    let device = c.id().clone();
    match c.actuate(mode, target, now) {
        ChargerActuation::None => Vec::new(),
        ChargerActuation::Write(write) => vec![
            Output::WriteCharger {
                device: device.clone(),
                write,
                reason,
            },
            Output::PersistChargerWrite {
                device,
                write: c.last_write,
            },
        ],
        ChargerActuation::WouldWrite(write) => vec![Output::WouldWriteCharger {
            device,
            write,
            reason,
        }],
        ChargerActuation::Forget => vec![Output::PersistChargerWrite {
            device,
            write: None,
        }],
    }
}

#[cfg(test)]
mod tests {
    use jiff::SignedDuration;
    use jiff::tz::TimeZone;

    use super::*;
    use crate::energy::Quality;
    use crate::heater::tests::{config, ts, write_only};
    use crate::heater::{Access, HeaterConfig, WriteOnlySettings};
    use crate::tariff::Step;
    use crate::units::Kr;

    const T0: &str = "2026-11-15T17:00:00Z";

    fn cfg() -> EngineConfig {
        EngineConfig {
            calendar: LocalCalendar::new(TimeZone::get("Europe/Oslo").unwrap()),
            tariff: CapacityTariff::new(
                vec![Step {
                    to: Kw::new(5.0),
                    price: Kr::new(250.0),
                }],
                Kr::new(400.0),
            )
            .unwrap(),
            target: Kw::new(5.0),
            safety_margin: Kwh::new(0.3),
            meter: MeterConfig::default(),
            guard: GuardConfig::default(),
            devices: vec![
                DeviceConfig::Heater(config("bathroom", 1)),
                DeviceConfig::Heater(config("hallway", 3)),
            ],
        }
    }

    fn with_charger() -> EngineConfig {
        let mut c = cfg();
        c.devices.push(DeviceConfig::Charger(
            crate::charger::ChargerConfig::default(),
        ));
        c
    }

    fn with_heat_pump() -> EngineConfig {
        let mut c = cfg();
        c.devices
            .push(DeviceConfig::Heater(write_only("heat_pump", 7)));
        c
    }

    fn id(s: &str) -> DeviceId {
        DeviceId::new(s).unwrap()
    }

    fn engine(state: PersistedState) -> Engine {
        Engine::new(cfg(), state, ts(T0))
    }

    fn c(v: f64) -> Celsius {
        Celsius::new(v)
    }

    #[test]
    fn a_heat_pump_base_from_the_remote_holds_until_the_configured_setpoint_changes() {
        let hp = id("heat_pump");
        let mut p = PersistedState::default();
        let remote = Engine::new(with_heat_pump(), p.clone(), ts(T0)).handle(Input::HeaterRemote {
            device: hp.clone(),
            at: ts(T0),
            state: HeatingState::Heating(c(22.0)),
        });
        for o in &remote {
            p.apply(o);
        }
        assert_eq!(
            p.devices[&hp].remote_base,
            Some((HeatingState::Heating(c(22.0)), c(24.0)))
        );
        let base = |e: &Engine| e.devices[&hp].as_heater().unwrap().base;
        let e = Engine::new(with_heat_pump(), p.clone(), ts(T0));
        assert_eq!(base(&e), Some(c(22.0)));
        let mut changed = cfg();
        changed.devices.push(DeviceConfig::Heater(HeaterConfig {
            access: Access::WriteOnly(WriteOnlySettings {
                base_setpoint: c(23.0),
                repeat_after: SignedDuration::from_secs(60),
                resend_interval: SignedDuration::from_mins(10),
            }),
            ..write_only("heat_pump", 7)
        }));
        let mut e = Engine::new(changed, p, ts(T0));
        assert_eq!(base(&e), Some(c(23.0)));
        // A remote on a heater that reports its setpoint, or an unknown device, is ignored.
        for device in [id("bathroom"), id("nope")] {
            let out = e.handle(Input::HeaterRemote {
                device,
                at: ts(T0),
                state: HeatingState::NotHeating,
            });
            assert_eq!(out, Vec::new());
        }
    }

    #[test]
    fn a_restart_resumes_a_heat_pump_shed_and_shutdown_leaves_its_repeat_pending() {
        let hp = id("heat_pump");
        let mut p = PersistedState {
            mode: Some(Mode::Active),
            ..PersistedState::default()
        };
        p.devices.insert(
            hp.clone(),
            PersistedDevice {
                last_write: Some((c(20.0), ts(T0))),
                ..PersistedDevice::default()
            },
        );
        let start = ts(T0) + SignedDuration::from_mins(5);
        let mut e = Engine::new(with_heat_pump(), p.clone(), start);
        assert!(e.guard.is_shed(&hp));
        assert_eq!(
            e.pending_repeat(),
            None,
            "a stored command counts as repeated"
        );
        let out = e.shutdown(start);
        assert!(out.iter().any(|o| matches!(o, Output::WriteSetpoint { device, value, .. } if *device == hp && *value == c(24.0))));
        let due = start + SignedDuration::from_secs(60);
        assert_eq!(e.pending_repeat(), Some(due));
        assert_eq!(
            e.final_repeat(due),
            vec![Output::WriteSetpoint {
                device: hp.clone(),
                value: c(24.0),
                reasons: Vec::new(),
            }]
        );
        assert_eq!(e.pending_repeat(), None);
        assert_eq!(e.final_repeat(due), Vec::new());
        // Not resumed outside active mode, or when the last command was the base.
        p.mode = Some(Mode::Observe);
        assert!(
            !Engine::new(with_heat_pump(), p.clone(), start)
                .guard
                .is_shed(&hp)
        );
        p.mode = Some(Mode::Active);
        p.devices.get_mut(&hp).unwrap().last_write = Some((c(24.0), ts(T0)));
        assert!(!Engine::new(with_heat_pump(), p, start).guard.is_shed(&hp));
    }

    #[test]
    fn entering_active_forgets_a_heat_pumps_would_sends() {
        let hp = id("heat_pump");
        let mut e = Engine::new(with_heat_pump(), PersistedState::default(), ts(T0));
        let h = e.devices.get_mut(&hp).and_then(Device::as_heater_mut);
        h.unwrap().last_would_write = Some((c(20.0), ts(T0)));
        e.handle(Input::SetMode {
            at: ts(T0),
            mode: Mode::Active,
        });
        assert_eq!(e.devices[&hp].as_heater().unwrap().last_would_write, None);
    }

    #[test]
    fn first_start_is_observe_and_debug_is_compact() {
        let e = engine(PersistedState::default());
        assert_eq!(e.mode(), Mode::Observe);
        let dbg = format!("{e:?}");
        assert!(
            dbg.starts_with("Engine { mode: Observe, devices: 2"),
            "{dbg}"
        );
    }

    #[test]
    fn a_restart_with_the_tier_already_lost_reports_nothing_new() {
        // 8 + 7 kWh on two days: the 5 kW target is lost, and the only band above it is the
        // open-ended one (from 5 kW), held under twice its lower bound.
        let mut p = PersistedState::default();
        for (at, kwh) in [("2026-11-10T17:00:00Z", 8.0), ("2026-11-11T17:00:00Z", 7.0)] {
            let e = HourEnergy {
                hour: HourStart::containing(ts(at)),
                kwh: Kwh::new(kwh),
                quality: Quality::Measured,
            };
            p.hours.insert(e.hour, e);
        }
        let mut e = engine(p);
        let out = e.handle(Input::Tick { at: ts(T0) });
        assert!(
            !out.iter().any(|o| matches!(
                o,
                Output::PersistEvent(Event {
                    kind: EventKind::TierLost { .. },
                    ..
                })
            )),
            "{out:?}"
        );
        assert!(
            out.iter().any(
                |o| matches!(o, Output::PublishStatus(s) if s.limit.allowed == Kwh::new(10.0))
            )
        );
    }

    #[test]
    fn persisted_state_applies_every_persist_output() {
        let mut p = PersistedState::default();
        let hour = HourStart::containing(ts(T0));
        let o = Override {
            value: c(25.0),
            until: ts("2026-11-15T19:00:00Z"),
        };
        let e = HourEnergy {
            hour,
            kwh: Kwh::new(4.0),
            quality: Quality::Measured,
        };
        for out in [
            Output::PersistHour(e),
            Output::PersistSetpointWrite {
                device: id("bathroom"),
                value: c(22.5),
                at: ts(T0),
            },
            Output::PersistBase {
                device: id("bathroom"),
                value: c(26.5),
            },
            Output::PersistOverride {
                device: id("bathroom"),
                manual: Some(o),
            },
            Output::PersistHeatingPower {
                device: id("bathroom"),
                heating_kw: Kw::new(1.4),
            },
            Output::PersistMode(Mode::Active),
            Output::PersistShedAllowed {
                device: id("bathroom"),
                allowed: false,
            },
            // Not persisted state:
            Output::WriteSetpoint {
                device: id("bathroom"),
                value: c(1.0),
                reasons: vec![],
            },
            Output::WouldWriteSetpoint {
                device: id("bathroom"),
                value: c(1.0),
                reasons: vec![],
            },
            Output::PersistDeviceHour {
                device: id("bathroom"),
                hour,
                kwh: Kwh::new(1.0),
            },
            Output::PersistEvent(Event {
                at: ts(T0),
                mode: Mode::Active,
                kind: EventKind::OverrideExpired {
                    device: id("bathroom"),
                },
            }),
        ] {
            p.apply(&out);
        }
        assert_eq!(p.mode, Some(Mode::Active));
        assert_eq!(p.hours[&hour], e);
        assert_eq!(
            p.devices[&id("bathroom")],
            PersistedDevice {
                base: Some(c(26.5)),
                remote_base: None,
                last_write: Some((c(22.5), ts(T0))),
                heating_kw: Some(Kw::new(1.4)),
                shed_allowed: Some(false),
                manual: Some(o),
                charger_write: None,
            }
        );
        // Status outputs are ignored too.
        let mut e = engine(PersistedState::default());
        let tick = e.handle(Input::Tick { at: ts(T0) });
        let before = p.clone();
        for out in &tick {
            p.apply(out);
        }
        assert_eq!(p, before);
    }

    #[test]
    fn zone_inputs_learn_and_persist() {
        let mut e = engine(PersistedState::default());
        let t = ts(T0);
        assert_eq!(
            e.handle(Input::HeaterPower {
                device: id("bathroom"),
                at: t,
                power: Kw::new(1.5),
            }),
            vec![Output::PersistHeatingPower {
                device: id("bathroom"),
                heating_kw: Kw::new(1.5),
            }]
        );
        assert_eq!(
            e.handle(Input::HeaterPower {
                device: id("bathroom"),
                at: t,
                power: Kw::new(0.01),
            }),
            Vec::<Output>::new()
        );
        let energy = |at: &str, total: f64| Input::HeaterEnergy {
            device: id("bathroom"),
            at: ts(at),
            total: Kwh::new(total),
        };
        assert_eq!(
            e.handle(energy("2026-11-15T17:00:30Z", 100.0)),
            Vec::<Output>::new()
        );
        assert_eq!(
            e.handle(energy("2026-11-15T18:00:30Z", 101.5)),
            vec![Output::PersistDeviceHour {
                device: id("bathroom"),
                hour: HourStart::containing(t),
                kwh: Kwh::new(1.5),
            }]
        );
        assert_eq!(
            e.handle(Input::SetShedAllowed {
                device: id("hallway"),
                allowed: false,
            }),
            vec![Output::PersistShedAllowed {
                device: id("hallway"),
                allowed: false,
            }]
        );
    }

    #[test]
    fn inputs_for_unknown_zones_are_ignored() {
        let mut e = engine(PersistedState::default());
        let t = ts(T0);
        let ghost = id("ghost");
        for input in [
            Input::HeaterSetpoint {
                device: ghost.clone(),
                at: t,
                value: c(20.0),
            },
            Input::HeaterPower {
                device: ghost.clone(),
                at: t,
                power: Kw::new(1.0),
            },
            Input::HeaterEnergy {
                device: ghost.clone(),
                at: t,
                total: Kwh::new(1.0),
            },
            Input::SetShedAllowed {
                device: ghost.clone(),
                allowed: true,
            },
            Input::MonitorPower {
                device: ghost.clone(),
                at: t,
                power: Kw::new(1.0),
            },
            Input::MonitorEnergy {
                device: ghost,
                at: t,
                total: Kwh::new(1.0),
            },
            // A floor is no monitor.
            Input::MonitorPower {
                device: id("bathroom"),
                at: t,
                power: Kw::new(1.0),
            },
        ] {
            assert_eq!(e.handle(input), Vec::<Output>::new());
        }
    }

    #[test]
    fn setting_the_same_mode_does_nothing() {
        let mut e = engine(PersistedState::default());
        assert_eq!(
            e.handle(Input::SetMode {
                at: ts(T0),
                mode: Mode::Observe,
            }),
            Vec::<Output>::new()
        );
    }

    #[test]
    fn entering_active_forgets_observe_mode_simulation() {
        let mut state = PersistedState::default();
        state.devices.insert(
            id("bathroom"),
            PersistedDevice {
                base: Some(c(26.5)),
                ..PersistedDevice::default()
            },
        );
        let mut e = engine(state);
        let t = ts(T0);
        e.handle(Input::HeaterSetpoint {
            device: id("bathroom"),
            at: t,
            value: c(20.0),
        });
        // Observe: base is now 20 (a user change), would-write tracking is per zone.
        e.heater_mut(&id("bathroom")).unwrap().last_would_write = Some((c(18.0), t));
        e.handle(Input::SetMode {
            at: t,
            mode: Mode::Active,
        });
        assert_eq!(
            e.heater_mut(&id("bathroom")).unwrap().last_would_write,
            None
        );
    }

    #[test]
    fn expired_overrides_are_cleared_on_tick() {
        let mut state = PersistedState::default();
        state.devices.insert(
            id("bathroom"),
            PersistedDevice {
                base: Some(c(25.0)),
                manual: Some(Override {
                    value: c(25.0),
                    until: ts(T0) - SignedDuration::from_mins(1),
                }),
                ..PersistedDevice::default()
            },
        );
        let mut e = engine(state);
        let out = e.handle(Input::Tick { at: ts(T0) });
        assert!(out.contains(&Output::PersistOverride {
            device: id("bathroom"),
            manual: None,
        }));
        assert!(out.iter().any(|o| matches!(
            o,
            Output::PersistEvent(Event { kind: EventKind::OverrideExpired { device }, .. }) if *device == id("bathroom")
        )));
    }

    #[test]
    fn zones_without_a_base_are_left_alone() {
        let mut e = engine(PersistedState::default());
        let out = e.handle(Input::Tick { at: ts(T0) });
        assert!(out.iter().any(|o| matches!(
            o,
            Output::PublishStatus(s)
                if s.heaters().all(|(_, z)| z.decision.is_none() && z.reasons.is_empty())
        )));
        assert!(
            !out.iter()
                .any(|o| matches!(o, Output::WouldWriteSetpoint { .. }))
        );
    }

    #[test]
    fn startup_only_resumes_sheds_in_active_mode() {
        let shed_zone = PersistedDevice {
            base: Some(c(26.5)),
            last_write: Some((c(22.5), ts(T0))),
            ..PersistedDevice::default()
        };
        let at_base = PersistedDevice {
            base: Some(c(22.0)),
            last_write: Some((c(22.0), ts(T0))),
            ..PersistedDevice::default()
        };
        let state = |mode| PersistedState {
            mode: Some(mode),
            devices: [
                (id("bathroom"), shed_zone.clone()),
                (id("hallway"), at_base.clone()),
            ]
            .into_iter()
            .collect(),
            ..PersistedState::default()
        };
        let active = engine(state(Mode::Active));
        assert_eq!(active.guard.shed.len(), 1);
        assert_eq!(active.guard.shed[0].device, id("bathroom"));
        assert_eq!(active.guard.shed[0].since, ts(T0));
        let mut observe = engine(state(Mode::Observe));
        assert_eq!(observe.guard.shed, Vec::<Shed>::new());
        assert!(
            observe.shutdown(ts(T0)).is_empty(),
            "nothing was written in observe"
        );

        // Shutting down in Active restores the shed zone and keeps the mode.
        let mut active = engine(state(Mode::Active));
        let out = active.shutdown(ts(T0));
        assert!(out.contains(&Output::WriteSetpoint {
            device: id("bathroom"),
            value: c(26.5),
            reasons: vec![crate::policy::Reason {
                policy: crate::policy::PolicyName::UserSetpointBase,
                detail: "user setpoint 26.5 °C".to_owned(),
            }],
        }));
        assert!(!out.iter().any(|o| matches!(o, Output::PersistMode(_))));
        assert_eq!(active.mode(), Mode::Active);
        assert_eq!(active.guard.shed, Vec::<Shed>::new());
    }

    /// Leaving Active right after a shed write, before the thermostat echoed it: its last
    /// report still shows the base, yet the restore must be written (there is no later tick
    /// to fix it).
    #[test]
    fn leaving_active_before_the_echo_still_restores() {
        let mut e = engine(PersistedState {
            mode: Some(Mode::Active),
            ..PersistedState::default()
        });
        let t0 = ts(T0) + SignedDuration::from_mins(30);
        e.handle(Input::HeaterSetpoint {
            device: id("bathroom"),
            at: t0,
            value: c(26.5),
        });
        e.handle(Input::HeaterPower {
            device: id("bathroom"),
            at: t0,
            power: Kw::new(1.5),
        });
        let is_write = |o: &Output, v: f64| matches!(o, Output::WriteSetpoint { device, value, .. } if *device == id("bathroom") && *value == c(v));
        let mut now = t0;
        while !e
            .handle(Input::Tick { at: now })
            .iter()
            .any(|o| is_write(o, 22.5))
        {
            assert!(now < t0 + SignedDuration::from_mins(5), "never shed");
            now += SignedDuration::from_secs(2);
            e.handle(Input::MeterPower {
                at: now,
                power: Kw::new(9.0),
            });
        }
        let out = e.handle(Input::SetMode {
            at: now + SignedDuration::from_secs(1),
            mode: Mode::Observe,
        });
        assert!(out.iter().any(|o| is_write(o, 26.5)), "{out:#?}");
    }

    #[test]
    fn charger_session_energy_is_recorded_per_hour() {
        use crate::charger::{ChargerState, tests::reading};
        let mut e = Engine::new(with_charger(), PersistedState::default(), ts(T0));
        let mut feed = |at: &str, session: f64| {
            let mut r = reading(at, ChargerState::Charging, 2.3);
            r.session_energy = Some(Kwh::new(session));
            e.handle(Input::Charger {
                device: id("car"),
                reading: r,
            })
        };
        assert_eq!(feed("2026-11-15T17:00:00Z", 1.0), Vec::new());
        assert_eq!(feed("2026-11-15T17:30:00Z", 2.0), Vec::new());
        assert_eq!(
            feed("2026-11-15T18:00:00Z", 3.0),
            [Output::PersistDeviceHour {
                device: id("car"),
                hour: HourStart::containing(ts("2026-11-15T17:00:00Z")),
                kwh: Kwh::new(2.0),
            }]
        );
    }

    #[test]
    fn a_chargers_availability_topic_makes_it_unavailable_at_once() {
        use crate::charger::{ChargerState, tests::reading};
        let mut e = Engine::new(with_charger(), PersistedState::default(), ts(T0));
        let r = reading("2026-11-15T17:00:00Z", ChargerState::Charging, 2.3);
        e.handle(Input::Charger {
            device: id("car"),
            reading: r,
        });
        let available = |e: &mut Engine| {
            let out = e.handle(Input::Tick {
                at: ts("2026-11-15T17:00:10Z"),
            });
            out.iter().any(
                |o| matches!(o, Output::PublishStatus(s) if s.chargers().next().unwrap().1.available),
            )
        };
        assert!(available(&mut e));
        let offline = |online| Input::ChargerAvailability {
            device: id("car"),
            online,
        };
        assert_eq!(e.handle(offline(false)), Vec::new());
        assert!(!available(&mut e));
        e.handle(offline(true));
        assert!(available(&mut e));
        // Not a charger: ignored.
        assert_eq!(
            e.handle(Input::ChargerAvailability {
                device: id("bathroom"),
                online: false,
            }),
            Vec::new()
        );
    }

    #[test]
    fn charger_readings_reach_the_status_only_when_a_charger_is_configured() {
        use crate::charger::{ChargerState, tests::reading};
        let r = reading("2026-11-15T17:00:00Z", ChargerState::Charging, 2.3);
        let input = || Input::Charger {
            device: id("car"),
            reading: r,
        };

        let mut without = engine(PersistedState::default());
        assert_eq!(without.handle(input()), Vec::new());
        let out = without.handle(Input::Tick { at: ts(T0) });
        assert!(
            out.iter()
                .any(|o| matches!(o, Output::PublishStatus(s) if s.chargers().next().is_none()))
        );

        let mut with = Engine::new(with_charger(), PersistedState::default(), ts(T0));
        assert_eq!(with.handle(input()), Vec::new());
        let out = with.handle(Input::Tick {
            at: ts("2026-11-15T17:00:10Z"),
        });
        let expected = |status: &Status| {
            let (d, c) = status.chargers().next().unwrap();
            assert!(c.available && c.reading == Some(r));
            assert_eq!(
                d.load,
                Some(Load {
                    power: Kw::new(2.3),
                    estimated: false
                })
            );
            assert_eq!(status.devices.len(), 3, "in configuration order");
            assert_eq!(status.devices[2].id, id("car"));
            status.heaters().count() == 2
        };
        assert!(
            out.iter()
                .any(|o| matches!(o, Output::PublishStatus(s) if expected(s)))
        );
        // A stale reading has no load.
        let out = with.handle(Input::Tick {
            at: ts("2026-11-15T17:10:00Z"),
        });
        assert!(out.iter().any(|o| matches!(
            o,
            Output::PublishStatus(s) if s.chargers().all(|(d, _)| d.load.is_none())
        )));
    }

    #[test]
    fn shed_permission_is_kept_and_persisted_for_every_kind() {
        let mut without = engine(PersistedState::default());
        assert_eq!(
            without.handle(Input::SetShedAllowed {
                device: id("car"),
                allowed: false,
            }),
            Vec::new()
        );

        let mut p = PersistedState::default();
        p.apply(&Output::PersistShedAllowed {
            device: id("car"),
            allowed: true,
        });
        let mut e = Engine::new(with_charger(), p, ts(T0));
        let out = e.handle(Input::SetShedAllowed {
            device: id("car"),
            allowed: false,
        });
        assert_eq!(
            out,
            vec![Output::PersistShedAllowed {
                device: id("car"),
                allowed: false,
            }]
        );
        let mut p = PersistedState::default();
        p.apply(&out[0]);
        assert_eq!(p.devices[&id("car")].shed_allowed, Some(false));
        let tick = e.handle(Input::Tick { at: ts(T0) });
        assert!(tick.iter().any(|o| matches!(
            o,
            Output::PublishStatus(s) if s.chargers().all(|(_, c)| !c.shed_allowed)
                && s.devices.iter().all(|d| d.shed_state().is_some())
        )));
        // Switching to active forgets what observe mode would have written.
        assert_eq!(
            e.handle(Input::SetMode {
                at: ts(T0),
                mode: Mode::Active
            })
            .len(),
            2
        );
    }

    #[test]
    fn a_floor_without_power_reports_has_an_estimated_load() {
        let mut e = engine(PersistedState::default());
        let out = e.handle(Input::Tick { at: ts(T0) });
        assert!(out.iter().any(|o| matches!(
            o,
            Output::PublishStatus(s) if s.devices[0].load == Some(Load { power: Kw::new(1.0), estimated: true })
        )));
    }

    #[test]
    fn charger_inputs_for_unknown_or_other_devices_are_ignored() {
        use crate::charger::{ChargerState, tests::reading};
        let mut e = Engine::new(with_charger(), PersistedState::default(), ts(T0));
        let r = reading("2026-11-15T17:00:00Z", ChargerState::Charging, 2.3);
        for device in [id("bathroom"), id("ghost")] {
            assert_eq!(e.handle(Input::Charger { device, reading: r }), Vec::new());
        }
        assert_eq!(
            e.handle(Input::HeaterSetpoint {
                device: id("car"),
                at: ts(T0),
                value: c(20.0),
            }),
            Vec::new()
        );
    }

    #[test]
    fn monitors_are_read_and_never_shed() {
        let mut c = cfg();
        c.devices
            .push(DeviceConfig::Monitor(crate::device::tests::monitor(
                "heat_pump",
            )));
        let mut e = Engine::new(c, PersistedState::default(), ts(T0));
        let heat_pump = id("heat_pump");
        assert_eq!(
            e.handle(Input::MonitorPower {
                device: heat_pump.clone(),
                at: ts(T0),
                power: Kw::new(0.9),
            }),
            Vec::new()
        );
        assert_eq!(
            e.handle(Input::MonitorEnergy {
                device: heat_pump.clone(),
                at: ts("2026-11-15T17:00:30Z"),
                total: Kwh::new(10.0),
            }),
            Vec::new()
        );
        assert_eq!(
            e.handle(Input::MonitorEnergy {
                device: heat_pump.clone(),
                at: ts("2026-11-15T18:00:30Z"),
                total: Kwh::new(10.5),
            }),
            vec![Output::PersistDeviceHour {
                device: heat_pump.clone(),
                hour: HourStart::containing(ts(T0)),
                kwh: Kwh::new(10.5) - Kwh::new(10.0),
            }]
        );
        assert_eq!(
            e.handle(Input::SetShedAllowed {
                device: heat_pump,
                allowed: false,
            }),
            Vec::new(),
            "nothing to shed"
        );
        e.handle(Input::SetMode {
            at: ts(T0),
            mode: Mode::Active,
        });
        let out = e.handle(Input::Tick { at: ts(T0) });
        assert!(out.iter().any(|o| matches!(
            o,
            Output::PublishStatus(s) if s.devices[2].load == Some(Load { power: Kw::new(0.9), estimated: false })
                && s.devices[2].priority.is_none()
                && s.devices[2].shed_state().is_none()
        )));
    }
}
