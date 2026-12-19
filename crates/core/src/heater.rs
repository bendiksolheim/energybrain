//! Heaters (the `heater` kind): anything whose heating setpoint we write, from a floor-heating
//! thermostat to an air-to-air heat pump. Configuration plus what we have learned.
//!
//! A heater differs from another only in what it lets us see, and each difference has one
//! answer here:
//!
//! - **Read back or write-only ([`Link`]).** A thermostat that reports its setpoint learns its
//!   base from reports that aren't echoes of our writes, and a write it hasn't echoed is
//!   retried after `min_interval`. A write-only unit (an IR blaster confirms nothing) starts
//!   from the configured `base_setpoint` until a command from its own remote is seen; every
//!   command is sent once more after `repeat_after`, and while shed the held setpoint is sent
//!   again every `resend_interval`. Nothing is resent in normal state, so a change made with
//!   the remote and not seen is only overwritten by the next shed or restore. A remote
//!   switching the unit off or out of heating leaves the base unknown: the unit is then never
//!   written and never shed.
//! - **Metered or not.** With a `power` reading, only a heater drawing power is shed, its
//!   heating power is learned, and a held heater still drawing is credited its whole saving.
//!   Without one, `nominal_kw` is assumed while the base is known, and a shed is credited for
//!   `settle` (all of it in observe mode, where nothing changed), after which the meter shows
//!   what really happened.
//! - **Leaving `Active`** restores the heater as the last act of `Active`; a write-only
//!   unit's restore is then sent once more, the only command sent outside `Active`.

use jiff::{SignedDuration, Timestamp};

use crate::actuator::{self, Actuation};
use crate::energy::HourlyCounter;
use crate::guard::{GuardEvent, ReleaseReason};
use crate::ids::{DeviceId, GroupId};
use crate::ladder::{Down, Hold, Moment, Shed, Step, Up};
use crate::mode::Mode;
use crate::time::HourStart;
use crate::units::{Celsius, CelsiusDelta, Kw, Kwh};

/// Static configuration of one heater.
#[derive(Debug, Clone, PartialEq)]
pub struct HeaterConfig {
    /// Identifier, used in topics and storage.
    pub id: DeviceId,
    /// Human-readable name.
    pub name: String,
    /// Shed order: **lower numbers shed first** and are restored last.
    pub priority: u8,
    /// The fairness group it shares the shedding with, if any: the group takes one place in
    /// the shed order, and within it shed debt decides.
    pub fair_group: Option<GroupId>,
    /// How far below its base the heater is set while shed.
    pub shed_delta: CelsiusDelta,
    /// Lowest setpoint a shed writes (the lowest the unit accepts), if any.
    pub min_setpoint: Option<Celsius>,
    /// Whether the guard may shed this heater (default; HomeKit can override at runtime).
    pub shed_allowed: bool,
    /// Load estimate before anything has been measured or learned; without a power reading,
    /// what it is assumed to draw while heating and to save when shed.
    pub nominal_kw: Kw,
    /// Stays shed at least this long (unless it stops being sheddable).
    pub min_shed_duration: SignedDuration,
    /// How long a fresh shed is credited before the meter is trusted to show it.
    pub settle: SignedDuration,
    /// Whether it reports its power.
    pub metered: bool,
    /// Whether its setpoint can be read back.
    pub access: Access,
    /// Tuning.
    pub settings: HeaterSettings,
}

/// How a heater's setpoint is reached.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Access {
    /// It reports its setpoint, so writes are confirmed by an echo.
    ReadBack(ReadBackSettings),
    /// Commands only; nothing confirms them.
    WriteOnly(WriteOnlySettings),
}

/// Tuning of a heater that reports its setpoint.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReadBackSettings {
    /// Minimum time between non-restore writes, and how long a write waits for its echo.
    pub min_interval: SignedDuration,
}

impl Default for ReadBackSettings {
    fn default() -> Self {
        Self {
            min_interval: SignedDuration::from_secs(60),
        }
    }
}

/// Configuration of a write-only heater.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WriteOnlySettings {
    /// The normal heating setpoint, until the remote is seen setting another.
    pub base_setpoint: Celsius,
    /// Every command is sent once more after this long.
    pub repeat_after: SignedDuration,
    /// While shed, the held setpoint is sent again this often.
    pub resend_interval: SignedDuration,
}

/// A heater's tuning (each heater has its own).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeaterSettings {
    /// A report within this distance of our last write is an echo of it, and a setpoint
    /// raised less than this above the shed cap is no override.
    pub echo_tolerance: CelsiusDelta,
    /// How long an override keeps a heater out of shedding.
    pub override_duration: SignedDuration,
    /// Power above this counts as "heating".
    pub heating_threshold: Kw,
    /// Weight of a new power report in the learned heating power (0–1).
    pub learn_rate: f64,
    /// Setpoint differences up to this are not worth a write.
    pub deadband: CelsiusDelta,
}

impl Default for HeaterSettings {
    fn default() -> Self {
        Self {
            echo_tolerance: CelsiusDelta::new(0.25),
            override_duration: SignedDuration::from_hours(2),
            heating_threshold: Kw::new(0.05),
            learn_rate: 0.2,
            deadband: CelsiusDelta::new(0.25),
        }
    }
}

