//! The ladder: the one view the guard has of a sheddable device.
//!
//! Every sheddable kind offers the same few answers: why it must be let go (if it must),
//! its credit while held, what it saved that the meter never saw, what going down its ladder
//! from where it is would save and whether it may step down now, and the extra load of its
//! next step up and whether it may step up now. The rules behind each answer live in the
//! kind's own module ([`crate::floor`], [`crate::heat_pump`], [`crate::charger`]); this
//! module only dispatches, so the guard is written once over [`Lever`].

use jiff::{SignedDuration, Timestamp};

use crate::charger::{Charger, ChargerTarget};
use crate::device::Device;
use crate::floor::Floor;
use crate::guard::{GuardEvent, ReleaseReason};
use crate::heat_pump::HeatPump;
use crate::ids::DeviceId;
use crate::time::HourStart;
use crate::units::{Kw, Kwh};

/// How the guard holds a device below its normal level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hold {
    /// A thermostat (a floor or a heat pump) at its shed cap.
    Setpoint {
        /// Its load estimate when shed: the expected saving and the load that comes back.
        load: Kw,
    },
    /// A charger at a limit.
    Charger {
        /// The limit in force.
        target: ChargerTarget,
        /// The drop in the car's draw expected from the last change (negative for a raise).
        step: Kw,
    },
}

impl Hold {
    /// A thermostat's hold: its load when shed.
    pub fn setpoint(self) -> Option<Kw> {
        match self {
            Self::Setpoint { load } => Some(load),
            Self::Charger { .. } => None,
        }
    }

    /// A charger's hold: its limit and the expected drop from the last change.
    pub fn charger(self) -> Option<(ChargerTarget, Kw)> {
        match self {
            Self::Setpoint { .. } => None,
            Self::Charger { target, step } => Some((target, step)),
        }
    }

    /// The event for letting go of a device held like this.
    pub fn released(self, device: DeviceId, reason: ReleaseReason) -> GuardEvent {
        match self {
            Self::Setpoint { .. } => GuardEvent::Release { device, reason },
            Self::Charger { .. } => GuardEvent::ChargerRelease { device, reason },
        }
    }
}

/// A device the guard holds.
#[derive(Debug, Clone, PartialEq)]
pub struct Shed {
    /// The device.
    pub device: DeviceId,
    /// When the guard first stepped it down.
    pub since: Timestamp,
    /// When its hold last changed.
    pub changed: Timestamp,
    /// Where it is held.
    pub hold: Hold,
    /// Why.
    pub reason: String,
}

/// What a step concerns: the evaluation's instant and budget.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    /// Now.
    pub now: Timestamp,
    /// The running hour.
    pub hour: HourStart,
    /// The projection after credits.
    pub projected: Kwh,
    /// The effective limit.
    pub limit: Kwh,
    /// Whether commands reach the devices (active mode). In observe mode nothing a device
    /// can't report changes, and its saving is never seen by the meter.
    pub writes: bool,
}

impl Moment {
    /// What is left of the hour, as a fraction.
    pub fn remaining(&self) -> f64 {
        self.hour.remaining_fraction(self.now)
    }

    /// What is left of the hour.
    pub fn left(&self) -> SignedDuration {
        self.hour.end().duration_since(self.now)
    }

    /// The hour's part from `t` (or its start, if earlier) to its end.
    pub fn from(&self, t: Timestamp) -> SignedDuration {
        self.hour.end().duration_since(t.max(self.hour.start()))
    }

    /// The hour's part from `t` (or its start, if earlier) to now.
    pub fn since(&self, t: Timestamp) -> SignedDuration {
        self.now.duration_since(t.max(self.hour.start()))
    }
}

/// A step down a device's ladder.
#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    /// The new hold.
    pub hold: Hold,
    /// What it is for the event log.
    pub event: GuardEvent,
}

/// What stepping down offers.
#[derive(Debug, Clone, PartialEq)]
pub struct Down {
    /// What going to the bottom of the ladder from here saves by the end of the hour. It
    /// counts against the excess even while the device may not change yet, so the devices
    /// after it are not shed for it.
    pub cover: Kwh,
    /// The step to take now, if the excess needs one and the device may change.
    pub step: Option<Step>,
}

impl Down {
    /// Nothing to offer.
    pub const NOTHING: Self = Self {
        cover: Kwh::ZERO,
        step: None,
    };
}

/// What stepping up offers.
#[derive(Debug, Clone, PartialEq)]
pub enum Up {
    /// Not yet: too soon, or no room.
    Wait,
    /// Back to normal.
    Release,
    /// One step up.
    To(Step),
}

