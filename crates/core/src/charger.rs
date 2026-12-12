//! The EV charger (Easee Charge Lite): what it reports, what we know about it, and when to
//! write its current limit.
//!
//! Readings come from polling Easee's cloud, so they are tens of seconds old.
//! The HAN meter stays the truth for the hour's projection; a reading only tells the guard
//! what the car draws and what it is offered.
//!
//! Every limit is written with a time to live, so it clears by itself if energybrain stops
//! refreshing it. The charger offers the car the lowest of its limits, so the user's own
//! "Charger limit" in the app stays the ceiling. A dynamic limit we didn't write is the
//! user's "Temporary charging limit": an override that keeps the guard away from the
//! charger for a while.

use jiff::{SignedDuration, Timestamp};

use crate::energy::{Freshness, SessionCounter};
use crate::guard::{GuardEvent, ReleaseReason};
use crate::ids::DeviceId;
use crate::ladder::{Down, Hold, Moment, Shed, Step, Up};
use crate::mode::Mode;
use crate::time::HourStart;
use crate::units::{Ampere, Kw, Kwh, Volt};

/// Two currents closer than this are the same setting (Easee works in whole amps).
const SAME_CURRENT: f64 = 0.5;

/// A release is a write of `max_current` that only has to outlive the old limit's last
/// seconds, so it is short.
pub const RELEASE_TTL: SignedDuration = SignedDuration::from_mins(1);

fn same(a: Ampere, b: Ampere) -> bool {
    (a.value() - b.value()).abs() < SAME_CURRENT
}

/// The charger's operating mode (Easee observation 109).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChargerMode {
    /// The charger is offline.
    Offline,
    /// No car connected.
    Disconnected,
    /// A car is connected and the charger waits for the car or for load balancing.
    AwaitingStart,
    /// Charging.
    Charging,
    /// The car has paused or stopped charging.
    Completed,
    /// The charger is in an error state.
    Error,
    /// The charger offers current, but the car takes none.
    ReadyToCharge,
    /// Waiting for authentication.
    AwaitingAuthentication,
    /// De-authenticating.
    Deauthenticating,
    /// A code missing from Easee's table when this was written; treated as not charging.
    Unknown(u8),
}

impl ChargerMode {
    /// Maps Easee's op-mode code.
    pub const fn from_code(code: u8) -> Self {
        match code {
            0 => Self::Offline,
            1 => Self::Disconnected,
            2 => Self::AwaitingStart,
            3 => Self::Charging,
            4 => Self::Completed,
            5 => Self::Error,
            6 => Self::ReadyToCharge,
            7 => Self::AwaitingAuthentication,
            8 => Self::Deauthenticating,
            other => Self::Unknown(other),
        }
    }

    /// Whether a car is plugged in. Only then can a limit change anything; unplugging also
    /// clears the charger's dynamic current by itself.
    pub const fn car_connected(self) -> bool {
        match self {
            Self::AwaitingStart
            | Self::Charging
            | Self::Completed
            | Self::ReadyToCharge
            | Self::AwaitingAuthentication => true,
            Self::Offline
            | Self::Disconnected
            | Self::Error
            | Self::Deauthenticating
            | Self::Unknown(_) => false,
        }
    }
}

/// One poll of the charger.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct ChargerReading {
    /// When it was polled (receive time, like meter power).
    pub at: Timestamp,
    /// Operating mode.
    pub mode: ChargerMode,
    /// What the car draws.
    pub power: Kw,
    /// Energy charged in the current session.
    #[serde(rename = "session_energy")]
    pub session: Kwh,
    /// The volatile limit (ours, or the app's "Temporary charging limit"), if one is set.
    pub dynamic_current: Option<Ampere>,
    /// The persistent limit (the app's "Charger limit"), if known.
    pub max_current: Option<Ampere>,
    /// What the pilot signal offers the car right now.
    pub offered: Ampere,
    /// Whether the charger is connected to Easee's cloud. When it isn't, the reading is
    /// cached and writes can't reach it.
    pub connected: bool,
}

/// What the guard wants from the charger while it limits it.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(tag = "type", content = "current", rename_all = "snake_case")]
pub enum ChargerTarget {
    /// Offer at most this current (whole amps, at least `min_current`).
    Limit(Ampere),
    /// Offer nothing (a dynamic current of 0 A).
    Pause,
}

impl ChargerTarget {
    /// The dynamic current that expresses this target.
    pub const fn current(self) -> Ampere {
        match self {
            Self::Limit(a) => a,
            Self::Pause => Ampere::ZERO,
        }
    }

    /// The target for a whole-amp level, where 0 A means a pause.
    pub fn at(current: Ampere) -> Self {
        if current.value() < SAME_CURRENT {
            Self::Pause
        } else {
            Self::Limit(current)
        }
    }
}

/// A dynamic-current write: `set_dynamic_charger_current { amps, minutes }`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChargerWrite {
    /// The limit (0 A pauses; `max_current` releases).
    pub current: Ampere,
    /// After this the charger clears the limit by itself.
    pub ttl: SignedDuration,
}