/// A user override: the heater is kept at `value` and not shed until `until`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct Override {
    /// The user's setpoint.
    pub value: Celsius,
    /// When the override ends.
    pub until: Timestamp,
}

/// How a reported setpoint was interpreted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SetpointReport {
    /// It matches our last write.
    Echo,
    /// The user changed the setpoint; it is the new base.
    NewBase(Celsius),
    /// The user raised the setpoint above the shed cap: new base and an override.
    Override(Override),
}

/// What a write-only heater's remote set: heating at a setpoint, or anything else (off,
/// cooling, …).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HeatingState {
    /// On and heating towards the setpoint.
    Heating(Celsius),
    /// Off, or in a mode other than heating.
    NotHeating,
}

impl HeatingState {
    /// The heating setpoint, if heating.
    pub fn setpoint(self) -> Option<Celsius> {
        match self {
            Self::Heating(v) => Some(v),
            Self::NotHeating => None,
        }
    }
}

/// What a command seen from a write-only heater's remote meant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RemoteReport {
    /// The new base.
    NewBase(HeatingState),
    /// Raised above the shed cap while shed: the new base and an override.
    Override(Override),
}

/// What we know of the heater's setpoint, by how it is reached.
#[derive(Debug, Clone, PartialEq)]
pub enum Link {
    /// It reports its setpoint.
    ReadBack(ReadBack),
    /// It only takes commands.
    WriteOnly(WriteOnly),
}

/// A heater that reports its setpoint.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadBack {
    /// Its configuration.
    pub settings: ReadBackSettings,
    /// The last reported setpoint.
    pub reported: Option<Celsius>,
    /// Our last real write (persisted).
    pub last_write: Option<(Celsius, Timestamp)>,
    /// No setpoint report has arrived since `last_write` (not persisted).
    pub awaiting_echo: bool,
}

/// A heater that only takes commands.
#[derive(Debug, Clone, PartialEq)]
pub struct WriteOnly {
    /// Its configuration.
    pub settings: WriteOnlySettings,
    /// Our last command (persisted as its value and first send time).
    pub sent: Option<Sent>,
}

/// Our last command to a write-only heater.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sent {
    /// The setpoint.
    pub value: Celsius,
    /// When it was first sent.
    pub at: Timestamp,
    /// When it was last sent (a repeat or a resend).
    pub last: Timestamp,
    /// Whether its one repeat has gone out.
    pub repeated: bool,
}

/// A heater and everything known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct Heater {
    /// Static configuration.
    pub config: HeaterConfig,
    /// The heating setpoint the user wants (persisted): learned from reports, or the
    /// configured `base_setpoint` until the remote is seen. `None` while unknown, or while a
    /// remote has the unit off or in another mode.
    pub base: Option<Celsius>,
    /// What we know of its setpoint.
    pub link: Link,
    /// Our last "would write" in observe mode, standing in for the heater's state.
    pub last_would_write: Option<(Celsius, Timestamp)>,
    /// Last power report.
    pub power: Option<(Kw, Timestamp)>,
    /// Learned power while heating (persisted).
    pub heating_kw: Option<Kw>,
    /// Runtime shed permission from HomeKit (persisted); wins over the config default.
    pub shed_allowed_override: Option<bool>,
    /// Active or expired override (persisted).
    pub manual: Option<Override>,
    /// The heater's kWh counter at the first report of an hour.
    energy: HourlyCounter,
}

