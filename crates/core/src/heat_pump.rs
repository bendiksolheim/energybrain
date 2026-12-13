//! Heat pumps (the `heat_pump` kind): an air-to-air unit whose setpoint we can write but not
//! read, and whose power we can't see.
//!
//! - **The base** is the configured `setpoint` until a command from the unit's own remote is
//!   seen; that becomes the base, as a floor's own setpoint does. A remote switching the unit
//!   off or out of heating makes the base [`HeatPumpState::NotHeating`]: the unit is then never
//!   written and never shed. A changed configured setpoint wins over a learned base.
//! - **Commands can't be confirmed.** Every command is sent once more after `repeat_after`,
//!   and while shed the held setpoint is sent again every `resend_interval`. Nothing is resent
//!   in normal state, so a change made with the remote and not seen is only overwritten by
//!   the next shed or restore.
//! - **The load** is `nominal_kw`, and a shed is assumed to save all of it: credited for
//!   `settle`, after which the meter shows what really happened.
//! - **Leaving `Active`** restores the unit as the last act of `Active`; that restore's one
//!   repeat is the only command sent outside `Active`.

use jiff::{SignedDuration, Timestamp};

use crate::floor::Override;
use crate::guard::{GuardEvent, ReleaseReason};
use crate::ids::DeviceId;
use crate::ladder::{Down, Hold, Moment, Shed, Step, Up};
use crate::mode::Mode;
use crate::units::{Celsius, CelsiusDelta, Kw, Kwh};

/// Setpoints closer than this are the same command (the units step in 0.5 °C or 1 °C).
const SAME: CelsiusDelta = CelsiusDelta::new(0.25);

/// Static configuration of one heat pump.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatPumpConfig {
    /// Identifier, used in topics and storage.
    pub id: DeviceId,
    /// Human-readable name.
    pub name: String,
    /// Shed order: **lower numbers shed first** and are restored last.
    pub priority: u8,
    /// The normal heating setpoint, until the remote is seen setting another.
    pub setpoint: Celsius,
    /// How far below its base the unit is set while shed.
    pub shed_delta: CelsiusDelta,
    /// Lowest setpoint ever written.
    pub min_setpoint: Celsius,
    /// Highest setpoint ever written.
    pub max_setpoint: Celsius,
    /// Whether the guard may shed this unit (default; HomeKit can override at runtime).
    pub shed_allowed: bool,
    /// What the unit is assumed to draw while heating, and to save when shed.
    pub nominal_kw: Kw,
    /// Tuning.
    pub settings: HeatPumpSettings,
}

/// A heat pump's tuning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HeatPumpSettings {
    /// How long a remote command seen while shed keeps the unit out of shedding.
    pub override_duration: SignedDuration,
    /// Stays shed at least this long (unless it stops being sheddable).
    pub min_shed_duration: SignedDuration,
    /// How long a fresh shed is credited before the meter is trusted to show it.
    pub settle: SignedDuration,
    /// Every command is sent once more after this long.
    pub repeat_after: SignedDuration,
    /// While shed, the held setpoint is sent again this often.
    pub resend_interval: SignedDuration,
}

impl Default for HeatPumpSettings {
    fn default() -> Self {
        Self {
            override_duration: SignedDuration::from_hours(2),
            min_shed_duration: SignedDuration::from_mins(10),
            settle: SignedDuration::from_secs(120),
            repeat_after: SignedDuration::from_secs(60),
            resend_interval: SignedDuration::from_mins(10),
        }
    }
}

/// What a heat pump is set to: heating at a setpoint, or anything else (off, cooling, …).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HeatPumpState {
    /// On and heating towards the setpoint.
    Heating(Celsius),
    /// Off, or in a mode other than heating.
    NotHeating,
}

impl HeatPumpState {
    /// The heating setpoint, if heating.
    pub fn setpoint(self) -> Option<Celsius> {
        match self {
            Self::Heating(v) => Some(v),
            Self::NotHeating => None,
        }
    }
}

/// Our last command to the unit.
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

/// What a command seen from the remote meant.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum RemoteReport {
    /// The new base.
    NewBase(HeatPumpState),
    /// Raised above the shed cap while shed: the new base and an override.
    Override(Override),
}