/// Our last real write, persisted so a restart neither forgets a limit still in force nor
/// mistakes it for the user's.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChargerWriteRecord {
    /// The limit written.
    pub current: Ampere,
    /// When.
    pub at: Timestamp,
    /// When the charger clears it unless refreshed.
    pub until: Timestamp,
}

/// The user's "Temporary charging limit": the guard leaves the charger alone until `until`.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct ChargerOverride {
    /// The user's limit.
    pub current: Ampere,
    /// When the guard may limit the charger again.
    pub until: Timestamp,
}

/// Static configuration of one charger.
#[derive(Debug, Clone, PartialEq)]
pub struct ChargerConfig {
    /// Identifier, used in topics and storage.
    pub id: DeviceId,
    /// Human-readable name.
    pub name: String,
    /// Shed order across all devices: **lower numbers shed first** and are restored last.
    pub priority: u8,
    /// Power per ampere of offered current: 230 V per phase the car charges on.
    pub voltage: Volt,
    /// With no reading for this long, the charger counts as stale.
    pub stale_after: SignedDuration,
    /// The lowest current a car charges at (IEC 61851: 6 A).
    pub min_current: Ampere,
    /// The charger's own maximum; writing it releases our limit.
    pub max_current: Ampere,
    /// Whether the guard may limit the charger (HomeKit can override at runtime).
    pub shed_allowed: bool,
    /// Whether the guard may pause charging (0 A). Some cars don't resume reliably.
    pub pause_allowed: bool,
    /// Lifetime of each limit; refreshed after half of it.
    pub ttl: SignedDuration,
    /// At most one change per this interval (some cars dislike frequent changes). An
    /// unconfirmed write is retried after it.
    pub min_change_interval: SignedDuration,
    /// The largest raise in one step, in whole amps.
    pub max_raise_step: u8,
    /// A pause lasts at least this long.
    pub min_pause: SignedDuration,
    /// At most this many pauses per hour; after that `min_current` is the floor.
    pub max_pauses_per_hour: u8,
    /// How long the user's temporary limit keeps the guard away.
    pub override_duration: SignedDuration,
    /// After a change the car has reacted, how long the meter's moving average needs.
    pub settle: SignedDuration,
    /// Power above this counts as charging.
    pub charging_threshold: Kw,
}

impl Default for ChargerConfig {
    /// A charger called `car`, first in the shed order: one phase on a 230 V IT net, an
    /// Easee's 6–32 A range, and the timings documented in `docs/config.example.toml`.
    fn default() -> Self {
        // `car` is a valid id (lower-case letters only).
        #[allow(clippy::expect_used)]
        let id = DeviceId::new("car").expect("valid id");
        Self {
            id,
            name: "Car".to_owned(),
            priority: 0,
            voltage: Volt::new(230.0),
            stale_after: SignedDuration::from_mins(3),
            min_current: Ampere::new(6.0),
            max_current: Ampere::new(32.0),
            shed_allowed: true,
            pause_allowed: false,
            ttl: SignedDuration::from_mins(10),
            min_change_interval: SignedDuration::from_mins(2),
            max_raise_step: 4,
            min_pause: SignedDuration::from_mins(15),
            max_pauses_per_hour: 2,
            override_duration: SignedDuration::from_hours(2),
            settle: SignedDuration::from_mins(2),
            charging_threshold: Kw::new(0.5),
        }
    }
}

/// What to do with the charger this evaluation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ChargerActuation {
    /// Nothing.
    None,
    /// Write this limit (active mode).
    Write(ChargerWrite),
    /// Would write this limit (observe mode).
    WouldWrite(ChargerWrite),
    /// Our limit is gone without a write (car unplugged, or the user replaced it): forget it.
    Forget,
}

/// The charger and what is known about it at runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct Charger {
    /// Static configuration.
    pub config: ChargerConfig,
    /// The latest reading.
    pub reading: Option<ChargerReading>,
    /// Our last real write (persisted); `None` once released or cleared.
    pub last_write: Option<ChargerWriteRecord>,
    /// The write before it, which a poll may still show.
    pub previous_write: Option<Ampere>,
    /// Observe mode: the limit we would have in force (`None` = no limit).
    pub last_would_write: Option<Ampere>,
    /// Runtime shed permission from HomeKit (persisted); wins over the config default.
    pub shed_allowed_override: Option<bool>,
    /// The user's latest temporary limit, active or expired (kept so an expired one isn't
    /// detected again).
    pub manual: Option<ChargerOverride>,
    /// Hourly energy from the readings' session energy.
    energy: SessionCounter,
}

impl Charger {
    /// A charger nothing has been heard from yet.
    pub fn new(config: ChargerConfig) -> Self {
        Self {
            config,
            reading: None,
            last_write: None,
            previous_write: None,
            last_would_write: None,
            shed_allowed_override: None,
            manual: None,
            energy: SessionCounter::default(),
        }
    }

