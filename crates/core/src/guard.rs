//! The peak guard: decides which zones to shed so the running hour stays under the limit.
//!
//! Each evaluation:
//! 1. Zones that may no longer be shed (switched off in HomeKit, user override, guard off)
//!    are released immediately.
//! 2. With a stale meter nothing new is shed and shed zones are released one per stagger.
//! 3. The projection is reduced by a **credit** for shed zones whose reduction the meter
//!    cannot show: a zone still drawing power (always the case in observe mode, where nothing
//!    is really written) is credited its whole saving since it was shed, `load × (hour end −
//!    shed time)`; a zone that really switched off is credited `load × remaining` until
//!    `settle` has passed (the meter's moving average needs time to fall). Without this the
//!    guard would keep shedding more zones.
//! 4. Above the limit, eligible zones are shed in priority order (**lower number first**)
//!    until their expected reduction `load × remaining_fraction` covers the excess. If even
//!    all of them cannot, they are all shed and `LimitUnreachable` is reported.
//! 5. Below the limit, the most recently shed zone is released once it has been shed for
//!    `min_shed_duration`, the projection *with it back on* stays below
//!    `limit − release_margin`, and `restore_stagger` has passed since the last release.
//!
//! The EV charger (PLAN.md §9) comes before the floors. Above the limit its current is
//! lowered to what the excess needs (whole amps, down to `min_current`, or a pause if
//! allowed), at most once per `min_change_interval`; floors are shed only for what the
//! charger can't cover even at its floor. It is raised again only once no floor is shed, by
//! at most `max_raise_step` amps at a time, and released when it reaches the ceiling. Its
//! credit works like a zone's: while the car still draws more than its limit allows (observe
//! mode, or before the next poll shows the change), the whole saving to the end of the hour
//! is credited; once it shows, only for `settle`.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

use crate::charger::{Charger, ChargerMode, ChargerReading, ChargerTarget};
use crate::device::Device;
use crate::energy::{Freshness, MeterSnapshot};
use crate::floor::Floor;
use crate::ids::DeviceId;
use crate::peaks::HourLimit;
use crate::time::HourStart;
use crate::units::{Ampere, Kw, Kwh};

/// Guard tuning.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardConfig {
    /// Hysteresis: release only below `limit − release_margin`.
    pub release_margin: Kwh,
    /// At most one staggered release per this interval.
    pub restore_stagger: SignedDuration,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            release_margin: Kwh::new(0.3),
            restore_stagger: SignedDuration::from_mins(2),
        }
    }
}

/// A zone the guard has shed.
#[derive(Debug, Clone, PartialEq)]
pub struct Shed {
    /// The floor.
    pub device: DeviceId,
    /// When it was shed.
    pub since: Timestamp,
    /// Its load estimate when shed; the expected reduction and comeback load.
    pub load: Kw,
    /// Why it was shed.
    pub reason: String,
}

/// A car drawing at most this much above its limit is taken to have followed it.
const EFFECT_TOLERANCE: Kw = Kw::new(0.3);

/// The charger while the guard limits it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChargerShed {
    /// The charger.
    pub device: DeviceId,
    /// The limit in force.
    pub target: ChargerTarget,
    /// When the guard first limited it.
    pub since: Timestamp,
    /// When the limit last changed.
    pub changed: Timestamp,
    /// The drop in the car's draw expected from the last change (negative for a raise).
    pub step: Kw,
    /// Why.
    pub reason: String,
}

/// The guard's overall state, for status and HomeKit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardStatus {
    /// Nothing shed.
    #[default]
    Idle,
    /// Some zones shed, limit reachable.
    Shedding,
    /// Shedding every eligible zone is not enough this hour.
    LimitUnreachable,
    /// No fresh meter data; not shedding.
    MeterStale,
    /// Mode is off.
    Disabled,
}

impl GuardStatus {
    /// Every state, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Idle,
        Self::Shedding,
        Self::LimitUnreachable,
        Self::MeterStale,
        Self::Disabled,
    ];

    /// The wire name, as in JSON (`idle`, `shedding`, `limit_unreachable`, …).
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Shedding => "shedding",
            Self::LimitUnreachable => "limit_unreachable",
            Self::MeterStale => "meter_stale",
            Self::Disabled => "disabled",
        }
    }

    /// Parses a wire name.
    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|g| g.as_str() == s)
    }
}

/// Why a zone was released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseReason {
    /// The projection is comfortably below the limit.
    BelowLimit,
    /// No fresh meter data.
    MeterStale,
    /// Shedding was switched off for the zone, or the user overrode it.
    NotSheddable,
    /// The guard was turned off.
    GuardOff,
    /// The car was unplugged (which clears the charger's limit by itself).
    CarDisconnected,
    /// No fresh reading from the charger, or it is offline.
    ChargerUnavailable,
}

/// Something the guard did, for the event log.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum GuardEvent {
    /// A floor was shed.
    Shed {
        /// The floor.
        device: DeviceId,
        /// Its load estimate.
        load: Kw,
        /// Projection (after credits) that triggered it.
        projected: Kwh,
        /// Effective limit.
        limit: Kwh,
    },
    /// A floor was released.
    Release {
        /// The floor.
        device: DeviceId,
        /// Why.
        reason: ReleaseReason,
    },
    /// The charger's limit was set or changed (0 A is a pause).
    ChargerLimit {
        /// The charger.
        device: DeviceId,
        /// The new limit.
        current: Ampere,
        /// The drop in the car's draw this is expected to give (negative for a raise).
        saving: Kw,
        /// Projection (after credits) when it was decided.
        projected: Kwh,
        /// Effective limit.
        limit: Kwh,
    },
    /// The charger's limit was removed.
    ChargerRelease {
        /// The charger.
        device: DeviceId,
        /// Why.
        reason: ReleaseReason,
    },
    /// Even shedding every eligible zone cannot meet the limit.
    LimitUnreachable {
        /// Projection (after credits).
        projected: Kwh,
        /// Effective limit.
        limit: Kwh,
        /// What shedding everything eligible would save.
        available: Kwh,
    },
}