impl Heater {
    /// A heater with nothing learned yet: a write-only one at its configured base.
    pub fn new(config: HeaterConfig) -> Self {
        let (base, link) = match config.access {
            Access::ReadBack(settings) => (
                None,
                Link::ReadBack(ReadBack {
                    settings,
                    reported: None,
                    last_write: None,
                    awaiting_echo: false,
                }),
            ),
            Access::WriteOnly(settings) => (
                Some(settings.base_setpoint),
                Link::WriteOnly(WriteOnly {
                    settings,
                    sent: None,
                }),
            ),
        };
        Self {
            config,
            base,
            link,
            last_would_write: None,
            power: None,
            heating_kw: None,
            shed_allowed_override: None,
            manual: None,
            energy: HourlyCounter::default(),
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        &self.config.id
    }

    /// Its link, if it reports its setpoint.
    pub fn read_back(&self) -> Option<&ReadBack> {
        match &self.link {
            Link::ReadBack(r) => Some(r),
            Link::WriteOnly(_) => None,
        }
    }

    /// Its link, if it reports its setpoint.
    pub fn read_back_mut(&mut self) -> Option<&mut ReadBack> {
        match &mut self.link {
            Link::ReadBack(r) => Some(r),
            Link::WriteOnly(_) => None,
        }
    }

    /// Its link, if it only takes commands.
    pub fn write_only(&self) -> Option<&WriteOnly> {
        match &self.link {
            Link::ReadBack(_) => None,
            Link::WriteOnly(w) => Some(w),
        }
    }

    /// Its link, if it only takes commands.
    pub fn write_only_mut(&mut self) -> Option<&mut WriteOnly> {
        match &mut self.link {
            Link::ReadBack(_) => None,
            Link::WriteOnly(w) => Some(w),
        }
    }

    /// Whether shedding is currently permitted for this heater.
    pub fn shed_allowed(&self) -> bool {
        self.shed_allowed_override
            .unwrap_or(self.config.shed_allowed)
    }

    /// The override in force at `now`, if any.
    pub fn active_override(&self, now: Timestamp) -> Option<Override> {
        self.manual.filter(|o| o.until > now)
    }

    /// Whether the guard may shed this heater at `now`: permitted, base known, no override.
    pub fn sheddable(&self, now: Timestamp) -> bool {
        self.shed_allowed() && self.base.is_some() && self.active_override(now).is_none()
    }

    /// The setpoint while shed, if the base is known: `shed_delta` below the base, but not
    /// below `min_setpoint`, and never above the base.
    pub fn shed_cap(&self) -> Option<Celsius> {
        self.base.map(|b| {
            let lowered = b - self.config.shed_delta;
            self.config
                .min_setpoint
                .map_or(lowered, |min| lowered.max(min).min(b))
        })
    }

    /// Best current estimate of the heater's load. Metered: the last power report, else the
    /// learned heating power, else `nominal_kw`. Not metered: `nominal_kw` while the base is
    /// known.
    pub fn load(&self) -> Option<Kw> {
        if self.config.metered {
            Some(
                self.power
                    .map(|(p, _)| p)
                    .or(self.heating_kw)
                    .unwrap_or(self.config.nominal_kw),
            )
        } else {
            self.base.map(|_| self.config.nominal_kw)
        }
    }

    /// Whether the last power report shows the heater heating.
    pub fn is_drawing(&self) -> bool {
        self.power
            .is_some_and(|(p, _)| p > self.config.settings.heating_threshold)
    }

    /// Our last write: a read-back heater's last write, a write-only one's last command.
    pub fn last_write(&self) -> Option<(Celsius, Timestamp)> {
        match &self.link {
            Link::ReadBack(r) => r.last_write,
            Link::WriteOnly(w) => w.sent.map(|s| (s.value, s.at)),
        }
    }

    /// Interprets a setpoint report. `cap` is the shed cap if the heater is currently shed.
    /// `None` for a write-only heater, which has no reports.
    pub fn on_setpoint(
        &mut self,
        at: Timestamp,
        value: Celsius,
        cap: Option<Celsius>,
    ) -> Option<SetpointReport> {
        let settings = self.config.settings;
        let tol = settings.echo_tolerance;
        let link = self.read_back_mut()?;
        link.reported = Some(value);
        link.awaiting_echo = false;
        if link
            .last_write
            .is_some_and(|(w, _)| (value - w).abs() <= tol)
        {
            return Some(SetpointReport::Echo);
        }
        self.base = Some(value);
        self.last_would_write = None;
        Some(match cap {
            Some(c) if value > c + tol => {
                let o = Override {
                    value,
                    until: at + settings.override_duration,
                };
                self.manual = Some(o);
                SetpointReport::Override(o)
            }
            _ => SetpointReport::NewBase(value),
        })
    }

    /// A command from a write-only heater's remote was seen. `cap` is the shed cap if the unit
    /// is shed. The unit is now at that state, so a pending repeat of ours is dropped. `None`
    /// for a heater that reports its setpoint.
    pub fn on_remote(
        &mut self,
        at: Timestamp,
        state: HeatingState,
        cap: Option<Celsius>,
    ) -> Option<RemoteReport> {
        let settings = self.config.settings;
        self.write_only_mut()?.sent = None;
        self.base = state.setpoint();
        self.last_would_write = None;
        Some(match (state, cap) {
            (HeatingState::Heating(value), Some(c)) if value > c + settings.echo_tolerance => {
                let o = Override {
                    value,
                    until: at + settings.override_duration,
                };
                self.manual = Some(o);
                RemoteReport::Override(o)
            }
            _ => RemoteReport::NewBase(state),
        })
    }

    /// Records a power report. Returns the updated learned heating power if it changed.
    pub fn on_power(&mut self, at: Timestamp, power: Kw) -> Option<Kw> {
        let settings = self.config.settings;
        self.power = Some((power, at));
        if power <= settings.heating_threshold {
            return None;
        }
        let learned = self.heating_kw.map_or(power, |old| {
            old * (1.0 - settings.learn_rate) + power * settings.learn_rate
        });
        self.heating_kw = Some(learned);
        Some(learned)
    }

    /// Records the heater's kWh counter. When the first report of a new hour arrives right
    /// after the previous hour, returns that previous hour's energy.
    pub fn on_energy(&mut self, at: Timestamp, total: Kwh) -> Option<(HourStart, Kwh)> {
        self.energy.record(at, total)
    }

    /// What to write towards `target` (the decided setpoint, `None` to leave the heater
    /// alone) at `now`. `shed` marks a held heater: a write back towards the base is a
    /// restore, which is never rate-limited, and a held write-only unit is resent every
    /// `resend_interval`.
    ///
    /// A read-back heater goes through [`actuator::actuate`]. A write-only unit is assumed to
    /// be at our last command, or else at its base; outside `Active` the only command is the
    /// pending repeat of one sent in `Active` (the restore made as `Active`'s last act).
    /// Observe mode reports would-writes.
    pub fn actuate(
        &mut self,
        mode: Mode,
        target: Option<Celsius>,
        shed: bool,
        now: Timestamp,
    ) -> Actuation {
        let deadband = self.config.settings.deadband;
        let differs = |a: Celsius, b: Celsius| (a - b).abs() > deadband;
        let act = match &mut self.link {
            Link::ReadBack(link) => {
                let would = self.last_would_write;
                let act = target.map_or(Actuation::None, |t| {
                    actuator::actuate(mode, link, deadband, would, t, now, !shed)
                });
                if let Actuation::Write(value) = act {
                    link.last_write = Some((value, now));
                    link.awaiting_echo = true;
                }
                act
            }
            Link::WriteOnly(link) => {
                let settings = link.settings;
                if let Some(s) = link.sent.as_mut()
                    && !s.repeated
                    && now.duration_since(s.last) >= settings.repeat_after
                    && (mode != Mode::Active || target.is_none_or(|t| !differs(t, s.value)))
                {
                    s.repeated = true;
                    s.last = now;
                    return Actuation::Repeat(s.value);
                }
                let Some(target) = target else {
                    return Actuation::None;
                };
                let assumed = link.sent.map(|s| s.value).or(self.base).unwrap_or(target);
                match mode {
                    Mode::Active if differs(assumed, target) => {
                        link.sent = Some(Sent {
                            value: target,
                            at: now,
                            last: now,
                            repeated: false,
                        });
                        Actuation::Write(target)
                    }
                    Mode::Active => match link.sent.as_mut() {
                        Some(s)
                            if shed && now.duration_since(s.last) >= settings.resend_interval =>
                        {
                            s.last = now;
                            Actuation::Repeat(s.value)
                        }
                        Some(_) | None => Actuation::None,
                    },
                    Mode::Observe => {
                        let current = self.last_would_write.map_or(assumed, |(v, _)| v);
                        if differs(current, target) {
                            Actuation::WouldWrite(target)
                        } else {
                            Actuation::None
                        }
                    }
                    Mode::Off => Actuation::None,
                }
            }
        };
        if let Actuation::WouldWrite(value) = act {
            self.last_would_write = Some((value, now));
        }
        act
    }

    /// When the pending repeat of a write-only heater's last command is due, if one is.
    pub fn pending_repeat(&self) -> Option<Timestamp> {
        let link = self.write_only()?;
        link.sent
            .filter(|s| !s.repeated)
            .map(|s| s.last + link.settings.repeat_after)
    }

    /// The pending repeat of a write-only heater's last command, due or not, marked sent at
    /// `at`: the last thing sent before the service stops.
    pub fn final_repeat(&mut self, at: Timestamp) -> Option<Celsius> {
        let s = self
            .write_only_mut()?
            .sent
            .as_mut()
            .filter(|s| !s.repeated)?;
        s.repeated = true;
        s.last = at;
        Some(s.value)
    }
}

/// The heater's ladder: one rung, its shed cap. See [`crate::ladder`].
impl Heater {
    /// A shed heater must be let go once it may no longer be shed (switched off in HomeKit,
    /// overridden by the user, no longer heating).
    pub(crate) fn drop_reason(&self, now: Timestamp) -> Option<ReleaseReason> {
        (!self.sheddable(now)).then_some(ReleaseReason::NotSheddable)
    }