    /// Records a reading's session energy; returns the previous hour's energy once it is
    /// complete.
    pub fn on_energy(&mut self, reading: &ChargerReading) -> Option<(HourStart, Kwh)> {
        self.energy.record(reading.at, reading.session)
    }

    /// Records a reading. One older than the latest (a slow poll overtaken by a faster
    /// one) is ignored. Returns a newly detected user override.
    ///
    /// A dynamic current is the user's when it is below the charger limit, isn't 0 and
    /// isn't one of our last two writes. However a cleared limit reads (absent, 32 A or the
    /// charger limit), it is never mistaken for the user's; a user pause is not recognised.
    pub fn on_reading(&mut self, reading: ChargerReading) -> Option<ChargerOverride> {
        if self.reading.is_some_and(|r| reading.at < r.at) {
            return None;
        }
        self.reading = Some(reading);
        if !reading.mode.car_connected() {
            // Unplugging clears the charger's dynamic current, and with it the override.
            self.manual = None;
            return None;
        }
        let ceiling = reading.max_current.unwrap_or(self.config.max_current);
        let Some(d) = reading.dynamic_current.filter(|&d| d < ceiling) else {
            // No temporary limit any more (cleared, or back at the charger limit): the user
            // removed theirs, so the override ends.
            self.manual = None;
            return None;
        };
        let ours = self.last_write.is_some_and(|w| same(w.current, d))
            || self.previous_write.is_some_and(|p| same(p, d));
        let known = self.manual.is_some_and(|m| same(m.current, d));
        if d.value() < SAME_CURRENT || ours || known {
            return None;
        }
        let o = ChargerOverride {
            current: d,
            until: reading.at + self.config.override_duration,
        };
        self.manual = Some(o);
        Some(o)
    }

    /// How current the latest reading is.
    pub fn freshness(&self, now: Timestamp) -> Freshness {
        match self.reading {
            None => Freshness::NoData,
            Some(r) if now.duration_since(r.at) > self.config.stale_after => Freshness::Stale,
            Some(_) => Freshness::Fresh,
        }
    }

    /// Whether the guard can rely on the charger at `now`: a fresh reading from a charger
    /// that is connected to the cloud (so a write would reach it).
    pub fn available(&self, now: Timestamp) -> bool {
        self.freshness(now) == Freshness::Fresh
            && self
                .reading
                .is_some_and(|r| r.connected && r.mode != ChargerMode::Offline)
    }

    /// The device id.
    pub fn id(&self) -> &DeviceId {
        &self.config.id
    }

    /// Whether limiting is currently permitted for the charger.
    pub fn shed_allowed(&self) -> bool {
        self.shed_allowed_override
            .unwrap_or(self.config.shed_allowed)
    }

    /// The user's override in force at `now`, if any.
    pub fn active_override(&self, now: Timestamp) -> Option<ChargerOverride> {
        self.manual.filter(|o| o.until > now)
    }

    /// Whether the guard may limit the charger at `now`: permitted and not overridden.
    pub fn sheddable(&self, now: Timestamp) -> bool {
        self.shed_allowed() && self.active_override(now).is_none()
    }

    /// The highest current the car can be offered: the user's charger limit, if known,
    /// within the charger's own maximum.
    pub fn ceiling(&self) -> Ampere {
        self.reading
            .and_then(|r| r.max_current)
            .map_or(self.config.max_current, |m| m.min(self.config.max_current))
    }

    /// The power the car would draw if offered `current`.
    pub fn power_at(&self, current: Ampere) -> Kw {
        current * self.config.voltage
    }

    /// Decides whether to write `target` (`None` = no limit) at `now`.
    ///
    /// In `Active` a limit is written when it differs from our last write, is half-way
    /// through its time to live, or hasn't shown up in a poll within `min_change_interval`
    /// (presumed lost). `None` releases a limit of ours that may still be in force. Nothing
    /// is written while the charger is unavailable; the write happens once it is back.
    /// `Observe` reports what it would write instead; `Off` does nothing.
    pub fn actuate(
        &mut self,
        mode: Mode,
        target: Option<ChargerTarget>,
        now: Timestamp,
    ) -> ChargerActuation {
        let Some(r) = self.reading else {
            return ChargerActuation::None;
        };
        if !r.mode.car_connected() || self.active_override(now).is_some() {
            self.last_would_write = None;
            self.previous_write = self.last_write.map(|w| w.current).or(self.previous_write);
            return match self.last_write.take() {
                Some(_) => ChargerActuation::Forget,
                None => ChargerActuation::None,
            };
        }
        if !self.available(now) {
            return ChargerActuation::None;
        }
        let want = target.map(ChargerTarget::current);
        match mode {
            Mode::Off => ChargerActuation::None,
            Mode::Observe => {
                if want.is_some_and(|w| self.last_would_write.is_some_and(|l| same(l, w)))
                    || (want.is_none() && self.last_would_write.is_none())
                {
                    return ChargerActuation::None;
                }
                self.last_would_write = want;
                ChargerActuation::WouldWrite(self.write_for(want))
            }
            Mode::Active => match want {
                Some(current) => {
                    let due = self.last_write.is_none_or(|w| {
                        let confirmed =
                            r.at > w.at && r.dynamic_current.is_some_and(|d| same(d, w.current));
                        !same(w.current, current)
                            || now.duration_since(w.at) >= self.config.ttl / 2
                            || (!confirmed
                                && now.duration_since(w.at) >= self.config.min_change_interval)
                    });
                    if !due {
                        return ChargerActuation::None;
                    }
                    self.previous_write = self.last_write.map(|w| w.current);
                    self.last_write = Some(ChargerWriteRecord {
                        current,
                        at: now,
                        until: now + self.config.ttl,
                    });
                    ChargerActuation::Write(self.write_for(Some(current)))
                }
                None => match self.last_write.take() {
                    Some(w) => {
                        self.previous_write = Some(w.current);
                        if w.until > now {
                            ChargerActuation::Write(self.write_for(None))
                        } else {
                            ChargerActuation::Forget
                        }
                    }
                    None => ChargerActuation::None,
                },
            },
        }
    }