/// A sheddable device, as the guard sees it.
#[derive(Debug, Clone, Copy)]
pub enum Lever<'a> {
    /// A floor.
    Floor(&'a Floor),
    /// A heat pump.
    HeatPump(&'a HeatPump),
    /// A charger.
    Charger(&'a Charger),
}

impl<'a> Lever<'a> {
    /// The device's lever, if it can be shed.
    pub fn of(device: &'a Device) -> Option<Self> {
        match device {
            Device::Floor(f) => Some(Self::Floor(f)),
            Device::HeatPump(h) => Some(Self::HeatPump(h)),
            Device::Charger(c) => Some(Self::Charger(c)),
            Device::Monitor(_) => None,
        }
    }

    /// The device id.
    pub fn id(self) -> &'a DeviceId {
        match self {
            Self::Floor(f) => f.id(),
            Self::HeatPump(h) => h.id(),
            Self::Charger(c) => c.id(),
        }
    }

    /// Shed order: priority, then id.
    pub fn order(self) -> (u8, &'a DeviceId) {
        match self {
            Self::Floor(f) => (f.config.priority, f.id()),
            Self::HeatPump(h) => (h.config.priority, h.id()),
            Self::Charger(c) => (c.config.priority, c.id()),
        }
    }

    /// Why a held device must be let go now (it may no longer be shed), if it must.
    pub fn drop_reason(self, now: Timestamp) -> Option<ReleaseReason> {
        match self {
            Self::Floor(f) => f.drop_reason(now),
            Self::HeatPump(h) => h.drop_reason(now),
            Self::Charger(c) => c.drop_reason(now),
        }
    }

    /// Whether `shed` is a hold this kind understands. One that isn't (it can't happen: holds
    /// are only made by the kind itself) is let go.
    pub fn holds(self, shed: &Shed) -> bool {
        match self {
            Self::Floor(_) | Self::HeatPump(_) => shed.hold.setpoint().is_some(),
            Self::Charger(_) => shed.hold.charger().is_some(),
        }
    }

    /// The credit for a held device's saving that the meter can't show yet.
    pub fn credit(self, shed: &Shed, at: &Moment) -> Kwh {
        match self {
            Self::Floor(f) => shed
                .hold
                .setpoint()
                .map_or(Kwh::ZERO, |load| f.credit(shed, load, at)),
            Self::HeatPump(h) => shed
                .hold
                .setpoint()
                .map_or(Kwh::ZERO, |load| h.credit(shed, load, at)),
            Self::Charger(c) => shed
                .hold
                .charger()
                .map_or(Kwh::ZERO, |hold| c.credit(shed, hold, at)),
        }
    }

    /// What the hold saved since its last change that the meter never saw (banked for the
    /// rest of the hour when the hold changes or ends).
    pub fn unseen(self, shed: &Shed, at: &Moment) -> Kwh {
        match self {
            Self::Floor(f) => shed
                .hold
                .setpoint()
                .map_or(Kwh::ZERO, |load| f.unseen(shed, load, at)),
            Self::HeatPump(_) => shed
                .hold
                .setpoint()
                .map_or(Kwh::ZERO, |load| HeatPump::unseen(shed, load, at)),
            Self::Charger(c) => shed
                .hold
                .charger()
                .map_or(Kwh::ZERO, |hold| c.unseen(shed, hold, at)),
        }
    }

    /// What stepping down from `shed` (or from normal) offers against `excess`. `pauses` is
    /// how often the device was taken to zero this hour.
    pub fn down(self, shed: Option<&Shed>, at: &Moment, excess: Kwh, pauses: u8) -> Down {
        match self {
            Self::Floor(f) => f.down(shed.is_some(), at, excess),
            Self::HeatPump(h) => h.down(shed.is_some(), at, excess),
            Self::Charger(c) => {
                let held = shed.and_then(|s| s.hold.charger().map(|h| (s, h)));
                c.down(held, at, excess, pauses)
            }
        }
    }

    /// Whether the device may step up from `shed` now, given `room` under
    /// `limit − release_margin`.
    pub fn up(self, shed: &Shed, at: &Moment, room: Kwh) -> Up {
        match self {
            Self::Floor(f) => shed
                .hold
                .setpoint()
                .map_or(Up::Release, |load| f.up(shed, load, at, room)),
            Self::HeatPump(h) => shed
                .hold
                .setpoint()
                .map_or(Up::Release, |load| h.up(shed, load, at, room)),
            Self::Charger(c) => shed
                .hold
                .charger()
                .map_or(Up::Release, |hold| c.up(shed, hold, at, room)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::floor::tests::ts;

    #[test]
    fn releases_are_reported_per_kind() {
        let id = DeviceId::new("x").unwrap();
        let floor = Hold::Setpoint { load: Kw::new(1.0) };
        let charger = Hold::Charger {
            target: ChargerTarget::Pause,
            step: Kw::ZERO,
        };
        assert_eq!(floor.setpoint(), Some(Kw::new(1.0)));
        assert_eq!(floor.charger(), None);
        assert_eq!(charger.setpoint(), None);
        assert_eq!(charger.charger(), Some((ChargerTarget::Pause, Kw::ZERO)));
        assert_eq!(
            floor.released(id.clone(), ReleaseReason::BelowLimit),
            GuardEvent::Release {
                device: id.clone(),
                reason: ReleaseReason::BelowLimit
            }
        );
        assert_eq!(
            charger.released(id.clone(), ReleaseReason::GuardOff),
            GuardEvent::ChargerRelease {
                device: id,
                reason: ReleaseReason::GuardOff
            }
        );
    }

    #[test]
    fn moments_measure_the_hour() {
        let at = Moment {
            now: ts("2026-11-15T17:45:00Z"),
            hour: HourStart::containing(ts("2026-11-15T17:00:00Z")),
            projected: Kwh::ZERO,
            limit: Kwh::ZERO,
            writes: true,
        };
        assert!((at.remaining() - 0.25).abs() < 1e-12);
        assert_eq!(at.left(), SignedDuration::from_mins(15));
        assert_eq!(
            at.from(ts("2026-11-15T16:00:00Z")),
            SignedDuration::from_hours(1)
        );
        assert_eq!(
            at.from(ts("2026-11-15T17:30:00Z")),
            SignedDuration::from_mins(30)
        );
        assert_eq!(
            at.since(ts("2026-11-15T16:00:00Z")),
            SignedDuration::from_mins(45)
        );
        assert_eq!(Down::NOTHING.cover, Kwh::ZERO);
    }
}