    /// Whether a held heater still draws what the shed should save: a metered one by its
    /// power report; one without a reading whenever nothing is written (observe mode).
    fn still_drawing(&self, at: &Moment) -> bool {
        if self.config.metered {
            self.is_drawing()
        } else {
            !at.writes
        }
    }

    /// A heater still drawing is credited its whole saving since the shed; one that
    /// stopped (or is assumed to have) only for `settle`, while the meter's moving average
    /// catches up.
    pub(crate) fn credit(&self, shed: &Shed, load: Kw, at: &Moment) -> Kwh {
        if self.still_drawing(at) {
            load * at.from(shed.since)
        } else if at.now.duration_since(shed.since) < self.config.settle {
            load.for_one_hour() * at.remaining()
        } else {
            Kwh::ZERO
        }
    }

    /// A heater released while still drawing saved what the meter never saw.
    pub(crate) fn unseen(&self, shed: &Shed, load: Kw, at: &Moment) -> Kwh {
        if self.still_drawing(at) {
            load * at.since(shed.since)
        } else {
            Kwh::ZERO
        }
    }

    /// Only a heater that may be shed offers anything, and a metered one only while drawing:
    /// shedding an idle heater saves nothing. One without a reading offers `nominal_kw`.
    pub(crate) fn down(&self, held: bool, at: &Moment, excess: Kwh) -> Down {
        let offers = !held && self.sheddable(at.now) && (!self.config.metered || self.is_drawing());
        let Some(load) = self.load().filter(|_| offers) else {
            return Down::NOTHING;
        };
        let step = (excess > Kwh::ZERO).then(|| Step {
            hold: Hold::Setpoint { load },
            event: GuardEvent::Shed {
                device: self.id().clone(),
                load,
                projected: at.projected,
                limit: at.limit,
            },
        });
        Down {
            cover: load.for_one_hour() * at.remaining(),
            step,
        }
    }