    fn write_for(&self, current: Option<Ampere>) -> ChargerWrite {
        match current {
            Some(current) => ChargerWrite {
                current,
                ttl: self.config.ttl,
            },
            None => ChargerWrite {
                current: self.config.max_current,
                ttl: RELEASE_TTL,
            },
        }
    }

    /// Status for publishing, with the guard's target.
    pub fn status(&self, now: Timestamp, limit: Option<ChargerTarget>) -> ChargerStatus {
        ChargerStatus {
            freshness: self.freshness(now),
            available: self.available(now),
            reading: self.reading,
            limit,
            shed_allowed: self.shed_allowed(),
            override_until: self.active_override(now).map(|o| o.until),
        }
    }
}

/// A car drawing at most this much above its limit is taken to have followed it.
const EFFECT_TOLERANCE: Kw = Kw::new(0.3);

/// The charger's ladder: whole amps down to `min_current`, then a pause if
/// allowed. See [`crate::ladder`].
impl Charger {
    /// A limited charger is let go when limiting is no longer allowed, the car is unplugged
    /// (which clears the limit by itself), or the charger can't be reached. Right after a
    /// restart, before the first poll, our limit is kept while it is still in force.
    pub(crate) fn drop_reason(&self, now: Timestamp) -> Option<ReleaseReason> {
        let Some(r) = self.reading else {
            let in_force = self.last_write.is_some_and(|w| w.until > now);
            return (!in_force).then_some(ReleaseReason::ChargerUnavailable);
        };
        if !self.sheddable(now) {
            Some(ReleaseReason::NotSheddable)
        } else if !r.mode.car_connected() {
            Some(ReleaseReason::CarDisconnected)
        } else if !self.available(now) {
            Some(ReleaseReason::ChargerUnavailable)
        } else {
            None
        }
    }

    /// Whether the car's draw already follows `target`: a poll after the change shows it at
    /// or below what the limit allows.
    fn effective(&self, r: &ChargerReading, changed: Timestamp, target: ChargerTarget) -> bool {
        r.at > changed && r.power <= self.power_at(target.current()) + EFFECT_TOLERANCE
    }

    /// How much more the car draws than `target` allows (what the meter still shows of it).
    fn over_limit(&self, r: &ChargerReading, target: ChargerTarget) -> Kw {
        (r.power - self.power_at(target.current())).max(Kw::ZERO)
    }

    /// What the car would draw without the limit. While it draws what the limit allows, the
    /// limit holds it back and its wish is unknown: assume as much as the ceiling allows.
    /// Otherwise its own draw shows it: more than the limit (the change hasn't shown yet, or
    /// observe mode), or less (it takes less than it is offered, e.g. nearly full).
    fn demand(&self, r: &ChargerReading, changed: Timestamp, target: ChargerTarget) -> Kw {
        let allowed = self.power_at(target.current());
        if self.effective(r, changed, target) && r.power + EFFECT_TOLERANCE >= allowed {
            self.power_at(self.ceiling())
        } else {
            r.power
        }
    }

    /// While the car still draws more than its limit allows (observe mode, or before the
    /// next poll shows the change), the whole saving to the end of the hour is credited;
    /// once it shows, only the last change's step, for `settle`.
    pub(crate) fn credit(
        &self,
        shed: &Shed,
        (target, step): (ChargerTarget, Kw),
        at: &Moment,
    ) -> Kwh {
        let Some(r) = self.reading else {
            return Kwh::ZERO;
        };
        if !self.effective(&r, shed.changed, target) {
            self.over_limit(&r, target) * at.from(shed.changed)
        } else if at.now.duration_since(shed.changed) < self.config.settle {
            step.for_one_hour() * at.remaining()
        } else {
            Kwh::ZERO
        }
    }

    /// What the limit saved since its last change if the meter never saw it (the car still
    /// draws more than the limit allows).
    pub(crate) fn unseen(&self, shed: &Shed, (target, _): (ChargerTarget, Kw), at: &Moment) -> Kwh {
        self.reading
            .filter(|r| !self.effective(r, shed.changed, target))
            .map_or(Kwh::ZERO, |r| {
                self.over_limit(&r, target) * at.since(shed.changed)
            })
    }