/// What to send to the unit now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HeatPumpActuation {
    /// Nothing.
    None,
    /// A new command (active mode).
    Write(Celsius),
    /// The last command again: its repeat, or a resend while shed.
    Repeat(Celsius),
    /// Would send this command (observe mode).
    WouldWrite(Celsius),
}

/// A heat pump and everything known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct HeatPump {
    /// Static configuration.
    pub config: HeatPumpConfig,
    /// What the user wants (the configured setpoint, or the remote's last seen command;
    /// persisted).
    pub base: HeatPumpState,
    /// Our last command (persisted as its value and first send time).
    pub sent: Option<Sent>,
    /// Our last "would send" in observe mode, standing in for the unit's state.
    pub last_would_write: Option<(Celsius, Timestamp)>,
    /// Runtime shed permission from HomeKit (persisted); wins over the config default.
    pub shed_allowed_override: Option<bool>,
    /// Active or expired override (persisted).
    pub manual: Option<Override>,
}

impl HeatPump {
    /// A heat pump at its configured setpoint.
    pub fn new(config: HeatPumpConfig) -> Self {
        Self {
            base: HeatPumpState::Heating(config.setpoint),
            config,
            sent: None,
            last_would_write: None,
            shed_allowed_override: None,
            manual: None,
        }
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        &self.config.id
    }

    /// Whether shedding is currently permitted for this unit.
    pub fn shed_allowed(&self) -> bool {
        self.shed_allowed_override
            .unwrap_or(self.config.shed_allowed)
    }

    /// The override in force at `now`, if any.
    pub fn active_override(&self, now: Timestamp) -> Option<Override> {
        self.manual.filter(|o| o.until > now)
    }

    /// Whether the guard may shed this unit at `now`: permitted, heating, no override.
    pub fn sheddable(&self, now: Timestamp) -> bool {
        self.shed_allowed() && self.base.setpoint().is_some() && self.active_override(now).is_none()
    }

    /// The setpoint while shed, if heating.
    pub fn shed_cap(&self) -> Option<Celsius> {
        self.base
            .setpoint()
            .map(|b| (b - self.config.shed_delta).max(self.config.min_setpoint))
    }

    /// The load estimate: `nominal_kw` while heating.
    pub fn load(&self) -> Option<Kw> {
        self.base.setpoint().map(|_| self.config.nominal_kw)
    }

    /// A command from the remote was seen. `cap` is the shed cap if the unit is shed. The
    /// unit is now at that state, so a pending repeat of ours is dropped.
    pub fn on_remote(
        &mut self,
        at: Timestamp,
        state: HeatPumpState,
        cap: Option<Celsius>,
    ) -> RemoteReport {
        self.base = state;
        self.sent = None;
        self.last_would_write = None;
        match (state, cap) {
            (HeatPumpState::Heating(value), Some(c)) if value > c + SAME => {
                let o = Override {
                    value,
                    until: at + self.config.settings.override_duration,
                };
                self.manual = Some(o);
                RemoteReport::Override(o)
            }
            _ => RemoteReport::NewBase(state),
        }
    }

    /// What to send towards `target` (the decided setpoint, `None` to leave the unit alone)
    /// at `now`. `shed` marks a held unit, which is resent every `resend_interval`.
    ///
    /// The unit is assumed to be at our last command, or else at its base. Outside `Active`
    /// the only command is the pending repeat of one sent in `Active` (the restore made as
    /// `Active`'s last act); observe mode otherwise reports would-writes.
    pub fn actuate(
        &mut self,
        mode: Mode,
        target: Option<Celsius>,
        shed: bool,
        now: Timestamp,
    ) -> HeatPumpActuation {
        let settings = self.config.settings;
        let differs = |a: Celsius, b: Celsius| (a - b).abs() > SAME;
        if let Some(s) = self.sent.as_mut()
            && !s.repeated
            && now.duration_since(s.last) >= settings.repeat_after
            && (mode != Mode::Active || target.is_none_or(|t| !differs(t, s.value)))
        {
            s.repeated = true;
            s.last = now;
            return HeatPumpActuation::Repeat(s.value);
        }
        let Some(target) = target else {
            return HeatPumpActuation::None;
        };
        let assumed = self
            .sent
            .map(|s| s.value)
            .or(self.base.setpoint())
            .unwrap_or(target);
        match mode {
            Mode::Active if differs(assumed, target) => {
                self.sent = Some(Sent {
                    value: target,
                    at: now,
                    last: now,
                    repeated: false,
                });
                HeatPumpActuation::Write(target)
            }
            Mode::Active => match self.sent.as_mut() {
                Some(s) if shed && now.duration_since(s.last) >= settings.resend_interval => {
                    s.last = now;
                    HeatPumpActuation::Repeat(s.value)
                }
                Some(_) | None => HeatPumpActuation::None,
            },
            Mode::Observe => {
                let current = self.last_would_write.map_or(assumed, |(v, _)| v);
                if differs(current, target) {
                    self.last_would_write = Some((target, now));
                    HeatPumpActuation::WouldWrite(target)
                } else {
                    HeatPumpActuation::None
                }
            }
            Mode::Off => HeatPumpActuation::None,
        }
    }