    /// Back once it has been shed for `min_shed_duration` and its load fits in `room`.
    pub(crate) fn up(&self, shed: &Shed, load: Kw, at: &Moment, room: Kwh) -> Up {
        let comeback = load.for_one_hour() * at.remaining();
        if at.now.duration_since(shed.since) >= self.config.min_shed_duration && comeback < room {
            Up::Release
        } else {
            Up::Wait
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    /// A metered floor thermostat that reports its setpoint.
    pub(crate) fn config(id: &str, priority: u8) -> HeaterConfig {
        HeaterConfig {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority,
            shed_delta: CelsiusDelta::new(4.0),
            min_setpoint: None,
            shed_allowed: true,
            nominal_kw: Kw::new(1.0),
            min_shed_duration: SignedDuration::from_mins(5),
            settle: SignedDuration::from_secs(90),
            metered: true,
            access: Access::ReadBack(ReadBackSettings::default()),
            settings: HeaterSettings::default(),
            fair_group: None,
        }
    }

    /// A heat pump behind an IR blaster: write-only, no power reading, base 24 °C.
    pub(crate) fn write_only(id: &str, priority: u8) -> HeaterConfig {
        HeaterConfig {
            min_setpoint: Some(Celsius::new(18.0)),
            min_shed_duration: SignedDuration::from_mins(10),
            settle: SignedDuration::from_secs(120),
            metered: false,
            access: Access::WriteOnly(WriteOnlySettings {
                base_setpoint: Celsius::new(24.0),
                repeat_after: SignedDuration::from_secs(60),
                resend_interval: SignedDuration::from_mins(10),
            }),
            ..config(id, priority)
        }
    }

    fn c(v: f64) -> Celsius {
        Celsius::new(v)
    }

    const T0: &str = "2026-11-15T17:00:00Z";

    fn at(secs: i64) -> Timestamp {
        ts(T0) + SignedDuration::from_secs(secs)
    }

    fn moment(now: Timestamp, writes: bool) -> Moment {
        Moment {
            now,
            hour: HourStart::containing(ts(T0)),
            projected: Kwh::new(5.0),
            limit: Kwh::new(4.7),
            writes,
        }
    }

    fn read_back(z: &Heater) -> &ReadBack {
        z.read_back().unwrap()
    }

    #[test]
    fn links_match_the_access() {
        let mut z = Heater::new(config("bathroom", 1));
        let mut h = Heater::new(write_only("heat_pump", 7));
        assert!(z.read_back().is_some() && z.read_back_mut().is_some());
        assert!(z.write_only().is_none() && z.write_only_mut().is_none());
        assert!(h.write_only().is_some() && h.write_only_mut().is_some());
        assert!(h.read_back().is_none() && h.read_back_mut().is_none());
        assert_eq!((z.base, h.base), (None, Some(c(24.0))));
        assert_eq!(HeatingState::NotHeating.setpoint(), None);
    }

    #[test]
    fn first_report_is_the_base() {
        let mut z = Heater::new(config("bathroom", 1));
        assert_eq!(z.id().as_str(), "bathroom");
        assert_eq!(
            z.on_setpoint(ts(T0), c(26.5), None),
            Some(SetpointReport::NewBase(c(26.5)))
        );
        assert_eq!(z.base, Some(c(26.5)));
        assert_eq!(read_back(&z).reported, Some(c(26.5)));
        assert_eq!(z.shed_cap(), Some(c(22.5)));
    }

    #[test]
    fn echoes_never_change_the_base_however_late() {
        let mut z = Heater::new(config("bathroom", 1));
        z.base = Some(c(26.5));
        let link = z.read_back_mut().unwrap();
        link.last_write = Some((c(22.5), ts(T0)));
        link.awaiting_echo = true;
        // Hours later (e.g. after a restart) the shed value is still an echo.
        let late = ts("2026-11-15T23:00:00Z");
        assert_eq!(
            z.on_setpoint(late, c(22.6), None),
            Some(SetpointReport::Echo)
        );
        assert!(!read_back(&z).awaiting_echo);
        assert_eq!(z.base, Some(c(26.5)));
        assert_eq!(read_back(&z).reported, Some(c(22.6)));
        assert_eq!(z.last_write(), Some((c(22.5), ts(T0))));
    }

    #[test]
    fn raising_above_the_cap_while_shed_is_an_override() {
        let mut z = Heater::new(config("bathroom", 1));
        z.base = Some(c(26.5));
        z.read_back_mut().unwrap().last_write = Some((c(22.5), ts(T0)));
        z.last_would_write = Some((c(22.5), ts(T0)));
        let t = ts("2026-11-15T17:10:00Z");
        let o = Override {
            value: c(27.0),
            until: ts("2026-11-15T19:10:00Z"),
        };
        assert_eq!(
            z.on_setpoint(t, c(27.0), Some(c(22.5))),
            Some(SetpointReport::Override(o))
        );
        assert_eq!(z.base, Some(c(27.0)));
        assert_eq!(z.last_would_write, None);
        assert_eq!(z.active_override(t), Some(o));
        assert!(!z.sheddable(t));
        assert_eq!(z.drop_reason(t), Some(ReleaseReason::NotSheddable));
        // Once expired the heater is sheddable again and keeps the value as base.
        assert_eq!(z.active_override(o.until), None);
        assert!(z.sheddable(o.until));
        assert_eq!(z.base, Some(c(27.0)));
    }

    #[test]
    fn lowering_while_shed_just_moves_the_base() {
        let mut z = Heater::new(config("bathroom", 1));
        z.base = Some(c(26.5));
        z.read_back_mut().unwrap().last_write = Some((c(22.5), ts(T0)));
        let r = z.on_setpoint(ts("2026-11-15T17:10:00Z"), c(21.0), Some(c(22.5)));
        assert_eq!(r, Some(SetpointReport::NewBase(c(21.0))));
        assert_eq!(z.manual, None);
        assert_eq!(z.shed_cap(), Some(c(17.0)));
    }

    #[test]
    fn cap_stops_at_min_setpoint_and_never_raises() {
        let mut z = Heater::new(config("basement", 6));
        z.base = Some(c(7.0));
        assert_eq!(
            z.shed_cap(),
            Some(c(3.0)),
            "no min_setpoint: shed_delta below"
        );
        z.config.min_setpoint = Some(c(5.0));
        assert_eq!(z.shed_cap(), Some(c(5.0)));
        z.base = Some(c(4.0));
        assert_eq!(
            z.shed_cap(),
            Some(c(4.0)),
            "a base below the minimum is kept"
        );
        z.base = None;
        assert_eq!(z.shed_cap(), None);
    }

    #[test]
    fn shed_permission() {
        let t = ts(T0);
        let mut z = Heater::new(config("den", 4));
        assert!(!z.sheddable(t), "no base yet");
        z.base = Some(c(18.0));
        assert!(z.sheddable(t));
        z.shed_allowed_override = Some(false);
        assert!(!z.shed_allowed());
        assert!(!z.sheddable(t));
        z.config.shed_allowed = false;
        z.shed_allowed_override = Some(true);
        assert!(z.sheddable(t), "runtime switch wins over config");
    }

    #[test]
    fn a_metered_load_prefers_measurement_then_learning_then_nominal() {
        let mut z = Heater::new(config("bathroom", 1));
        assert_eq!(z.load(), Some(Kw::new(1.0)));
        z.heating_kw = Some(Kw::new(1.8));
        assert_eq!(z.load(), Some(Kw::new(1.8)));
        assert!(!z.is_drawing());
        z.on_power(ts(T0), Kw::new(0.01));
        assert_eq!(z.load(), Some(Kw::new(0.01)), "an idle heater adds nothing");
        assert!(!z.is_drawing());
    }

    #[test]
    fn an_unmetered_load_is_nominal_while_the_base_is_known() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        assert_eq!(h.load(), Some(Kw::new(1.0)));
        h.base = None;
        assert_eq!(h.load(), None);
    }

    #[test]
    fn learns_heating_power_while_heating() {
        let mut z = Heater::new(config("kitchen", 2));
        let t = ts(T0);
        assert_eq!(
            z.on_power(t, Kw::new(0.03)),
            None,
            "idle reports teach nothing"
        );
        assert_eq!(z.heating_kw, None);
        assert_eq!(z.on_power(t, Kw::new(0.5)), Some(Kw::new(0.5)));
        let learned = z.on_power(t, Kw::new(1.0)).unwrap();
        assert!((learned.value() - 0.6).abs() < 1e-12);
        assert!(z.is_drawing());
    }

    #[test]
    fn hourly_energy_from_the_heaters_counter() {
        let mut z = Heater::new(config("bathroom", 1));
        assert_eq!(
            z.on_energy(ts("2026-11-15T17:00:30Z"), Kwh::new(100.0)),
            None
        );
        assert_eq!(
            z.on_energy(ts("2026-11-15T17:30:00Z"), Kwh::new(100.6)),
            None
        );
        assert_eq!(
            z.on_energy(ts("2026-11-15T18:01:00Z"), Kwh::new(101.2)),
            Some((
                HourStart::containing(ts(T0)),
                Kwh::new(101.2) - Kwh::new(100.0)
            ))
        );
        // A report from an earlier hour is ignored.
        assert_eq!(
            z.on_energy(ts("2026-11-15T17:59:00Z"), Kwh::new(101.0)),
            None
        );
        // A gap of an hour or more, or a counter reset, gives nothing.
        assert_eq!(
            z.on_energy(ts("2026-11-15T20:00:00Z"), Kwh::new(103.0)),
            None
        );
        assert_eq!(z.on_energy(ts("2026-11-15T21:00:00Z"), Kwh::new(1.0)), None);
    }

    #[test]
    fn reports_go_only_to_the_link_that_has_them() {
        let mut z = Heater::new(config("bathroom", 1));
        let mut h = Heater::new(write_only("heat_pump", 7));
        assert_eq!(h.on_setpoint(at(0), c(22.0), None), None);
        assert_eq!(h.base, Some(c(24.0)));
        assert_eq!(
            z.on_remote(at(0), HeatingState::Heating(c(22.0)), None),
            None
        );
        assert_eq!(z.base, None);
    }

    #[test]
    fn the_remote_sets_the_base_and_drops_our_pending_repeat() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        h.write_only_mut().unwrap().sent = Some(Sent {
            value: c(24.0),
            at: at(0),
            last: at(0),
            repeated: false,
        });
        h.last_would_write = Some((c(20.0), at(0)));
        assert_eq!(h.last_write(), Some((c(24.0), at(0))));
        let r = h.on_remote(at(5), HeatingState::Heating(c(22.0)), None);
        assert_eq!(
            r,
            Some(RemoteReport::NewBase(HeatingState::Heating(c(22.0))))
        );
        assert_eq!(h.base, Some(c(22.0)));
        assert_eq!(h.write_only().unwrap().sent, None);
        assert_eq!((h.last_would_write, h.manual), (None, None));
        assert_eq!(h.pending_repeat(), None);
    }