/// What the guard looks at.
#[derive(Debug, Clone, Copy)]
pub struct GuardInput<'a> {
    /// The current instant.
    pub now: Timestamp,
    /// The running hour.
    pub meter: &'a MeterSnapshot,
    /// The running hour's limit.
    pub limit: &'a HourLimit,
    /// All devices.
    pub devices: &'a BTreeMap<DeviceId, Device>,
    /// False when the mode is `Off`.
    pub enabled: bool,
}

impl<'a> GuardInput<'a> {
    fn floor(&self, id: &DeviceId) -> Option<&'a Floor> {
        self.devices.get(id).and_then(Device::as_floor)
    }

    fn floors(&self) -> impl Iterator<Item = &'a Floor> {
        self.devices.values().filter_map(Device::as_floor)
    }

    /// The first charger (the guard handles one; PLAN.md §11 D2 generalises it).
    fn charger(&self) -> Option<&'a Charger> {
        self.devices.values().find_map(Device::as_charger)
    }
}

/// The guard's mutable state. Owned by the engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GuardState {
    /// Shed zones, in the order they were shed.
    pub shed: Vec<Shed>,
    /// When the last staggered release happened.
    pub last_release: Option<Timestamp>,
    /// Overall status after the last evaluation.
    pub status: GuardStatus,
    /// Savings of zones released while still drawing (observe mode), for the hour they
    /// belong to. The meter never saw them, so they stay credited until the hour ends.
    pub banked: Option<(HourStart, Kwh)>,
    /// The charger, while limited.
    pub charger: Option<ChargerShed>,
    /// Pauses of the charger in an hour.
    pub pauses: Option<(HourStart, u8)>,
}

impl GuardState {
    /// Whether `zone` is currently shed.
    pub fn is_shed(&self, zone: &DeviceId) -> bool {
        self.shed.iter().any(|s| &s.device == zone)
    }

    /// Re-evaluates the guard and returns what changed.
    pub fn update(&mut self, cfg: &GuardConfig, input: &GuardInput<'_>) -> Vec<GuardEvent> {
        let now = input.now;
        let hour = input.meter.hour;
        let mut events = Vec::new();
        if self.banked.is_some_and(|(h, _)| h != hour) {
            self.banked = None;
        }

        let reason = if input.enabled {
            ReleaseReason::NotSheddable
        } else {
            ReleaseReason::GuardOff
        };
        let (keep, dropped): (Vec<Shed>, Vec<Shed>) =
            std::mem::take(&mut self.shed).into_iter().partition(|s| {
                input.enabled && input.floor(&s.device).is_some_and(|z| z.sheddable(now))
            });
        self.shed = keep;
        for s in dropped {
            self.bank(input, &s);
            events.push(GuardEvent::Release {
                device: s.device,
                reason,
            });
        }
        if self.charger.is_some()
            && let Some(reason) = Self::charger_drop(input, reason)
        {
            self.release_charger(input, reason, &mut events);
        }
        if !input.enabled {
            self.status = GuardStatus::Disabled;
            return events;
        }

        let (Freshness::Fresh, Some(raw)) = (input.meter.freshness, input.meter.projected) else {
            self.status = GuardStatus::MeterStale;
            self.release_staggered(cfg, input, ReleaseReason::MeterStale, &mut events);
            return events;
        };

        let remaining = hour.remaining_fraction(now);
        let credit: Kwh = self
            .shed
            .iter()
            .map(|s| {
                let floor = input.floor(&s.device);
                let drawing = floor.is_some_and(Floor::is_drawing);
                let settle = floor.map_or(SignedDuration::ZERO, |f| f.config.settings.settle);
                if drawing {
                    // Nothing of the shed shows in the meter (observe mode, or a thermostat
                    // that did not react): credit the whole saving since the shed.
                    s.load * hour.end().duration_since(s.since.max(hour.start()))
                } else if now.duration_since(s.since) < settle {
                    // Really off, but the moving average has not caught up yet.
                    s.load.for_one_hour() * remaining
                } else {
                    Kwh::ZERO
                }
            })
            .sum();
        let banked = self.banked.map_or(Kwh::ZERO, |(_, k)| k);
        let projected = raw - credit - self.charger_credit(input, remaining) - banked;
        let limit = input.limit.effective;

        if projected > limit {
            self.shed_more(input, projected, limit, remaining, &mut events);
        } else if let Some(last) = self.shed.last() {
            let comeback = last.load.for_one_hour() * remaining;
            let min_shed = input.floor(&last.device).map_or(SignedDuration::ZERO, |f| {
                f.config.settings.min_shed_duration
            });
            if now.duration_since(last.since) >= min_shed
                && projected + comeback < limit - cfg.release_margin
            {
                self.release_staggered(cfg, input, ReleaseReason::BelowLimit, &mut events);
            }
            self.status = self.settled_status();
        } else if self.charger.is_some() {
            self.raise_charger(cfg, input, projected, limit, &mut events);
            self.status = self.settled_status();
        } else {
            self.status = GuardStatus::Idle;
        }
        events
    }