    /// When the pending repeat of our last command is due, if one is.
    pub fn pending_repeat(&self) -> Option<Timestamp> {
        self.sent
            .filter(|s| !s.repeated)
            .map(|s| s.last + self.config.settings.repeat_after)
    }
}

/// The heat pump's ladder: one rung, its shed cap. See [`crate::ladder`].
impl HeatPump {
    /// A shed unit must be let go once it may no longer be shed (switched off in HomeKit,
    /// overridden from the remote, no longer heating).
    pub(crate) fn drop_reason(&self, now: Timestamp) -> Option<ReleaseReason> {
        (!self.sheddable(now)).then_some(ReleaseReason::NotSheddable)
    }

    /// Nothing reports whether the unit followed. When commands are written it is assumed to
    /// have, and credited only for `settle`, while the meter's moving average catches up.
    /// When they aren't (observe mode) nothing changed, so the whole saving since the shed is
    /// credited, as for a floor still drawing.
    pub(crate) fn credit(&self, shed: &Shed, load: Kw, at: &Moment) -> Kwh {
        if !at.writes {
            load * at.from(shed.since)
        } else if at.now.duration_since(shed.since) < self.config.settings.settle {
            load.for_one_hour() * at.remaining()
        } else {
            Kwh::ZERO
        }
    }

    /// A unit released in observe mode saved what the meter never saw.
    pub(crate) fn unseen(shed: &Shed, load: Kw, at: &Moment) -> Kwh {
        if at.writes {
            Kwh::ZERO
        } else {
            load * at.since(shed.since)
        }
    }