    /// Lowers the limit to what `excess` needs (whole amps, down to `min_current`, or a
    /// pause if allowed and fewer than `max_pauses_per_hour` happened), at most once per
    /// `min_change_interval`. The cover is what the charger saves by the end of the hour at
    /// its floor, counted even while a change has to wait.
    pub(crate) fn down(
        &self,
        held: Option<(&Shed, (ChargerTarget, Kw))>,
        at: &Moment,
        excess: Kwh,
        pauses: u8,
    ) -> Down {
        let now = at.now;
        let Some(r) = self.reading else {
            return Down::NOTHING;
        };
        let charging = held.is_some()
            || (r.mode == ChargerMode::Charging && r.power > self.config.charging_threshold);
        if !(charging && self.available(now) && self.sheddable(now)) {
            return Down::NOTHING;
        }
        let level = held.map_or(self.ceiling(), |(_, (t, _))| t.current());
        let est = r.power.min(self.power_at(level));
        let pause_ok = self.config.pause_allowed
            && (pauses < self.config.max_pauses_per_hour || level == Ampere::ZERO);
        let floor = if pause_ok {
            Ampere::ZERO
        } else {
            self.config.min_current
        };
        let saving_at = |current: Ampere| est - est.min(self.power_at(current));
        let left = at.left();
        let cover = saving_at(floor) * left;
        let may_change = held
            .is_none_or(|(s, _)| now.duration_since(s.changed) >= self.config.min_change_interval);
        if !may_change || cover <= Kwh::ZERO || excess <= Kwh::ZERO {
            return Down { cover, step: None };
        }
        let need = excess / left;
        let amps = Ampere::new(((est - need) / self.config.voltage).value().floor());
        let target = if amps >= self.config.min_current {
            ChargerTarget::Limit(amps)
        } else if pause_ok {
            ChargerTarget::Pause
        } else {
            ChargerTarget::Limit(self.config.min_current)
        };
        // Always lower than `level`: a positive `cover` means the car draws more than the
        // floor allows, so the floor is below `level`, and `amps` (rounded down from less than
        // the car draws) is too.
        let saving = saving_at(target.current());
        Down {
            cover,
            step: Some(Step {
                hold: Hold::Charger {
                    target,
                    step: saving,
                },
                event: GuardEvent::ChargerLimit {
                    device: self.id().clone(),
                    current: target.current(),
                    saving,
                    projected: at.projected,
                    limit: at.limit,
                },
            }),
        }
    }

    /// Raises the limit by at most `max_raise_step` amps, as far as `room` allows, once
    /// `min_change_interval` (after a pause: `min_pause`) has passed; reaching the ceiling
    /// releases it.
    pub(crate) fn up(
        &self,
        shed: &Shed,
        (target, _): (ChargerTarget, Kw),
        at: &Moment,
        room: Kwh,
    ) -> Up {
        let Some(r) = self.reading else {
            return Up::Wait;
        };
        let paused = target == ChargerTarget::Pause;
        let wait = if paused {
            self.config.min_pause.max(self.config.min_change_interval)
        } else {
            self.config.min_change_interval
        };
        if at.now.duration_since(shed.changed) < wait {
            return Up::Wait;
        }
        let left = at.left();
        let ceiling = self.ceiling();
        let draw = |current: Ampere| {
            self.demand(&r, shed.changed, target)
                .min(self.power_at(current))
        };
        let est = draw(target.current());
        let from = if paused {
            self.config.min_current.value() - 1.0
        } else {
            target.current().value()
        };
        let Some(next) = (1..=self.config.max_raise_step)
            .rev()
            .map(|k| Ampere::new((from + f64::from(k)).min(ceiling.value())))
            .find(|&l| (draw(l) - est) * left < room)
        else {
            return Up::Wait;
        };
        if next >= ceiling {
            return Up::Release;
        }
        let step = est - draw(next);
        Up::To(Step {
            hold: Hold::Charger {
                target: ChargerTarget::Limit(next),
                step,
            },
            event: GuardEvent::ChargerLimit {
                device: self.id().clone(),
                current: next,
                saving: step,
                projected: at.projected,
                limit: at.limit,
            },
        })
    }
}