    fn shed_more(
        &mut self,
        input: &GuardInput<'_>,
        projected: Kwh,
        limit: Kwh,
        remaining: f64,
        events: &mut Vec<GuardEvent>,
    ) {
        let now = input.now;
        let charger = self.limit_charger(input, projected, limit, events);
        let mut candidates: Vec<&Floor> = input
            .floors()
            .filter(|z| z.sheddable(now) && !self.is_shed(z.id()) && z.is_drawing())
            .collect();
        candidates.sort_by_key(|z| (z.config.priority, z.id().clone()));
        let reduction = |z: &Floor| z.load().for_one_hour() * remaining;
        let available = charger + candidates.iter().map(|z| reduction(z)).sum::<Kwh>();
        let mut excess = projected - limit - charger;
        let unreachable = available < projected - limit;
        for z in candidates {
            if excess <= Kwh::ZERO {
                break;
            }
            excess -= reduction(z);
            self.shed.push(Shed {
                device: z.id().clone(),
                since: now,
                load: z.load(),
                reason: format!("projected {projected:.2} > limit {limit:.2}"),
            });
            events.push(GuardEvent::Shed {
                device: z.id().clone(),
                load: z.load(),
                projected,
                limit,
            });
        }
        if unreachable {
            if self.status != GuardStatus::LimitUnreachable {
                events.push(GuardEvent::LimitUnreachable {
                    projected,
                    limit,
                    available,
                });
            }
            self.status = GuardStatus::LimitUnreachable;
        } else {
            self.status = self.settled_status();
        }
    }

    fn release_staggered(
        &mut self,
        cfg: &GuardConfig,
        input: &GuardInput<'_>,
        reason: ReleaseReason,
        events: &mut Vec<GuardEvent>,
    ) {
        let now = input.now;
        if self
            .last_release
            .is_some_and(|t| now.duration_since(t) < cfg.restore_stagger)
        {
            return;
        }
        if let Some(s) = self.shed.pop() {
            self.last_release = Some(now);
            self.bank(input, &s);
            events.push(GuardEvent::Release {
                device: s.device,
                reason,
            });
        } else if self.charger.is_some() {
            self.last_release = Some(now);
            self.release_charger(input, reason, events);
        }
    }

    /// Banks the saving of a zone released while still drawing.
    fn bank(&mut self, input: &GuardInput<'_>, s: &Shed) {
        let drawing = input.floor(&s.device).is_some_and(Floor::is_drawing);
        if drawing {
            let hour = input.meter.hour;
            self.add_banked(
                hour,
                s.load * input.now.duration_since(s.since.max(hour.start())),
            );
        }
    }

    fn add_banked(&mut self, hour: HourStart, saved: Kwh) {
        let total = self.banked.map_or(Kwh::ZERO, |(_, k)| k) + saved.max(Kwh::ZERO);
        self.banked = Some((hour, total));
    }