    /// A heating unit that may be shed offers `nominal_kw`; with no reading there is no
    /// telling whether it is drawing it.
    pub(crate) fn down(&self, held: bool, at: &Moment, excess: Kwh) -> Down {
        let load = match self.load() {
            Some(load) if !held && self.sheddable(at.now) => load,
            Some(_) | None => return Down::NOTHING,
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
        if at.now.duration_since(shed.since) >= self.config.settings.min_shed_duration
            && comeback < room
        {
            Up::Release
        } else {
            Up::Wait
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::floor::tests::ts;
    use crate::time::HourStart;

    pub(crate) fn config(id: &str, priority: u8) -> HeatPumpConfig {
        HeatPumpConfig {
            id: DeviceId::new(id).unwrap(),
            name: id.to_owned(),
            priority,
            setpoint: Celsius::new(24.0),
            shed_delta: CelsiusDelta::new(4.0),
            min_setpoint: Celsius::new(18.0),
            max_setpoint: Celsius::new(30.0),
            shed_allowed: true,
            nominal_kw: Kw::new(1.0),
            settings: HeatPumpSettings::default(),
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

    #[test]
    fn starts_at_its_configured_setpoint() {
        let h = HeatPump::new(config("heat_pump", 7));
        assert_eq!(h.id().as_str(), "heat_pump");
        assert_eq!(h.base, HeatPumpState::Heating(c(24.0)));
        assert_eq!(h.shed_cap(), Some(c(20.0)));
        assert_eq!(h.load(), Some(Kw::new(1.0)));
        assert!(h.sheddable(ts(T0)));
        assert_eq!(HeatPumpState::NotHeating.setpoint(), None);
    }

    #[test]
    fn the_cap_never_goes_below_min_setpoint() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        h.base = HeatPumpState::Heating(c(20.0));
        assert_eq!(h.shed_cap(), Some(c(18.0)));
    }

    #[test]
    fn the_remote_sets_the_base_and_drops_our_pending_repeat() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        h.sent = Some(Sent {
            value: c(24.0),
            at: at(0),
            last: at(0),
            repeated: false,
        });
        h.last_would_write = Some((c(20.0), at(0)));
        let r = h.on_remote(at(5), HeatPumpState::Heating(c(22.0)), None);
        assert_eq!(r, RemoteReport::NewBase(HeatPumpState::Heating(c(22.0))));
        assert_eq!(h.base, HeatPumpState::Heating(c(22.0)));
        assert_eq!((h.sent, h.last_would_write, h.manual), (None, None, None));
        assert_eq!(h.pending_repeat(), None);
    }

    #[test]
    fn raising_it_from_the_remote_while_shed_is_an_override() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        let r = h.on_remote(at(0), HeatPumpState::Heating(c(25.0)), Some(c(20.0)));
        let o = Override {
            value: c(25.0),
            until: at(0) + SignedDuration::from_hours(2),
        };
        assert_eq!(r, RemoteReport::Override(o));
        assert_eq!(h.active_override(at(1)), Some(o));
        assert!(!h.sheddable(at(1)));
        assert_eq!(h.drop_reason(at(1)), Some(ReleaseReason::NotSheddable));
        assert!(h.sheddable(o.until));
        // At or below the cap it is only a new base.
        let r = h.on_remote(at(2), HeatPumpState::Heating(c(20.0)), Some(c(20.0)));
        assert_eq!(r, RemoteReport::NewBase(HeatPumpState::Heating(c(20.0))));
    }

    #[test]
    fn a_unit_switched_off_is_never_shed() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        let r = h.on_remote(at(0), HeatPumpState::NotHeating, Some(c(20.0)));
        assert_eq!(r, RemoteReport::NewBase(HeatPumpState::NotHeating));
        assert!(!h.sheddable(at(0)));
        assert_eq!((h.shed_cap(), h.load()), (None, None));
        assert_eq!(
            h.down(false, &moment(at(0), true), Kwh::new(1.0)),
            Down::NOTHING
        );
        assert_eq!(
            h.actuate(Mode::Active, None, false, at(0)),
            HeatPumpActuation::None
        );
    }

    #[test]
    fn shed_permission() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        assert!(h.shed_allowed());
        h.shed_allowed_override = Some(false);
        assert!(!h.sheddable(ts(T0)));
        h.config.shed_allowed = false;
        h.shed_allowed_override = Some(true);
        assert!(h.sheddable(ts(T0)));
    }