    #[test]
    fn raising_it_from_the_remote_while_shed_is_an_override() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        let r = h.on_remote(at(0), HeatingState::Heating(c(25.0)), Some(c(20.0)));
        let o = Override {
            value: c(25.0),
            until: at(0) + SignedDuration::from_hours(2),
        };
        assert_eq!(r, Some(RemoteReport::Override(o)));
        assert_eq!(h.active_override(at(1)), Some(o));
        assert!(!h.sheddable(at(1)));
        assert!(h.sheddable(o.until));
        // At or below the cap it is only a new base.
        let r = h.on_remote(at(2), HeatingState::Heating(c(20.0)), Some(c(20.0)));
        assert_eq!(
            r,
            Some(RemoteReport::NewBase(HeatingState::Heating(c(20.0))))
        );
    }

    #[test]
    fn a_unit_switched_off_is_never_shed() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        let r = h.on_remote(at(0), HeatingState::NotHeating, Some(c(20.0)));
        assert_eq!(r, Some(RemoteReport::NewBase(HeatingState::NotHeating)));
        assert!(!h.sheddable(at(0)));
        assert_eq!((h.shed_cap(), h.load()), (None, None));
        assert_eq!(
            h.down(false, &moment(at(0), true), Kwh::new(1.0)),
            Down::NOTHING
        );
        assert_eq!(h.actuate(Mode::Active, None, false, at(0)), Actuation::None);
    }

    #[test]
    fn a_read_back_heater_writes_through_the_actuator() {
        let mut z = Heater::new(config("bathroom", 1));
        z.base = Some(c(22.0));
        z.read_back_mut().unwrap().reported = Some(c(22.0));
        assert_eq!(z.actuate(Mode::Active, None, true, at(0)), Actuation::None);
        assert_eq!(
            z.actuate(Mode::Active, Some(c(18.0)), true, at(0)),
            Actuation::Write(c(18.0))
        );
        assert_eq!(read_back(&z).last_write, Some((c(18.0), at(0))));
        assert!(read_back(&z).awaiting_echo);
        // Shed writes wait for `min_interval`; a restore doesn't.
        assert_eq!(
            z.actuate(Mode::Active, Some(c(17.0)), true, at(10)),
            Actuation::None
        );
        assert_eq!(
            z.actuate(Mode::Active, Some(c(22.0)), false, at(10)),
            Actuation::Write(c(22.0))
        );
        assert_eq!(
            z.actuate(Mode::Observe, Some(c(18.0)), true, at(20)),
            Actuation::WouldWrite(c(18.0))
        );
        assert_eq!(z.last_would_write, Some((c(18.0), at(20))));
        assert_eq!((z.pending_repeat(), z.final_repeat(at(30))), (None, None));
    }

    #[test]
    fn writes_repeat_once_and_resend_while_shed() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        let act = |h: &mut Heater, target: f64, shed: bool, secs: i64| {
            h.actuate(Mode::Active, Some(c(target)), shed, at(secs))
        };
        // At its base: nothing to send.
        assert_eq!(act(&mut h, 24.0, false, 0), Actuation::None);
        assert_eq!(act(&mut h, 20.0, true, 0), Actuation::Write(c(20.0)));
        assert_eq!(h.pending_repeat(), Some(at(60)));
        assert_eq!(act(&mut h, 20.0, true, 59), Actuation::None);
        assert_eq!(act(&mut h, 20.0, true, 60), Actuation::Repeat(c(20.0)));
        assert_eq!(h.pending_repeat(), None);
        assert_eq!(act(&mut h, 20.0, true, 659), Actuation::None);
        assert_eq!(act(&mut h, 20.0, true, 660), Actuation::Repeat(c(20.0)));
        assert_eq!(h.write_only().unwrap().sent.unwrap().at, at(0));
        // Restored: sent once, repeated once, then never again.
        assert_eq!(act(&mut h, 24.0, false, 700), Actuation::Write(c(24.0)));
        assert_eq!(act(&mut h, 24.0, false, 760), Actuation::Repeat(c(24.0)));
        assert_eq!(act(&mut h, 24.0, false, 5000), Actuation::None);
    }

    #[test]
    fn a_new_target_replaces_a_pending_repeat() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        assert_eq!(
            h.actuate(Mode::Active, Some(c(24.0)), false, at(90)),
            Actuation::Write(c(24.0))
        );
        assert_eq!(h.pending_repeat(), Some(at(150)));
    }

    #[test]
    fn outside_active_only_the_pending_repeat_is_sent() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        h.actuate(Mode::Active, Some(c(24.0)), false, at(60));
        // Observe: the restore's repeat goes out once; would-writes as usual otherwise.
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(24.0)), false, at(119)),
            Actuation::None
        );
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(20.0)), true, at(120)),
            Actuation::Repeat(c(24.0))
        );
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(20.0)), true, at(130)),
            Actuation::WouldWrite(c(20.0))
        );
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(20.0)), true, at(140)),
            Actuation::None
        );
        assert_eq!(h.last_would_write, Some((c(20.0), at(130))));
        // Off: the repeat, with or without a decision, and nothing else.
        let mut h = Heater::new(write_only("heat_pump", 7));
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        assert_eq!(h.actuate(Mode::Off, None, false, at(30)), Actuation::None);
        assert_eq!(
            h.actuate(Mode::Off, None, false, at(60)),
            Actuation::Repeat(c(20.0))
        );
        assert_eq!(
            h.actuate(Mode::Off, Some(c(24.0)), false, at(70)),
            Actuation::None
        );
    }

    #[test]
    fn the_final_repeat_goes_out_once() {
        let mut h = Heater::new(write_only("heat_pump", 7));
        assert_eq!(h.final_repeat(at(0)), None);
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        assert_eq!(h.final_repeat(at(5)), Some(c(20.0)));
        assert_eq!(h.write_only().unwrap().sent.unwrap().last, at(5));
        assert_eq!((h.final_repeat(at(6)), h.pending_repeat()), (None, None));
    }

    fn shed(z: &Heater, since: Timestamp) -> Shed {
        Shed {
            device: z.id().clone(),
            since,
            changed: since,
            hold: Hold::Setpoint { load: Kw::new(1.0) },
            reason: String::new(),
        }
    }

    #[test]
    fn a_metered_heater_is_credited_while_it_still_draws() {
        let mut z = Heater::new(config("bathroom", 1));
        let load = Kw::new(1.0);
        let shed = shed(&z, at(0));
        let half = at(1800);
        z.on_power(at(0), Kw::new(1.0));
        // Still drawing, even with writes: the whole saving, and unseen on release.
        assert!((z.credit(&shed, load, &moment(half, true)).value() - 1.0).abs() < 1e-9);
        assert!((z.unseen(&shed, load, &moment(half, true)).value() - 0.5).abs() < 1e-9);
        // Switched off: credited for `settle` only.
        z.on_power(at(1), Kw::ZERO);
        let m = moment(at(60), true);
        assert!((z.credit(&shed, load, &m).value() - (1.0 - 60.0 / 3600.0)).abs() < 1e-9);
        assert_eq!(z.credit(&shed, load, &moment(at(90), false)), Kwh::ZERO);
        assert_eq!(z.unseen(&shed, load, &moment(half, false)), Kwh::ZERO);
    }

    #[test]
    fn an_unmetered_heater_is_credited_for_settle_when_written() {
        let h = Heater::new(write_only("heat_pump", 7));
        let load = Kw::new(1.0);
        let shed = shed(&h, at(0));
        let half = at(1800);
        // Written: credited for `settle`, never unseen.
        let m = moment(at(60), true);
        assert!((h.credit(&shed, load, &m).value() - (1.0 - 60.0 / 3600.0)).abs() < 1e-9);
        assert_eq!(h.credit(&shed, load, &moment(at(120), true)), Kwh::ZERO);
        assert_eq!(h.unseen(&shed, load, &moment(half, true)), Kwh::ZERO);
        // Observe mode: the whole saving.
        assert!((h.credit(&shed, load, &moment(half, false)).value() - 1.0).abs() < 1e-9);
        assert!((h.unseen(&shed, load, &moment(half, false)).value() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn only_a_metered_heater_that_draws_offers_its_load() {
        let mut z = Heater::new(config("bathroom", 1));
        z.base = Some(c(22.0));
        let m = moment(at(1800), true);
        assert_eq!(z.down(false, &m, Kwh::new(0.1)), Down::NOTHING, "idle");
        z.on_power(at(0), Kw::new(2.0));
        let down = z.down(false, &m, Kwh::new(0.1));
        assert!((down.cover.value() - 1.0).abs() < 1e-9);
        assert_eq!(
            down.step.unwrap().hold,
            Hold::Setpoint { load: Kw::new(2.0) }
        );
        assert_eq!(z.down(true, &m, Kwh::new(0.1)), Down::NOTHING);
    }

    #[test]
    fn ladder_steps() {
        let h = Heater::new(write_only("heat_pump", 7));
        let m = moment(at(1800), true);
        let down = h.down(false, &m, Kwh::new(0.1));
        assert!((down.cover.value() - 0.5).abs() < 1e-9);
        assert_eq!(
            down.step.unwrap().hold,
            Hold::Setpoint { load: Kw::new(1.0) }
        );
        assert_eq!(h.down(false, &m, Kwh::ZERO).step, None);
        assert_eq!(h.down(true, &m, Kwh::new(0.1)), Down::NOTHING);

        let shed = shed(&h, at(1800));
        let load = Kw::new(1.0);
        let later = |secs| moment(at(secs), true);
        assert_eq!(h.up(&shed, load, &later(2399), Kwh::new(1.0)), Up::Wait);
        assert_eq!(h.up(&shed, load, &later(2400), Kwh::new(1.0)), Up::Release);
        assert_eq!(h.up(&shed, load, &later(2400), Kwh::new(0.1)), Up::Wait);
        assert_eq!(h.drop_reason(at(0)), None);
    }

    #[test]
    fn default_settings() {
        let s = HeaterSettings::default();
        assert_eq!(s.deadband, CelsiusDelta::new(0.25));
        assert_eq!(s.echo_tolerance, CelsiusDelta::new(0.25));
        assert_eq!(s.override_duration, SignedDuration::from_hours(2));
        assert_eq!(s.heating_threshold, Kw::new(0.05));
        assert_eq!(s.learn_rate, 0.2);
        assert_eq!(
            ReadBackSettings::default().min_interval,
            SignedDuration::from_secs(60)
        );
    }
}