    /// The charger and its latest reading, if both exist.
    fn ev<'a>(input: &GuardInput<'a>) -> Option<(&'a Charger, ChargerReading)> {
        input.charger().and_then(|c| c.reading.map(|r| (c, r)))
    }

    /// Why a limited charger must be released now, if it must. `off_reason` applies when
    /// the guard is off or limiting is no longer allowed.
    fn charger_drop(input: &GuardInput<'_>, off_reason: ReleaseReason) -> Option<ReleaseReason> {
        let now = input.now;
        match Self::ev(input) {
            _ if !input.enabled => Some(off_reason),
            // Just restarted: no poll yet. Keep our limit while it is still in force.
            None if input.charger().is_some_and(|c| {
                c.reading.is_none() && c.last_write.is_some_and(|w| w.until > now)
            }) =>
            {
                None
            }
            None if input.charger().is_some() => Some(ReleaseReason::ChargerUnavailable),
            None => Some(ReleaseReason::NotSheddable),
            Some((c, _)) if !c.sheddable(now) => Some(off_reason),
            Some((_, r)) if !r.mode.car_connected() => Some(ReleaseReason::CarDisconnected),
            Some((c, _)) if !c.available(now) => Some(ReleaseReason::ChargerUnavailable),
            Some(_) => None,
        }
    }

    fn release_charger(
        &mut self,
        input: &GuardInput<'_>,
        reason: ReleaseReason,
        events: &mut Vec<GuardEvent>,
    ) {
        self.bank_charger(input);
        let released = self.charger.take().map(|s| GuardEvent::ChargerRelease {
            device: s.device,
            reason,
        });
        events.extend(released);
    }

    /// Credit for the charger's limit while the meter can't show it yet (see the module docs).
    fn charger_credit(&self, input: &GuardInput<'_>, remaining: f64) -> Kwh {
        let (Some(s), Some((c, r))) = (&self.charger, Self::ev(input)) else {
            return Kwh::ZERO;
        };
        let hour = input.meter.hour;
        if !effective(c, &r, s) {
            over_limit(c, &r, s) * hour.end().duration_since(s.changed.max(hour.start()))
        } else if input.now.duration_since(s.changed) < c.config.settle {
            s.step.for_one_hour() * remaining
        } else {
            Kwh::ZERO
        }
    }

    /// Banks what the limit saved since its last change if the meter never saw it (the car
    /// still draws more than the limit allows), before the limit changes or goes.
    fn bank_charger(&mut self, input: &GuardInput<'_>) {
        if let (Some(s), Some((c, r))) = (&self.charger, Self::ev(input))
            && !effective(c, &r, s)
        {
            let hour = input.meter.hour;
            let saved =
                over_limit(c, &r, s) * input.now.duration_since(s.changed.max(hour.start()));
            self.add_banked(hour, saved);
        }
    }

    /// Lowers the charger's limit if the excess needs it and the charger may change, and
    /// returns what the charger can save by the end of the hour at its floor (counted
    /// against the excess even while a change has to wait).
    fn limit_charger(
        &mut self,
        input: &GuardInput<'_>,
        projected: Kwh,
        limit: Kwh,
        events: &mut Vec<GuardEvent>,
    ) -> Kwh {
        let now = input.now;
        let hour = input.meter.hour;
        let Some((c, r)) = Self::ev(input) else {
            return Kwh::ZERO;
        };
        let limited = self.charger.clone();
        let charging = limited.is_some()
            || (r.mode == ChargerMode::Charging && r.power > c.config.charging_threshold);
        if !(charging && c.available(now) && c.sheddable(now)) {
            return Kwh::ZERO;
        }
        let level = limited.as_ref().map_or(c.ceiling(), |s| s.target.current());
        let est = r.power.min(c.power_at(level));
        let pauses = self
            .pauses
            .filter(|(h, _)| *h == hour)
            .map_or(0, |(_, n)| n);
        let pause_ok = c.config.pause_allowed
            && (pauses < c.config.max_pauses_per_hour || level == Ampere::ZERO);
        let floor = if pause_ok {
            Ampere::ZERO
        } else {
            c.config.min_current
        };
        let saving_at = |current: Ampere| est - est.min(c.power_at(current));
        let left = hour.end().duration_since(now);
        let cover = saving_at(floor) * left;
        let may_change = limited
            .as_ref()
            .is_none_or(|s| now.duration_since(s.changed) >= c.config.min_change_interval);
        if !may_change || cover <= Kwh::ZERO {
            return cover;
        }
        let need = (projected - limit) / left;
        let amps = Ampere::new(((est - need) / c.config.voltage).value().floor());
        let target = if amps >= c.config.min_current {
            ChargerTarget::Limit(amps)
        } else if pause_ok {
            ChargerTarget::Pause
        } else {
            ChargerTarget::Limit(c.config.min_current)
        };
        // Always lower than `level`: a positive `cover` means the car draws more than the
        // floor allows, so the floor is below `level`, and `amps` (rounded down from less than
        // the car draws) is too.
        let saving = saving_at(target.current());
        self.bank_charger(input);
        if target == ChargerTarget::Pause {
            self.pauses = Some((hour, pauses + 1));
        }
        self.charger = Some(ChargerShed {
            device: c.id().clone(),
            target,
            since: limited.map_or(now, |s| s.since),
            changed: now,
            step: saving,
            reason: format!("projected {projected:.2} > limit {limit:.2}"),
        });
        events.push(GuardEvent::ChargerLimit {
            device: c.id().clone(),
            current: target.current(),
            saving,
            projected,
            limit,
        });
        cover
    }

    /// Raises (or releases) the charger's limit if the projection with the extra draw stays
    /// below `limit − release_margin`.
    fn raise_charger(
        &mut self,
        cfg: &GuardConfig,
        input: &GuardInput<'_>,
        projected: Kwh,
        limit: Kwh,
        events: &mut Vec<GuardEvent>,
    ) {
        let now = input.now;
        let (Some(s), Some((c, r))) = (self.charger.clone(), Self::ev(input)) else {
            return;
        };
        let paused = s.target == ChargerTarget::Pause;
        let wait = if paused {
            c.config.min_pause.max(c.config.min_change_interval)
        } else {
            c.config.min_change_interval
        };
        // A raise is a release in steps: it waits like one, so the meter shows the last
        // release before the next comes back.
        let staggered = self
            .last_release
            .is_some_and(|t| now.duration_since(t) < cfg.restore_stagger);
        if now.duration_since(s.changed) < wait || staggered {
            return;
        }
        let left = input.meter.hour.end().duration_since(now);
        let ceiling = c.ceiling();
        let draw = |current: Ampere| demand(c, &r, &s).min(c.power_at(current));
        let est = draw(s.target.current());
        let from = if paused {
            c.config.min_current.value() - 1.0
        } else {
            s.target.current().value()
        };
        let room = limit - cfg.release_margin - projected;
        let Some(next) = (1..=c.config.max_raise_step)
            .rev()
            .map(|k| Ampere::new((from + f64::from(k)).min(ceiling.value())))
            .find(|&l| (draw(l) - est) * left < room)
        else {
            return;
        };
        if next >= ceiling {
            self.last_release = Some(now);
            self.release_charger(input, ReleaseReason::BelowLimit, events);
            return;
        }
        self.last_release = Some(now);
        let step = est - draw(next);
        self.bank_charger(input);
        self.charger = Some(ChargerShed {
            device: c.id().clone(),
            target: ChargerTarget::Limit(next),
            since: s.since,
            changed: now,
            step,
            reason: format!("projected {projected:.2} leaves room under {limit:.2}"),
        });
        events.push(GuardEvent::ChargerLimit {
            device: c.id().clone(),
            current: next,
            saving: step,
            projected,
            limit,
        });
    }

    fn settled_status(&self) -> GuardStatus {
        if self.shed.is_empty() && self.charger.is_none() {
            GuardStatus::Idle
        } else {
            GuardStatus::Shedding
        }
    }
}