    #[test]
    fn writes_repeat_once_and_resend_while_shed() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        let act = |h: &mut HeatPump, target: f64, shed: bool, secs: i64| {
            h.actuate(Mode::Active, Some(c(target)), shed, at(secs))
        };
        // At its base: nothing to send.
        assert_eq!(act(&mut h, 24.0, false, 0), HeatPumpActuation::None);
        assert_eq!(
            act(&mut h, 20.0, true, 0),
            HeatPumpActuation::Write(c(20.0))
        );
        assert_eq!(h.pending_repeat(), Some(at(60)));
        assert_eq!(act(&mut h, 20.0, true, 59), HeatPumpActuation::None);
        assert_eq!(
            act(&mut h, 20.0, true, 60),
            HeatPumpActuation::Repeat(c(20.0))
        );
        assert_eq!(h.pending_repeat(), None);
        assert_eq!(act(&mut h, 20.0, true, 659), HeatPumpActuation::None);
        assert_eq!(
            act(&mut h, 20.0, true, 660),
            HeatPumpActuation::Repeat(c(20.0))
        );
        assert_eq!(h.sent.unwrap().at, at(0));
        // Restored: sent once, repeated once, then never again.
        assert_eq!(
            act(&mut h, 24.0, false, 700),
            HeatPumpActuation::Write(c(24.0))
        );
        assert_eq!(
            act(&mut h, 24.0, false, 760),
            HeatPumpActuation::Repeat(c(24.0))
        );
        assert_eq!(act(&mut h, 24.0, false, 5000), HeatPumpActuation::None);
    }

    #[test]
    fn a_new_target_replaces_a_pending_repeat() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        assert_eq!(
            h.actuate(Mode::Active, Some(c(24.0)), false, at(90)),
            HeatPumpActuation::Write(c(24.0))
        );
        assert_eq!(h.pending_repeat(), Some(at(150)));
    }

    #[test]
    fn outside_active_only_the_pending_repeat_is_sent() {
        let mut h = HeatPump::new(config("heat_pump", 7));
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        h.actuate(Mode::Active, Some(c(24.0)), false, at(60));
        // Observe: the restore's repeat goes out once; would-writes as usual otherwise.
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(24.0)), false, at(119)),
            HeatPumpActuation::None
        );
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(20.0)), true, at(120)),
            HeatPumpActuation::Repeat(c(24.0))
        );
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(20.0)), true, at(130)),
            HeatPumpActuation::WouldWrite(c(20.0))
        );
        assert_eq!(
            h.actuate(Mode::Observe, Some(c(20.0)), true, at(140)),
            HeatPumpActuation::None
        );
        assert_eq!(h.last_would_write, Some((c(20.0), at(130))));
        // Off: the repeat, with or without a decision, and nothing else.
        let mut h = HeatPump::new(config("heat_pump", 7));
        h.actuate(Mode::Active, Some(c(20.0)), true, at(0));
        assert_eq!(
            h.actuate(Mode::Off, None, false, at(30)),
            HeatPumpActuation::None
        );
        assert_eq!(
            h.actuate(Mode::Off, None, false, at(60)),
            HeatPumpActuation::Repeat(c(20.0))
        );
        assert_eq!(
            h.actuate(Mode::Off, Some(c(24.0)), false, at(70)),
            HeatPumpActuation::None
        );
    }

    #[test]
    fn credit_and_unseen_savings() {
        let h = HeatPump::new(config("heat_pump", 7));
        let load = Kw::new(1.0);
        let shed = Shed {
            device: h.id().clone(),
            since: at(0),
            changed: at(0),
            hold: Hold::Setpoint { load },
            reason: String::new(),
        };
        let half = at(1800);
        // Written: credited for `settle`, never unseen.
        let m = moment(at(60), true);
        assert!((h.credit(&shed, load, &m).value() - (1.0 - 60.0 / 3600.0)).abs() < 1e-9);
        assert_eq!(h.credit(&shed, load, &moment(at(120), true)), Kwh::ZERO);
        assert_eq!(
            HeatPump::unseen(&shed, load, &moment(half, true)),
            Kwh::ZERO
        );
        // Observe mode: the whole saving.
        assert!((h.credit(&shed, load, &moment(half, false)).value() - 1.0).abs() < 1e-9);
        assert!((HeatPump::unseen(&shed, load, &moment(half, false)).value() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn ladder_steps() {
        let h = HeatPump::new(config("heat_pump", 7));
        let m = moment(at(1800), true);
        let down = h.down(false, &m, Kwh::new(0.1));
        assert!((down.cover.value() - 0.5).abs() < 1e-9);
        assert_eq!(
            down.step.unwrap().hold,
            Hold::Setpoint { load: Kw::new(1.0) }
        );
        assert_eq!(h.down(false, &m, Kwh::ZERO).step, None);
        assert_eq!(h.down(true, &m, Kwh::new(0.1)), Down::NOTHING);

        let shed = Shed {
            device: h.id().clone(),
            since: at(1800),
            changed: at(1800),
            hold: Hold::Setpoint { load: Kw::new(1.0) },
            reason: String::new(),
        };
        let load = Kw::new(1.0);
        let later = |secs| moment(at(secs), true);
        assert_eq!(h.up(&shed, load, &later(2399), Kwh::new(1.0)), Up::Wait);
        assert_eq!(h.up(&shed, load, &later(2400), Kwh::new(1.0)), Up::Release);
        assert_eq!(h.up(&shed, load, &later(2400), Kwh::new(0.1)), Up::Wait);
        assert_eq!(h.drop_reason(at(0)), None);
    }

    #[test]
    fn default_settings() {
        let s = HeatPumpSettings::default();
        assert_eq!(s.override_duration, SignedDuration::from_hours(2));
        assert_eq!(s.min_shed_duration, SignedDuration::from_mins(10));
        assert_eq!(s.settle, SignedDuration::from_secs(120));
        assert_eq!(s.repeat_after, SignedDuration::from_secs(60));
        assert_eq!(s.resend_interval, SignedDuration::from_mins(10));
    }
}