/// The charger's part of the status.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct ChargerStatus {
    /// How current the latest reading is.
    pub freshness: Freshness,
    /// Whether the guard can rely on it (fresh and connected).
    pub available: bool,
    /// The latest reading.
    pub reading: Option<ChargerReading>,
    /// The guard's limit, if it limits the charger.
    pub limit: Option<ChargerTarget>,
    /// Whether limiting is allowed.
    pub shed_allowed: bool,
    /// Active override end, if any.
    pub override_until: Option<Timestamp>,
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::floor::tests::ts;

    pub(crate) fn reading(at: &str, mode: ChargerMode, power: f64) -> ChargerReading {
        ChargerReading {
            at: ts(at),
            mode,
            power: Kw::new(power),
            session: Kwh::new(3.2),
            dynamic_current: None,
            max_current: Some(Ampere::new(15.0)),
            offered: Ampere::new(10.0),
            connected: true,
        }
    }

    fn a(v: f64) -> Ampere {
        Ampere::new(v)
    }

    fn charging_at(at: &str) -> Charger {
        let mut c = Charger::new(ChargerConfig::default());
        c.on_reading(reading(at, ChargerMode::Charging, 3.4));
        c
    }

    #[test]
    fn maps_every_op_mode_code() {
        let modes: Vec<_> = (0..=9).map(ChargerMode::from_code).collect();
        assert_eq!(
            modes,
            [
                ChargerMode::Offline,
                ChargerMode::Disconnected,
                ChargerMode::AwaitingStart,
                ChargerMode::Charging,
                ChargerMode::Completed,
                ChargerMode::Error,
                ChargerMode::ReadyToCharge,
                ChargerMode::AwaitingAuthentication,
                ChargerMode::Deauthenticating,
                ChargerMode::Unknown(9),
            ]
        );
        let connected: Vec<_> = modes.iter().map(|m| m.car_connected()).collect();
        assert_eq!(
            connected,
            [
                false, false, true, true, true, false, true, true, false, false
            ]
        );
    }

    #[test]
    fn modes_and_targets_serialize_in_snake_case() {
        let json = |v: &dyn erased::Ser| v.json();
        assert_eq!(json(&ChargerMode::ReadyToCharge), r#""ready_to_charge""#);
        assert_eq!(json(&ChargerMode::Unknown(42)), r#"{"unknown":42}"#);
        assert_eq!(json(&ChargerTarget::Pause), r#"{"type":"pause"}"#);
        assert_eq!(
            json(&ChargerTarget::Limit(a(9.0))),
            r#"{"type":"limit","current":{"value":9.0,"unit":"A"}}"#
        );
    }

    /// `dyn Serialize` without the erased-serde crate, for the test above.
    mod erased {
        pub trait Ser {
            fn json(&self) -> String;
        }
        impl<T: serde::Serialize> Ser for T {
            fn json(&self) -> String {
                serde_json::to_string(self).unwrap()
            }
        }
    }

    #[test]
    fn targets_map_to_currents() {
        assert_eq!(ChargerTarget::at(a(0.0)), ChargerTarget::Pause);
        assert_eq!(ChargerTarget::at(a(6.0)), ChargerTarget::Limit(a(6.0)));
        assert_eq!(ChargerTarget::Pause.current(), Ampere::ZERO);
        assert_eq!(ChargerTarget::Limit(a(7.0)).current(), a(7.0));
    }

    #[test]
    fn keeps_the_newest_reading() {
        let mut c = Charger::new(ChargerConfig::default());
        let newer = reading("2026-11-15T17:00:30Z", ChargerMode::Charging, 2.3);
        c.on_reading(newer);
        c.on_reading(reading("2026-11-15T17:00:00Z", ChargerMode::Completed, 0.0));
        assert_eq!(c.reading, Some(newer));
        let same_time = reading("2026-11-15T17:00:30Z", ChargerMode::Completed, 0.0);
        c.on_reading(same_time);
        assert_eq!(c.reading, Some(same_time));
    }

    #[test]
    fn freshness_and_availability() {
        let mut c = Charger::new(ChargerConfig::default());
        let at = |s| ts(s);
        assert_eq!(c.freshness(at("2026-11-15T17:00:00Z")), Freshness::NoData);
        assert!(!c.available(at("2026-11-15T17:00:00Z")));

        c.on_reading(reading("2026-11-15T17:00:00Z", ChargerMode::Charging, 2.3));
        assert_eq!(c.freshness(at("2026-11-15T17:03:00Z")), Freshness::Fresh);
        assert!(c.available(at("2026-11-15T17:03:00Z")));
        assert_eq!(c.freshness(at("2026-11-15T17:03:01Z")), Freshness::Stale);
        assert!(!c.available(at("2026-11-15T17:03:01Z")));

        let mut offline = reading("2026-11-15T17:00:00Z", ChargerMode::Offline, 0.0);
        c.on_reading(offline);
        assert!(!c.available(at("2026-11-15T17:00:10Z")), "offline");
        offline.mode = ChargerMode::Charging;
        offline.connected = false;
        c.on_reading(offline);
        assert!(!c.available(at("2026-11-15T17:00:10Z")), "no cloud");
    }

    #[test]
    fn power_ceiling_and_permissions() {
        let mut c = Charger::new(ChargerConfig::default());
        assert_eq!(c.power_at(a(10.0)), Kw::new(2.3));
        assert_eq!(
            c.ceiling(),
            a(32.0),
            "no reading: the charger's own maximum"
        );
        c.on_reading(reading("2026-11-15T17:00:00Z", ChargerMode::Charging, 2.3));
        assert_eq!(c.ceiling(), a(15.0), "the user's charger limit");
        let now = ts("2026-11-15T17:00:10Z");
        assert!(c.sheddable(now));
        c.shed_allowed_override = Some(false);
        assert!(!c.sheddable(now));
        c.shed_allowed_override = None;
        c.manual = Some(ChargerOverride {
            current: a(8.0),
            until: ts("2026-11-15T17:00:11Z"),
        });
        assert!(!c.sheddable(now));
        assert!(c.sheddable(ts("2026-11-15T17:00:11Z")), "expired");
    }

    #[test]
    fn detects_the_users_temporary_limit_but_not_ours_or_a_cleared_one() {
        let mut c = Charger::new(ChargerConfig::default());
        let with = |d: Option<f64>, at: &str| {
            let mut r = reading(at, ChargerMode::Charging, 2.3);
            r.dynamic_current = d.map(a);
            r
        };
        // A cleared limit, whatever it reads as.
        for d in [None, Some(0.0), Some(15.0), Some(32.0)] {
            assert_eq!(c.on_reading(with(d, "2026-11-15T17:00:00Z")), None, "{d:?}");
        }
        // Ours, and the one before it (a poll may lag a write).
        c.last_write = Some(ChargerWriteRecord {
            current: a(9.0),
            at: ts("2026-11-15T16:59:00Z"),
            until: ts("2026-11-15T17:09:00Z"),
        });
        c.previous_write = Some(a(11.0));
        assert_eq!(c.on_reading(with(Some(9.0), "2026-11-15T17:00:10Z")), None);
        assert_eq!(c.on_reading(with(Some(11.0), "2026-11-15T17:00:20Z")), None);
        // The user's: an override for two hours, reported once.
        let o = c.on_reading(with(Some(8.0), "2026-11-15T17:00:30Z"));
        assert_eq!(
            o,
            Some(ChargerOverride {
                current: a(8.0),
                until: ts("2026-11-15T19:00:30Z"),
            })
        );
        assert_eq!(c.on_reading(with(Some(8.0), "2026-11-15T17:01:00Z")), None);
        // Still the same limit after it expired: not a new override.
        assert_eq!(c.on_reading(with(Some(8.0), "2026-11-15T19:01:00Z")), None);
        assert!(c.active_override(ts("2026-11-15T19:01:00Z")).is_none());
        // Clearing it in the app ends it, whether 48 disappears or reads the charger limit.
        for cleared in [None, Some(15.0)] {
            assert!(
                c.on_reading(with(Some(7.0), "2026-11-15T19:01:10Z"))
                    .is_some()
            );
            assert_eq!(c.on_reading(with(cleared, "2026-11-15T19:01:20Z")), None);
            assert_eq!(c.manual, None, "{cleared:?}");
            c.reading = None;
        }
        // Unplugging ends it.
        assert!(
            c.on_reading(with(Some(8.0), "2026-11-15T19:01:30Z"))
                .is_some()
        );
        c.on_reading(reading(
            "2026-11-15T19:02:00Z",
            ChargerMode::Disconnected,
            0.0,
        ));
        assert_eq!(c.manual, None);
    }

    #[test]
    fn active_writes_refreshes_retries_and_releases() {
        let mut c = charging_at("2026-11-15T17:00:00Z");
        let t = |s: &str| ts(&format!("2026-11-15T{s}Z"));
        let limit = Some(ChargerTarget::Limit(a(9.0)));
        let write = |current: f64, ttl: i64| {
            ChargerActuation::Write(ChargerWrite {
                current: a(current),
                ttl: SignedDuration::from_mins(ttl),
            })
        };

        assert_eq!(
            c.actuate(Mode::Active, limit, t("17:00:10")),
            write(9.0, 10)
        );
        assert_eq!(
            c.last_write,
            Some(ChargerWriteRecord {
                current: a(9.0),
                at: t("17:00:10"),
                until: t("17:10:10"),
            })
        );
        // Unconfirmed, but not presumed lost yet.
        assert_eq!(
            c.actuate(Mode::Active, limit, t("17:01:00")),
            ChargerActuation::None
        );
        // Confirmed by a poll: no retry, only the refresh at half the TTL.
        let mut r = reading("2026-11-15T17:00:40Z", ChargerMode::Charging, 2.1);
        r.dynamic_current = Some(a(9.0));
        c.on_reading(r);
        assert_eq!(
            c.actuate(Mode::Active, limit, t("17:03:00")),
            ChargerActuation::None
        );
        c.reading.as_mut().unwrap().at = t("17:05:00");
        assert_eq!(
            c.actuate(Mode::Active, limit, t("17:05:10")),
            write(9.0, 10)
        );
        // Unconfirmed after `min_change_interval`: presumed lost, retried.
        c.reading.as_mut().unwrap().at = t("17:06:00");
        assert_eq!(
            c.actuate(Mode::Active, limit, t("17:07:00")),
            ChargerActuation::None,
            "the 17:06 poll still shows 9 A"
        );
        c.reading.as_mut().unwrap().dynamic_current = None;
        assert_eq!(
            c.actuate(Mode::Active, limit, t("17:07:10")),
            write(9.0, 10)
        );
        // A different target is written at once; the old one is still "ours".
        let seven = Some(ChargerTarget::Limit(a(7.0)));
        assert_eq!(
            c.actuate(Mode::Active, seven, t("17:07:20")),
            write(7.0, 10)
        );
        assert_eq!(c.previous_write, Some(a(9.0)));
        // No target: release with the charger's maximum and a short TTL.
        assert_eq!(c.actuate(Mode::Active, None, t("17:07:30")), write(32.0, 1));
        assert_eq!(c.last_write, None);
        assert_eq!(c.previous_write, Some(a(7.0)));
        assert_eq!(
            c.actuate(Mode::Active, None, t("17:07:40")),
            ChargerActuation::None
        );
        // An expired limit needs no release, only forgetting.
        c.last_write = Some(ChargerWriteRecord {
            current: a(7.0),
            at: t("16:00:00"),
            until: t("16:10:00"),
        });
        assert_eq!(
            c.actuate(Mode::Active, None, t("17:07:50")),
            ChargerActuation::Forget
        );
        // Off writes nothing.
        assert_eq!(
            c.actuate(Mode::Off, limit, t("17:08:00")),
            ChargerActuation::None
        );
    }

    #[test]
    fn nothing_is_written_without_a_reachable_charger() {
        let mut c = Charger::new(ChargerConfig::default());
        let limit = Some(ChargerTarget::Pause);
        let now = ts("2026-11-15T17:00:00Z");
        assert_eq!(c.actuate(Mode::Active, limit, now), ChargerActuation::None);
        c.on_reading(reading("2026-11-15T16:50:00Z", ChargerMode::Charging, 2.3));
        assert_eq!(
            c.actuate(Mode::Active, limit, now),
            ChargerActuation::None,
            "stale"
        );
    }

    #[test]
    fn unplugging_or_an_override_forgets_our_limit_without_writing() {
        let mut c = charging_at("2026-11-15T17:00:00Z");
        let limit = Some(ChargerTarget::Limit(a(9.0)));
        let now = ts("2026-11-15T17:00:10Z");
        c.actuate(Mode::Active, limit, now);
        c.on_reading(reading(
            "2026-11-15T17:00:20Z",
            ChargerMode::Disconnected,
            0.0,
        ));
        assert_eq!(c.actuate(Mode::Active, None, now), ChargerActuation::Forget);
        assert_eq!(c.previous_write, Some(a(9.0)));
        assert_eq!(c.actuate(Mode::Active, None, now), ChargerActuation::None);

        let mut c = charging_at("2026-11-15T17:00:00Z");
        c.actuate(Mode::Observe, limit, now);
        c.manual = Some(ChargerOverride {
            current: a(8.0),
            until: ts("2026-11-15T19:00:00Z"),
        });
        assert_eq!(c.actuate(Mode::Observe, limit, now), ChargerActuation::None);
        assert_eq!(c.last_would_write, None);
    }

    #[test]
    fn observe_reports_each_change_once() {
        let mut c = charging_at("2026-11-15T17:00:00Z");
        let now = ts("2026-11-15T17:00:10Z");
        let limit = Some(ChargerTarget::Limit(a(9.0)));
        let would = |current: f64, ttl: i64| {
            ChargerActuation::WouldWrite(ChargerWrite {
                current: a(current),
                ttl: SignedDuration::from_mins(ttl),
            })
        };
        assert_eq!(c.actuate(Mode::Observe, None, now), ChargerActuation::None);
        assert_eq!(c.actuate(Mode::Observe, limit, now), would(9.0, 10));
        assert_eq!(c.actuate(Mode::Observe, limit, now), ChargerActuation::None);
        assert_eq!(
            c.actuate(Mode::Observe, Some(ChargerTarget::Pause), now),
            would(0.0, 10)
        );
        assert_eq!(c.actuate(Mode::Observe, None, now), would(32.0, 1));
        assert_eq!(c.last_write, None, "observe never writes");
    }

    #[test]
    fn status_json() {
        let mut c = Charger::new(ChargerConfig::default());
        let now = ts("2026-11-15T17:00:10Z");
        assert_eq!(
            serde_json::to_string(&c.status(now, None)).unwrap(),
            r#"{"freshness":"no_data","available":false,"reading":null,"limit":null,"shed_allowed":true,"override_until":null}"#
        );
        c.last_write = Some(ChargerWriteRecord {
            current: a(10.0),
            at: ts("2026-11-15T16:59:00Z"),
            until: ts("2026-11-15T17:09:00Z"),
        });
        let mut r = reading("2026-11-15T17:00:00Z", ChargerMode::Charging, 2.3);
        r.dynamic_current = Some(Ampere::new(10.0));
        assert_eq!(c.on_reading(r), None, "our own limit");
        let limit = Some(ChargerTarget::Limit(a(10.0)));
        insta::assert_snapshot!(serde_json::to_string_pretty(&c.status(now, limit)).unwrap());
    }
}