/// Whether the car's draw already follows the limit: a poll after the change shows it at
/// or below what the limit allows.
fn effective(c: &Charger, r: &ChargerReading, s: &ChargerShed) -> bool {
    r.at > s.changed && r.power <= c.power_at(s.target.current()) + EFFECT_TOLERANCE
}

/// How much more the car draws than its limit allows (what the meter still shows of it).
fn over_limit(c: &Charger, r: &ChargerReading, s: &ChargerShed) -> Kw {
    (r.power - c.power_at(s.target.current())).max(Kw::ZERO)
}

/// What the car would draw without the limit. While it draws what the limit allows, the
/// limit holds it back and its wish is unknown: assume as much as the ceiling allows.
/// Otherwise its own draw shows it: more than the limit (the change hasn't shown yet, or
/// observe mode), or less (it takes less than it is offered, e.g. nearly full).
fn demand(c: &Charger, r: &ChargerReading, s: &ChargerShed) -> Kw {
    let allowed = c.power_at(s.target.current());
    if effective(c, r, s) && r.power + EFFECT_TOLERANCE >= allowed {
        c.power_at(c.ceiling())
    } else {
        r.power
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::energy::Basis;
    use crate::floor::Override;
    use crate::floor::tests::{config, ts};
    use crate::peaks::LimitBasis;
    use crate::units::Celsius;

    const HOUR: &str = "2026-11-15T17:00:00Z";

    fn at(min: i64, sec: i64) -> Timestamp {
        ts(HOUR) + SignedDuration::from_mins(min) + SignedDuration::from_secs(sec)
    }

    fn meter(now: Timestamp, projected: f64) -> MeterSnapshot {
        MeterSnapshot {
            hour: HourStart::containing(now),
            used: Kwh::ZERO,
            basis: Basis::PowerOnly,
            power: Some(Kw::new(projected)),
            projected: Some(Kwh::new(projected)),
            freshness: Freshness::Fresh,
            last_seen: Some(now),
        }
    }

    fn limit(effective: f64) -> HourLimit {
        HourLimit {
            allowed: Kwh::new(effective + 0.3),
            effective: Kwh::new(effective),
            basis: LimitBasis::TierBound,
        }
    }

    /// Zones heating at `kw` each, with a base of 22 °C.
    fn zones(spec: &[(&str, u8, f64)]) -> BTreeMap<DeviceId, Device> {
        spec.iter()
            .map(|&(id, prio, kw)| {
                let mut z = Floor::new(config(id, prio));
                z.base = Some(Celsius::new(22.0));
                z.power = Some((Kw::new(kw), ts(HOUR)));
                (z.id().clone(), Device::Floor(z))
            })
            .collect()
    }

    struct Rig {
        cfg: GuardConfig,
        zones: BTreeMap<DeviceId, Device>,
        state: GuardState,
        limit: HourLimit,
    }

    impl Rig {
        fn new(spec: &[(&str, u8, f64)]) -> Self {
            Self {
                cfg: GuardConfig::default(),
                zones: zones(spec),
                state: GuardState::default(),
                limit: limit(4.7),
            }
        }

        fn zone_mut(&mut self, id: &str) -> &mut Floor {
            self.zones
                .get_mut(&DeviceId::new(id).unwrap())
                .unwrap()
                .as_floor_mut()
                .unwrap()
        }

        fn zone(&self, id: &DeviceId) -> &Floor {
            self.zones[id].as_floor().unwrap()
        }

        fn set_charger(&mut self, c: Option<Charger>) {
            self.zones.retain(|_, d| d.as_charger().is_none());
            if let Some(c) = c {
                self.zones.insert(c.id().clone(), Device::Charger(c));
            }
        }

        fn charger_mut(&mut self) -> &mut Charger {
            self.zones
                .values_mut()
                .find_map(Device::as_charger_mut)
                .unwrap()
        }

        fn step(&mut self, now: Timestamp, projected: f64) -> Vec<GuardEvent> {
            self.step_with(now, &meter(now, projected), true)
        }

        fn step_with(
            &mut self,
            now: Timestamp,
            m: &MeterSnapshot,
            enabled: bool,
        ) -> Vec<GuardEvent> {
            let input = GuardInput {
                now,
                meter: m,
                limit: &self.limit,
                devices: &self.zones,
                enabled,
            };
            self.state.update(&self.cfg, &input)
        }

        fn shed_ids(&self) -> Vec<&str> {
            self.state.shed.iter().map(|s| s.device.as_str()).collect()
        }

        fn stop_drawing(&mut self, id: &str) {
            self.zone_mut(id).power = Some((Kw::new(0.01), ts(HOUR)));
        }
    }

    fn released(events: &[GuardEvent]) -> Vec<(&str, ReleaseReason)> {
        events
            .iter()
            .filter_map(|e| match e {
                GuardEvent::Release { device, reason } => Some((device.as_str(), *reason)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn guard_status_names_round_trip_and_match_json() {
        for g in GuardStatus::ALL {
            assert_eq!(GuardStatus::parse(g.as_str()), Some(g));
            assert_eq!(
                serde_json::to_string(&g).unwrap(),
                format!("\"{}\"", g.as_str())
            );
        }
        assert_eq!(GuardStatus::parse("busy"), None);
    }

    #[test]
    fn default_config() {
        let c = GuardConfig::default();
        assert_eq!(c.release_margin, Kwh::new(0.3));
        assert_eq!(c.restore_stagger, SignedDuration::from_mins(2));
    }

    #[test]
    fn quiet_hour_does_nothing() {
        let mut r = Rig::new(&[("bathroom", 1, 1.5)]);
        assert_eq!(r.step(at(10, 0), 3.0), Vec::<GuardEvent>::new());
        assert_eq!(r.state.status, GuardStatus::Idle);
    }

    #[test]
    fn sheds_lowest_priority_number_first_and_only_as_many_as_needed() {
        let mut r = Rig::new(&[
            ("basement", 6, 1.0),
            ("bathroom", 1, 1.0),
            ("hallway", 3, 1.0),
        ]);
        // At half past, 1 kW shed saves 0.5 kWh; excess 0.8 needs two zones.
        let ev = r.step(at(30, 0), 5.5);
        assert_eq!(r.shed_ids(), ["bathroom", "hallway"]);
        assert_eq!(ev.len(), 2);
        assert_eq!(released(&ev), Vec::<(&str, ReleaseReason)>::new());
        assert!(
            matches!(&ev[0], GuardEvent::Shed { device, load, .. } if device.as_str() == "bathroom" && *load == Kw::new(1.0))
        );
        assert_eq!(r.state.status, GuardStatus::Shedding);
        assert!(r.state.is_shed(&DeviceId::new("bathroom").unwrap()));
        assert!(
            r.state.shed[0]
                .reason
                .starts_with("projected 5.50 kWh > limit 4.70 kWh")
        );
    }

    #[test]
    fn late_spike_needs_more_zones_than_early_spike() {
        let spec = [("a", 1, 1.0), ("b", 2, 1.0), ("c", 3, 1.0), ("d", 4, 1.0)];
        let mut early = Rig::new(&spec);
        early.step(at(5, 0), 5.5);
        let mut late = Rig::new(&spec);
        late.step(at(55, 0), 5.5);
        assert_eq!(early.shed_ids().len(), 1);
        assert_eq!(
            late.shed_ids().len(),
            4,
            "little time left: shed everything"
        );
    }

    #[test]
    fn credit_prevents_shedding_again_before_the_meter_catches_up() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0), ("hallway", 3, 1.0)]);
        r.step(at(30, 0), 5.0);
        assert_eq!(r.shed_ids(), ["bathroom"]);
        // The real meter still shows the old projection, but bathroom's reduction is credited
        // (still drawing, and within the settle window).
        assert_eq!(r.step(at(30, 10), 5.0), Vec::<GuardEvent>::new());
        assert_eq!(r.shed_ids(), ["bathroom"]);
        // Active mode: bathroom stops drawing; after `settle` the meter is trusted again.
        r.stop_drawing("bathroom");
        assert_eq!(r.step(at(31, 0), 4.6), Vec::<GuardEvent>::new());
        assert_eq!(r.shed_ids(), ["bathroom"]);
    }

    #[test]
    fn observe_mode_banks_savings_of_released_zones_until_the_hour_ends() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0)]);
        r.step(at(0, 0), 5.0);
        assert_eq!(r.shed_ids(), ["bathroom"]);
        // Still drawing (nothing was written). Released 30 min later; it virtually saved
        // 0.5 kWh, which the meter never saw.
        assert_eq!(
            released(&r.step(at(30, 0), 3.5)),
            [("bathroom", ReleaseReason::BelowLimit)]
        );
        assert_eq!(
            r.state.banked,
            Some((HourStart::containing(at(0, 0)), Kwh::new(0.5)))
        );
        assert!(
            r.step(at(31, 0), 5.1).is_empty(),
            "banked 0.5 keeps 5.1 under the limit"
        );
        // A new hour starts from scratch.
        r.step(at(60, 0), 1.0);
        assert_eq!(r.state.banked, None);
        // A zone that really switched off banks nothing.
        r.step(at(61, 0), 5.0);
        r.stop_drawing("bathroom");
        r.step(at(70, 0), 1.0);
        assert_eq!(r.state.banked, None);
    }

    #[test]
    fn idle_zones_are_not_shed() {
        let mut r = Rig::new(&[("bathroom", 1, 0.01), ("hallway", 3, 1.0)]);
        r.step(at(30, 0), 5.0);
        assert_eq!(r.shed_ids(), ["hallway"]);
    }

    #[test]
    fn unreachable_limit_sheds_everything_and_reports_once() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0), ("hallway", 3, 0.5)]);
        let ev = r.step(at(30, 0), 9.0);
        assert_eq!(r.shed_ids(), ["bathroom", "hallway"]);
        assert!(
            matches!(ev.last(), Some(GuardEvent::LimitUnreachable { available, .. }) if (available.value() - 0.75).abs() < 1e-9)
        );
        assert_eq!(r.state.status, GuardStatus::LimitUnreachable);
        // Still over (e.g. EV charging), nothing left to shed: no repeated report.
        let ev = r.step(at(30, 10), 9.0 + 0.75);
        assert_eq!(ev, Vec::<GuardEvent>::new());
        assert_eq!(r.state.status, GuardStatus::LimitUnreachable);
    }

    #[test]
    fn release_waits_for_hysteresis_minimum_duration_and_stagger() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0), ("hallway", 3, 1.0)]);
        r.step(at(10, 0), 6.5);
        assert_eq!(r.shed_ids(), ["bathroom", "hallway"]);
        r.stop_drawing("bathroom");
        r.stop_drawing("hallway");
        // Well below the limit, but not shed long enough yet.
        assert_eq!(r.step(at(12, 0), 2.0), Vec::<GuardEvent>::new());
        // Long enough, but bringing hallway back would exceed limit − margin.
        assert_eq!(r.step(at(16, 0), 4.0), Vec::<GuardEvent>::new());
        assert_eq!(r.state.status, GuardStatus::Shedding);
        // Comfortable: release the most recently shed zone first.
        assert_eq!(
            released(&r.step(at(16, 0), 2.0)),
            [("hallway", ReleaseReason::BelowLimit)]
        );
        // The next release waits for the stagger.
        assert_eq!(r.step(at(17, 0), 2.0), Vec::<GuardEvent>::new());
        assert_eq!(
            released(&r.step(at(18, 0), 2.0)),
            [("bathroom", ReleaseReason::BelowLimit)]
        );
        assert_eq!(r.state.status, GuardStatus::Idle);
        assert_eq!(r.step(at(20, 0), 2.0), Vec::<GuardEvent>::new());
    }

    #[test]
    fn hour_rollover_does_not_force_a_release() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0)]);
        r.step(at(50, 0), 5.0);
        r.stop_drawing("bathroom");
        // New hour, load still high: the zone simply stays shed.
        let next = at(60, 10);
        assert_eq!(r.step(next, 4.6), Vec::<GuardEvent>::new());
        assert_eq!(r.shed_ids(), ["bathroom"]);
    }

    #[test]
    fn stale_meter_releases_staggered_and_sheds_nothing() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0), ("hallway", 3, 1.0)]);
        r.step(at(30, 0), 6.0);
        assert_eq!(r.shed_ids(), ["bathroom", "hallway"]);
        let mut stale = meter(at(31, 0), 9.0);
        stale.freshness = Freshness::Stale;
        let ev = r.step_with(at(31, 0), &stale, true);
        assert_eq!(released(&ev), [("hallway", ReleaseReason::MeterStale)]);
        assert_eq!(r.state.status, GuardStatus::MeterStale);
        assert_eq!(
            r.step_with(at(32, 0), &stale, true),
            Vec::<GuardEvent>::new()
        );
        stale.freshness = Freshness::NoData;
        assert_eq!(
            released(&r.step_with(at(33, 0), &stale, true)),
            [("bathroom", ReleaseReason::MeterStale)]
        );
    }

    #[test]
    fn override_or_disabled_shedding_releases_immediately() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0), ("hallway", 3, 1.0)]);
        r.step(at(30, 0), 6.0);
        r.zone_mut("hallway").manual = Some(Override {
            value: Celsius::new(25.0),
            until: at(150, 0),
        });
        r.zone_mut("bathroom").shed_allowed_override = Some(false);
        let ev = r.step(at(30, 10), 6.0);
        assert_eq!(
            released(&ev),
            [
                ("bathroom", ReleaseReason::NotSheddable),
                ("hallway", ReleaseReason::NotSheddable)
            ]
        );
        assert_eq!(r.state.shed, Vec::<Shed>::new());
    }

    #[test]
    fn unknown_zone_is_released() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0)]);
        r.state.shed.push(Shed {
            device: DeviceId::new("removed").unwrap(),
            since: at(0, 0),
            load: Kw::new(1.0),
            reason: String::new(),
        });
        assert_eq!(
            released(&r.step(at(1, 0), 1.0)),
            [("removed", ReleaseReason::NotSheddable)]
        );
    }

    #[test]
    fn turning_the_guard_off_releases_everything_at_once() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0), ("hallway", 3, 1.0)]);
        r.step(at(30, 0), 6.0);
        let m = meter(at(31, 0), 6.0);
        let ev = r.step_with(at(31, 0), &m, false);
        assert_eq!(
            released(&ev),
            [
                ("bathroom", ReleaseReason::GuardOff),
                ("hallway", ReleaseReason::GuardOff)
            ]
        );
        assert_eq!(r.state.status, GuardStatus::Disabled);
    }

    proptest! {
        /// Zones that may not be shed are never in the shed set, whatever the load does.
        #[test]
        fn never_sheds_a_protected_zone(
            zones in prop::collection::vec((any::<bool>(), any::<bool>(), 0.0f64..3.0, 0u8..10), 1..6),
            loads in prop::collection::vec(0.0f64..15.0, 1..40),
        ) {
            let spec: Vec<(String, u8, f64)> = zones
                .iter()
                .enumerate()
                .map(|(i, &(_, _, kw, prio))| (format!("z{i}"), prio, kw))
                .collect();
            let spec_ref: Vec<(&str, u8, f64)> = spec.iter().map(|(s, p, k)| (s.as_str(), *p, *k)).collect();
            let mut r = Rig::new(&spec_ref);
            for (i, &(allowed, overridden, _, _)) in zones.iter().enumerate() {
                let z = r.zone_mut(&format!("z{i}"));
                z.shed_allowed_override = Some(allowed);
                if overridden {
                    z.manual = Some(Override { value: Celsius::new(23.0), until: at(600, 0) });
                }
            }
            for (i, load) in loads.iter().enumerate() {
                let now = at(0, 0) + SignedDuration::from_secs(i64::try_from(i).unwrap() * 30);
                r.step(now, *load);
                for s in &r.state.shed {
                    let z = r.zone(&s.device);
                    prop_assert!(z.shed_allowed() && z.active_override(now).is_none());
                }
            }
        }
    }

    // ---- charger ----

    use crate::charger::{ChargerConfig, ChargerWriteRecord};

    /// A charger whose car draws `kw` at the latest poll (`at`).
    fn charging(cfg: ChargerConfig, at: Timestamp, kw: f64) -> Charger {
        let mut c = Charger::new(cfg);
        c.on_reading(ChargerReading {
            at,
            mode: ChargerMode::Charging,
            power: Kw::new(kw),
            session: Kwh::ZERO,
            dynamic_current: None,
            max_current: Some(Ampere::new(16.0)),
            offered: Ampere::new(16.0),
            connected: true,
        });
        c
    }

    fn poll(r: &mut Rig, at: Timestamp, kw: f64) {
        let c = r.charger_mut();
        let mut reading = c.reading.unwrap();
        reading.at = at;
        reading.power = Kw::new(kw);
        c.on_reading(reading);
    }

    fn charger_events(events: &[GuardEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|e| match e {
                GuardEvent::ChargerLimit { current, .. } => Some(format!("limit {current}")),
                GuardEvent::ChargerRelease { reason, .. } => Some(format!("release {reason:?}")),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_stale_meter_releases_the_floors_first_and_the_charger_last() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0)]);
        r.set_charger(Some(charging(ChargerConfig::default(), at(29, 50), 3.68)));
        r.step(at(30, 0), 9.0);
        assert_eq!(r.shed_ids(), ["bathroom"]);
        assert_eq!(
            r.state.charger.as_ref().unwrap().target,
            ChargerTarget::Limit(Ampere::new(6.0))
        );
        let mut stale = meter(at(31, 0), 9.0);
        stale.freshness = Freshness::Stale;
        let ev = r.step_with(at(31, 0), &stale, true);
        assert_eq!(released(&ev), [("bathroom", ReleaseReason::MeterStale)]);
        poll(&mut r, at(32, 50), 3.68);
        assert_eq!(
            charger_events(&r.step_with(at(33, 0), &stale, true)),
            ["release MeterStale"]
        );
        assert_eq!(r.state.status, GuardStatus::MeterStale);
    }

    #[test]
    fn a_charger_without_readings_is_kept_only_while_our_limit_is_in_force() {
        let shed = ChargerShed {
            device: DeviceId::new("car").unwrap(),
            target: ChargerTarget::Limit(Ampere::new(8.0)),
            since: at(0, 0),
            changed: at(0, 0),
            step: Kw::ZERO,
            reason: String::new(),
        };
        let mut r = Rig::new(&[]);
        let mut c = Charger::new(ChargerConfig::default());
        c.last_write = Some(ChargerWriteRecord {
            current: Ampere::new(8.0),
            at: at(0, 0),
            until: at(10, 0),
        });
        r.set_charger(Some(c));
        r.state.charger = Some(shed.clone());
        // Just restarted, no poll yet: kept, and nothing to decide about it.
        assert_eq!(r.step(at(1, 0), 1.0), Vec::<GuardEvent>::new());
        assert!(r.state.charger.is_some());
        // Our limit expired without a poll: the charger is gone.
        assert_eq!(
            charger_events(&r.step(at(10, 0), 1.0)),
            ["release ChargerUnavailable"]
        );
        // No charger configured any more.
        r.set_charger(None);
        r.state.charger = Some(shed);
        assert_eq!(
            charger_events(&r.step(at(11, 0), 1.0)),
            ["release NotSheddable"]
        );
    }

    #[test]
    fn pauses_are_limited_per_hour() {
        let cfg = ChargerConfig {
            pause_allowed: true,
            max_pauses_per_hour: 1,
            min_pause: SignedDuration::from_mins(2),
            ..ChargerConfig::default()
        };
        let mut r = Rig::new(&[]);
        r.set_charger(Some(charging(cfg, at(4, 50), 3.68)));
        assert_eq!(charger_events(&r.step(at(5, 0), 8.0)), ["limit 0 A"]);
        poll(&mut r, at(5, 30), 0.0);
        // Room again: back to 6 A, then up in steps.
        assert_eq!(charger_events(&r.step(at(7, 0), 1.0)), ["limit 9 A"]);
        poll(&mut r, at(7, 30), 2.07);
        // Over again: the hour's pause is used up, so 6 A is the floor.
        assert_eq!(charger_events(&r.step(at(9, 0), 8.0)), ["limit 6 A"]);
        assert_eq!(r.state.pauses, Some((HourStart::containing(at(0, 0)), 1)));
    }

    proptest! {
        /// Whatever the house and the car do, the charger's target is a pause (only when
        /// allowed) or a whole current within `[min_current, ceiling)`, and it changes at
        /// most once per `min_change_interval`.
        #[test]
        fn charger_targets_stay_in_range(
            pause_allowed in any::<bool>(),
            steps in prop::collection::vec((0.0f64..12.0, 0.0f64..8.0), 1..60),
        ) {
            let cfg = ChargerConfig { pause_allowed, ..ChargerConfig::default() };
            let mut r = Rig::new(&[("bathroom", 1, 1.0)]);
            r.set_charger(Some(charging(cfg.clone(), at(0, 0), 3.0)));
            let mut last_change: Option<Timestamp> = None;
            for (i, &(load, car)) in steps.iter().enumerate() {
                let now = at(0, 0) + SignedDuration::from_secs(i64::try_from(i).unwrap() * 30);
                poll(&mut r, now, car);
                let ev = r.step(now, load);
                if let Some(s) = &r.state.charger {
                    let a = s.target.current().value();
                    prop_assert!(a == a.floor());
                    match s.target {
                        ChargerTarget::Pause => prop_assert!(pause_allowed),
                        ChargerTarget::Limit(c) => prop_assert!((6.0..16.0).contains(&c.value())),
                    }
                }
                if ev.iter().any(|e| matches!(e, GuardEvent::ChargerLimit { .. })) {
                    if let Some(t) = last_change {
                        prop_assert!(now.duration_since(t) >= cfg.min_change_interval);
                    }
                    last_change = Some(now);
                }
            }
        }
    }
}
