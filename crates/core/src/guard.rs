//! The peak guard: decides which devices to shed so the running hour stays under the limit.
//!
//! It is written once, over the [ladder](crate::ladder) every sheddable kind offers. Each
//! evaluation:
//! 1. Devices that may no longer be shed (switched off in HomeKit, user override, car
//!    unplugged, charger unreachable, guard off) are let go at once.
//! 2. With a stale meter nothing new is shed, and held devices are let go one per stagger,
//!    last in the shed order first.
//! 3. The projection is reduced by each held device's **credit** for what the meter can't
//!    show yet (see the kinds), plus what devices released while still drawing saved this
//!    hour (**banked**: the meter never saw it). Without this the guard would keep shedding.
//! 4. Above the limit, devices go down their ladders in **one priority order** (lower number
//!    first, ties in id order). A device goes all the way down its own ladder before the
//!    next is touched: what the bottom of its ladder saves counts against the excess even
//!    while it may not change yet. If even every device's bottom can't cover the excess,
//!    `LimitUnreachable` is reported.
//! 5. Below the limit, the device last in the order steps up when it may and the projection
//!    with its extra load stays below `limit − release_margin`, at most one step per
//!    `restore_stagger`. A partly shed device is fully restored before anything earlier in
//!    the order comes back.
//!
//! Each evaluation first brings every heater's [`ShedDebt`] up to date: the minutes it was
//! held, fading with [`GuardConfig::debt_half_life`]. Heaters in one **fairness group** take
//! one place in the order, at their lowest priority (after any device of its own there), and
//! within it go by debt: the lowest is shed first, the highest steps up first. A held
//! heater offers nothing more, so the debt only picks among those still drawing.

use std::collections::BTreeMap;

use jiff::{SignedDuration, Timestamp};

use crate::charger::ChargerTarget;
use crate::device::Device;
use crate::energy::{Freshness, MeterSnapshot};
use crate::ids::{DeviceId, GroupId};
pub use crate::ladder::Shed;
use crate::ladder::{Hold, Lever, Moment, Up};
use crate::peaks::HourLimit;
use crate::time::HourStart;
use crate::units::{Ampere, Kw, Kwh};

/// Guard tuning (hour-wide; each device has its own settings).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuardConfig {
    /// Hysteresis: step up only below `limit − release_margin`.
    pub release_margin: Kwh,
    /// At most one step up per this interval.
    pub restore_stagger: SignedDuration,
    /// How fast [`ShedDebt`] fades: half of it is gone after this long. Positive.
    pub debt_half_life: SignedDuration,
}

impl Default for GuardConfig {
    fn default() -> Self {
        Self {
            release_margin: Kwh::new(0.3),
            restore_stagger: SignedDuration::from_mins(2),
            debt_half_life: SignedDuration::from_hours(12),
        }
    }
}

/// How much a heater has been held lately: minutes at its shed cap, each fading by half per
/// [`GuardConfig::debt_half_life`]. Held without a break for long, it approaches
/// `half_life / ln 2` minutes. Ordered by [`f64::total_cmp`].
#[derive(Debug, Clone, Copy, Default, serde::Serialize)]
#[serde(transparent)]
pub struct ShedDebt(f64);

impl ShedDebt {
    /// No debt.
    pub const ZERO: Self = Self(0.0);

    /// A debt of `minutes` (faded) minutes.
    pub const fn from_minutes(minutes: f64) -> Self {
        Self(minutes)
    }

    /// The debt in (faded) minutes.
    pub const fn minutes(self) -> f64 {
        self.0
    }
}

impl PartialEq for ShedDebt {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other).is_eq()
    }
}

impl Eq for ShedDebt {}

impl PartialOrd for ShedDebt {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ShedDebt {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// The guard's overall state, for status and HomeKit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum GuardStatus {
    /// Nothing shed.
    #[default]
    Idle,
    /// Some devices shed, limit reachable.
    Shedding,
    /// Shedding every eligible device is not enough this hour.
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

/// Why a device was released.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseReason {
    /// The projection is comfortably below the limit.
    BelowLimit,
    /// No fresh meter data.
    MeterStale,
    /// Shedding was switched off for the device, or the user overrode it.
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
    /// A heater was shed.
    Shed {
        /// The heater.
        device: DeviceId,
        /// Its load estimate.
        load: Kw,
        /// Projection (after credits) that triggered it.
        projected: Kwh,
        /// Effective limit.
        limit: Kwh,
    },
    /// A heater was released.
    Release {
        /// The heater.
        device: DeviceId,
        /// Why.
        reason: ReleaseReason,
    },
    /// A charger's limit was set or changed (0 A is a pause).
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
    /// A charger's limit was removed.
    ChargerRelease {
        /// The charger.
        device: DeviceId,
        /// Why.
        reason: ReleaseReason,
    },
    /// Even shedding every eligible device cannot meet the limit.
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
    /// True when commands reach the devices (`Active`).
    pub writes: bool,
}

impl<'a> GuardInput<'a> {
    fn lever(&self, id: &DeviceId) -> Option<Lever<'a>> {
        self.devices.get(id).and_then(Lever::of)
    }

    /// Each fairness group's place in the shed order: its lowest member's priority.
    fn group_priorities(&self) -> BTreeMap<&'a GroupId, u8> {
        let mut lows = BTreeMap::new();
        for l in self.devices.values().filter_map(Lever::of) {
            if let Some(g) = l.group() {
                let low = lows.entry(g).or_insert(l.priority());
                *low = (*low).min(l.priority());
            }
        }
        lows
    }
}

/// Where a device stands in the shed order: by priority (a group's is its lowest member's),
/// then a device of its own before a group, then within a group by shed debt (lowest
/// first), then by id. Without groups this is priority, then id.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ShedOrder<'a> {
    priority: u8,
    group: Option<&'a GroupId>,
    debt: ShedDebt,
    id: &'a DeviceId,
}

/// The guard's mutable state. Owned by the engine.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GuardState {
    /// Held devices, in the order they were first shed.
    pub shed: Vec<Shed>,
    /// When the last staggered step up happened.
    pub last_release: Option<Timestamp>,
    /// Overall status after the last evaluation.
    pub status: GuardStatus,
    /// Savings of devices released (or changed) while the meter didn't show them (observe
    /// mode), for the hour they belong to. They stay credited until the hour ends.
    pub banked: Option<(HourStart, Kwh)>,
    /// How often each device was taken to zero (a charger's pause) in an hour.
    pub pauses: BTreeMap<DeviceId, (HourStart, u8)>,
    /// Each heater's shed debt, as of `debt_at`. Starts empty: a restart forgets it.
    pub debt: BTreeMap<DeviceId, ShedDebt>,
    /// The evaluation the debt was last brought up to.
    pub debt_at: Option<Timestamp>,
}

impl GuardState {
    /// Whether `device` is currently held as a heater (at its shed cap).
    pub fn is_shed(&self, device: &DeviceId) -> bool {
        self.hold(device).is_some_and(|h| h.setpoint().is_some())
    }

    /// How `device` is held, if it is.
    pub fn hold(&self, device: &DeviceId) -> Option<Hold> {
        self.find(device).map(|s| s.hold)
    }

    /// The limit the guard holds a charger at, if it does.
    pub fn charger_target(&self, device: &DeviceId) -> Option<ChargerTarget> {
        self.hold(device)
            .and_then(Hold::charger)
            .map(|(target, _)| target)
    }

    /// The hold on `device` and why, if any.
    pub fn find(&self, device: &DeviceId) -> Option<&Shed> {
        self.shed.iter().find(|s| &s.device == device)
    }

    /// A heater's shed debt (zero if it was never held).
    pub fn debt(&self, device: &DeviceId) -> ShedDebt {
        self.debt.get(device).copied().unwrap_or_default()
    }

    /// Brings the debt up to `now`: every debt fades, and every heater held through the
    /// interval since the last evaluation gains the minutes it was held, each already faded
    /// as far as it has by `now`. That is exact whatever the gap, so the debt doesn't depend
    /// on the tick interval. A clock going backwards adds nothing.
    fn accrue(&mut self, cfg: &GuardConfig, now: Timestamp) {
        let dt = self
            .debt_at
            .map_or(SignedDuration::ZERO, |t| now.duration_since(t))
            .max(SignedDuration::ZERO);
        self.debt_at = Some(now);
        // `debt_half_life` is positive (the config checks it), so this is finite.
        let half_life = cfg.debt_half_life.as_secs_f64();
        let kept = 0.5_f64.powf(dt.as_secs_f64() / half_life);
        let held = (1.0 - kept) * half_life / 60.0 / std::f64::consts::LN_2;
        for d in self.debt.values_mut() {
            d.0 *= kept;
        }
        for s in self.shed.iter().filter(|s| s.hold.setpoint().is_some()) {
            self.debt.entry(s.device.clone()).or_default().0 += held;
        }
    }

    /// Lets go of every held device (in shed order), returning the events.
    pub fn release_all(&mut self, reason: ReleaseReason) -> Vec<GuardEvent> {
        std::mem::take(&mut self.shed)
            .into_iter()
            .map(|s| s.hold.released(s.device, reason))
            .collect()
    }

    /// Re-evaluates the guard and returns what changed.
    pub fn update(&mut self, cfg: &GuardConfig, input: &GuardInput<'_>) -> Vec<GuardEvent> {
        let now = input.now;
        let hour = input.meter.hour;
        let mut events = Vec::new();
        self.accrue(cfg, now);
        if self.banked.is_some_and(|(h, _)| h != hour) {
            self.banked = None;
        }
        let limit = input.limit.effective;
        let at = |projected| Moment {
            now,
            hour,
            projected,
            limit,
            writes: input.writes,
        };

        let raw = input.meter.projected.unwrap_or(Kwh::ZERO);
        let mut keep = Vec::new();
        for s in std::mem::take(&mut self.shed) {
            let reason = if input.enabled {
                match input.lever(&s.device).filter(|l| l.holds(&s)) {
                    Some(l) => l.drop_reason(now),
                    None => Some(ReleaseReason::NotSheddable),
                }
            } else {
                Some(ReleaseReason::GuardOff)
            };
            match reason {
                Some(reason) => {
                    self.bank(input.lever(&s.device), &s, &at(raw));
                    events.push(s.hold.released(s.device, reason));
                }
                None => keep.push(s),
            }
        }
        self.shed = keep;
        if !input.enabled {
            self.status = GuardStatus::Disabled;
            return events;
        }

        let (Freshness::Fresh, Some(raw)) = (input.meter.freshness, input.meter.projected) else {
            self.status = GuardStatus::MeterStale;
            if self.staggered(cfg, now)
                && let Some((i, _)) = self.last_held(input)
            {
                self.release(input, i, ReleaseReason::MeterStale, &at(raw), &mut events);
            }
            return events;
        };

        let credit: Kwh = self
            .shed
            .iter()
            .filter_map(|s| input.lever(&s.device).map(|l| l.credit(s, &at(raw))))
            .sum();
        let banked = self.banked.map_or(Kwh::ZERO, |(_, k)| k);
        let projected = raw - credit - banked;

        if projected > limit {
            self.shed_more(input, &at(projected), &mut events);
        } else if let Some((i, lever)) = self.last_held(input) {
            if self.staggered(cfg, now) {
                self.step_up(cfg, input, (i, lever), &at(projected), &mut events);
            }
            self.status = self.settled_status();
        } else {
            self.status = GuardStatus::Idle;
        }
        events
    }

    /// Steps devices down their ladders, in shed order, until the excess is covered.
    fn shed_more(&mut self, input: &GuardInput<'_>, at: &Moment, events: &mut Vec<GuardEvent>) {
        let need = at.projected - at.limit;
        let mut excess = need;
        let mut available = Kwh::ZERO;
        for lever in self.levers(input) {
            let id = lever.id();
            let pauses = self
                .pauses
                .get(id)
                .filter(|(h, _)| *h == at.hour)
                .map_or(0, |(_, n)| *n);
            let held = self.find(id).cloned();
            let down = lever.down(held.as_ref(), at, excess, pauses);
            available += down.cover;
            excess -= down.cover;
            let Some(step) = down.step else {
                continue;
            };
            if let Some(old) = &held {
                self.bank(Some(lever), old, at);
            }
            if step
                .hold
                .charger()
                .is_some_and(|(t, _)| t == ChargerTarget::Pause)
            {
                self.pauses.insert(id.clone(), (at.hour, pauses + 1));
            }
            let shed = Shed {
                device: id.clone(),
                since: held.as_ref().map_or(at.now, |s| s.since),
                changed: at.now,
                hold: step.hold,
                reason: format!("projected {:.2} > limit {:.2}", at.projected, at.limit),
            };
            self.put(shed);
            events.push(step.event);
        }
        if available < need {
            if self.status != GuardStatus::LimitUnreachable {
                events.push(GuardEvent::LimitUnreachable {
                    projected: at.projected,
                    limit: at.limit,
                    available,
                });
            }
            self.status = GuardStatus::LimitUnreachable;
        } else {
            self.status = self.settled_status();
        }
    }

    /// Steps the device last in shed order (`self.shed[i]`) up, if it may.
    fn step_up(
        &mut self,
        cfg: &GuardConfig,
        input: &GuardInput<'_>,
        (i, lever): (usize, Lever<'_>),
        at: &Moment,
        events: &mut Vec<GuardEvent>,
    ) {
        let s = self.shed[i].clone();
        let room = at.limit - cfg.release_margin - at.projected;
        match lever.up(&s, at, room) {
            Up::Wait => {}
            Up::Release => self.release(input, i, ReleaseReason::BelowLimit, at, events),
            Up::To(step) => {
                self.last_release = Some(at.now);
                self.bank(Some(lever), &s, at);
                self.shed[i] = Shed {
                    changed: at.now,
                    hold: step.hold,
                    reason: format!(
                        "projected {:.2} leaves room under {:.2}",
                        at.projected, at.limit
                    ),
                    ..s
                };
                events.push(step.event);
            }
        }
    }

    /// Lets go of `self.shed[i]`, as one staggered step.
    fn release(
        &mut self,
        input: &GuardInput<'_>,
        i: usize,
        reason: ReleaseReason,
        at: &Moment,
        events: &mut Vec<GuardEvent>,
    ) {
        let s = self.shed.remove(i);
        self.last_release = Some(at.now);
        self.bank(input.lever(&s.device), &s, at);
        events.push(s.hold.released(s.device, reason));
    }

    /// Whether `restore_stagger` has passed since the last step up.
    fn staggered(&self, cfg: &GuardConfig, now: Timestamp) -> bool {
        self.last_release
            .is_none_or(|t| now.duration_since(t) >= cfg.restore_stagger)
    }

    /// Where `lever` stands in the shed order; `groups` is
    /// [`GuardInput::group_priorities`].
    fn order<'a>(&self, groups: &BTreeMap<&'a GroupId, u8>, lever: Lever<'a>) -> ShedOrder<'a> {
        let group = lever.group();
        ShedOrder {
            priority: group
                .and_then(|g| groups.get(g).copied())
                .unwrap_or(lever.priority()),
            group,
            debt: group.map_or(ShedDebt::ZERO, |_| self.debt(lever.id())),
            id: lever.id(),
        }
    }

    /// Every sheddable device, in shed order.
    fn levers<'a>(&self, input: &GuardInput<'a>) -> Vec<Lever<'a>> {
        let groups = input.group_priorities();
        let mut all: Vec<Lever<'a>> = input.devices.values().filter_map(Lever::of).collect();
        all.sort_by_key(|l| self.order(&groups, *l));
        all
    }

    /// The held device last in shed order, with its index into `self.shed`.
    fn last_held<'a>(&self, input: &GuardInput<'a>) -> Option<(usize, Lever<'a>)> {
        let groups = input.group_priorities();
        self.shed
            .iter()
            .enumerate()
            .filter_map(|(i, s)| input.lever(&s.device).map(|l| (i, l)))
            .max_by_key(|(_, l)| self.order(&groups, *l))
    }

    /// Replaces the hold on a device, or adds it.
    fn put(&mut self, shed: Shed) {
        match self.shed.iter_mut().find(|s| s.device == shed.device) {
            Some(old) => *old = shed,
            None => self.shed.push(shed),
        }
    }

    /// Banks what a hold saved that the meter never saw, before it changes or goes.
    fn bank(&mut self, lever: Option<Lever<'_>>, s: &Shed, at: &Moment) {
        let saved = lever.map_or(Kwh::ZERO, |l| l.unseen(s, at));
        if saved > Kwh::ZERO {
            let total = self.banked.map_or(Kwh::ZERO, |(_, k)| k) + saved;
            self.banked = Some((at.hour, total));
        }
    }

    fn settled_status(&self) -> GuardStatus {
        if self.shed.is_empty() {
            GuardStatus::Idle
        } else {
            GuardStatus::Shedding
        }
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::charger::{Charger, ChargerReading, ChargerState};
    use crate::energy::Basis;
    use crate::heater::Heater;
    use crate::heater::Override;
    use crate::heater::tests::{config, ts};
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

    /// Metered heaters drawing `kw` each, with a base of 22 °C.
    fn zones(spec: &[(&str, u8, f64)]) -> BTreeMap<DeviceId, Device> {
        spec.iter()
            .map(|&(id, prio, kw)| {
                let mut z = Heater::new(config(id, prio));
                z.base = Some(Celsius::new(22.0));
                z.power = Some((Kw::new(kw), ts(HOUR)));
                (z.id().clone(), Device::Heater(z))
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

        fn zone_mut(&mut self, id: &str) -> &mut Heater {
            self.zones
                .get_mut(&DeviceId::new(id).unwrap())
                .unwrap()
                .as_heater_mut()
                .unwrap()
        }

        fn zone(&self, id: &DeviceId) -> &Heater {
            self.zones[id].as_heater().unwrap()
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
                writes: true,
            };
            self.state.update(&self.cfg, &input)
        }

        fn shed_ids(&self) -> Vec<&str> {
            self.state
                .shed
                .iter()
                .filter(|s| s.hold.setpoint().is_some())
                .map(|s| s.device.as_str())
                .collect()
        }

        fn stop_drawing(&mut self, id: &str) {
            self.zone_mut(id).power = Some((Kw::new(0.01), ts(HOUR)));
        }

        /// Puts the heaters in the fairness group "floors".
        fn group(&mut self, ids: &[&str]) {
            for id in ids {
                self.zone_mut(id).config.fair_group = Some(GroupId::new("floors").unwrap());
            }
        }

        fn set_debt(&mut self, id: &str, minutes: f64) {
            self.state
                .debt
                .insert(DeviceId::new(id).unwrap(), ShedDebt::from_minutes(minutes));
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
        assert_eq!(c.debt_half_life, SignedDuration::from_hours(12));
    }

    #[test]
    fn debt_grows_while_held_and_fades_after() {
        let mut r = Rig::new(&[("bathroom", 1, 1.5), ("hallway", 3, 1.0)]);
        r.cfg.debt_half_life = SignedDuration::from_hours(1);
        let ids = ["bathroom", "hallway"].map(|id| DeviceId::new(id).unwrap());
        let debts = |r: &Rig| ids.clone().map(|id| r.state.debt(&id).minutes());
        // Held through one half-life, at uneven ticks: half of `half_life / ln 2` minutes.
        r.step(at(0, 0), 9.0);
        assert_eq!(r.shed_ids(), ["bathroom", "hallway"]);
        assert_eq!(debts(&r), [0.0, 0.0]);
        for (min, sec) in [(0, 0), (20, 0), (45, 30), (60, 0)] {
            r.step(at(min, sec), 9.0);
        }
        let half = 30.0 / std::f64::consts::LN_2;
        for d in debts(&r) {
            assert!((d - half).abs() < 1e-9, "{d}");
        }
        // Let go: the debt only fades, by half per half-life.
        r.step_with(at(60, 0), &meter(at(60, 0), 3.0), false);
        assert_eq!(r.shed_ids(), Vec::<&str>::new());
        r.step(at(120, 0), 3.0);
        for d in debts(&r) {
            assert!((d - half / 2.0).abs() < 1e-9, "{d}");
        }
        // A clock going backwards adds nothing.
        r.step(at(100, 0), 3.0);
        for d in debts(&r) {
            assert!((d - half / 2.0).abs() < 1e-9, "{d}");
        }
    }

    #[test]
    fn a_group_sheds_the_heater_held_least_first() {
        let mut r = Rig::new(&[("a", 1, 1.0), ("b", 2, 1.0), ("c", 3, 1.0)]);
        r.group(&["a", "b", "c"]);
        r.set_debt("a", 50.0);
        r.set_debt("b", 10.0);
        r.set_debt("c", 30.0);
        // Two of the three are needed: the two with the least debt, least first.
        r.step(at(30, 0), 5.5);
        assert_eq!(r.shed_ids(), ["b", "c"]);
    }

    #[test]
    fn a_group_steps_the_heater_held_most_up_first() {
        let mut r = Rig::new(&[("a", 1, 1.0), ("b", 2, 1.0), ("c", 3, 1.0)]);
        r.group(&["a", "b", "c"]);
        // Equal debts: id order, so a is shed first.
        r.step(at(0, 0), 9.0);
        assert_eq!(r.shed_ids(), ["a", "b", "c"]);
        r.set_debt("a", 10.0);
        r.set_debt("b", 40.0);
        r.set_debt("c", 20.0);
        let ev = r.step(at(45, 0), 2.0);
        assert_eq!(released(&ev), [("b", ReleaseReason::BelowLimit)]);
    }

    #[test]
    fn a_group_takes_its_lowest_members_place() {
        let mut r = Rig::new(&[
            ("x", 1, 1.0),
            ("a", 5, 1.0),
            ("b", 2, 1.0),
            ("z", 2, 1.0),
            ("y", 3, 1.0),
        ]);
        r.group(&["a", "b"]);
        // At priority 2, z (a device of its own) goes before the group; in the group, a
        // before b by id despite its own priority 5.
        r.step(at(0, 0), 20.0);
        assert_eq!(r.shed_ids(), ["x", "z", "a", "b", "y"]);
    }

    #[test]
    fn debts_order_by_their_minutes() {
        let (small, big) = (ShedDebt::from_minutes(1.0), ShedDebt::from_minutes(2.5));
        assert!(small < big);
        assert_eq!(small.max(big), big);
        assert_eq!(small.partial_cmp(&big), Some(std::cmp::Ordering::Less));
        assert_eq!(ShedDebt::default(), ShedDebt::ZERO);
        assert_eq!(serde_json::to_string(&big).unwrap(), "2.5");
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
    fn monitors_are_never_shed() {
        let mut r = Rig::new(&[("bathroom", 1, 1.0)]);
        let mut m = crate::monitor::Monitor::new(crate::device::tests::monitor("heat_pump"));
        m.on_power(at(0, 0), Kw::new(2.0));
        r.zones.insert(m.id().clone(), Device::Monitor(m));
        r.step(at(30, 0), 9.0);
        assert_eq!(r.shed_ids(), ["bathroom"]);
        assert_eq!(r.state.shed.len(), 1);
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
            changed: at(0, 0),
            hold: Hold::Setpoint { load: Kw::new(1.0) },
            reason: String::new(),
        });
        assert_eq!(
            released(&r.step(at(1, 0), 1.0)),
            [("removed", ReleaseReason::NotSheddable)]
        );
        // A hold of the wrong kind (it can't happen) is let go too.
        r.state.shed.push(Shed {
            device: DeviceId::new("bathroom").unwrap(),
            since: at(0, 0),
            changed: at(0, 0),
            hold: Hold::Charger {
                target: ChargerTarget::Pause,
                step: Kw::ZERO,
            },
            reason: String::new(),
        });
        assert_eq!(
            charger_events(&r.step(at(2, 0), 1.0)),
            ["release NotSheddable"]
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
        /// Floors that may not be shed are never in the shed set, whatever the load does.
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
            state: ChargerState::Charging,
            power: Kw::new(kw),
            session_energy: Some(Kwh::ZERO),
            limit: None,
            ceiling: Some(Ampere::new(16.0)),
            offered: Some(Ampere::new(16.0)),
            reachable: true,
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
            r.state.charger_target(&DeviceId::new("car").unwrap()),
            Some(ChargerTarget::Limit(Ampere::new(6.0)))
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
        let shed = Shed {
            device: DeviceId::new("car").unwrap(),
            since: at(0, 0),
            changed: at(0, 0),
            hold: Hold::Charger {
                target: ChargerTarget::Limit(Ampere::new(8.0)),
                step: Kw::ZERO,
            },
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
        r.state.shed.push(shed.clone());
        // Just restarted, no poll yet: kept, and nothing to decide about it (not even when
        // it would be allowed to change, nor when the hour is over the limit).
        assert_eq!(r.step(at(1, 0), 1.0), Vec::<GuardEvent>::new());
        assert_eq!(r.step(at(5, 0), 1.0), Vec::<GuardEvent>::new());
        assert_eq!(
            r.step(at(5, 10), 9.0).len(),
            1,
            "only the unreachable limit"
        );
        assert_eq!(r.state.shed, std::slice::from_ref(&shed));
        // Our limit expired without a poll: the charger is gone.
        assert_eq!(
            charger_events(&r.step(at(10, 0), 1.0)),
            ["release ChargerUnavailable"]
        );
        // No charger configured any more.
        r.set_charger(None);
        r.state.shed.push(shed);
        assert_eq!(
            charger_events(&r.step(at(11, 0), 1.0)),
            ["release NotSheddable"]
        );
    }

    /// Core has no limit on chargers: each goes all the way down its ladder in turn, and
    /// they come back in reverse.
    #[test]
    fn two_chargers_are_shed_in_order_and_restored_in_reverse() {
        let named = |id: &str, priority| ChargerConfig {
            id: DeviceId::new(id).unwrap(),
            priority,
            ..ChargerConfig::default()
        };
        let mut r = Rig::new(&[]);
        for c in [
            charging(named("garage", 1), at(9, 50), 3.68),
            charging(named("yard", 2), at(9, 50), 3.68),
        ] {
            r.zones.insert(c.id().clone(), Device::Charger(c));
        }
        let target = |r: &Rig, id: &str| r.state.charger_target(&DeviceId::new(id).unwrap());
        // 1.5 kWh too much at 10 past: the first alone covers it (1.8 kW less is 8 A), so the
        // second is left alone.
        let ev = r.step(at(10, 0), 6.2);
        assert_eq!(charger_events(&ev), ["limit 8 A"]);
        assert_eq!(target(&r, "yard"), None);
        // Much more: the first goes to its floor, and the second follows.
        let ev = r.step(at(12, 0), 9.0);
        assert_eq!(charger_events(&ev), ["limit 6 A", "limit 6 A"]);
        let six = Some(ChargerTarget::Limit(Ampere::new(6.0)));
        assert_eq!((target(&r, "garage"), target(&r, "yard")), (six, six));
        // Plenty of room: the second (last in the order) comes back first.
        for c in ["garage", "yard"] {
            let c = r.zones.get_mut(&DeviceId::new(c).unwrap()).unwrap();
            let c = c.as_charger_mut().unwrap();
            let mut reading = c.reading.unwrap();
            reading.at = at(20, 0);
            reading.power = Kw::new(1.38);
            c.on_reading(reading);
        }
        r.step(at(20, 10), 1.0);
        assert!(target(&r, "yard").is_some_and(|t| t.current() > Ampere::new(6.0)));
        assert_eq!(
            target(&r, "garage"),
            Some(ChargerTarget::Limit(Ampere::new(6.0)))
        );
        // Only heaters run up a shed debt.
        assert_eq!(r.state.debt, BTreeMap::new());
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
        assert_eq!(
            r.state.pauses[&DeviceId::new("car").unwrap()],
            (HourStart::containing(at(0, 0)), 1)
        );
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
                if let Some(target) = r.state.charger_target(&DeviceId::new("car").unwrap()) {
                    let a = target.current().value();
                    prop_assert!(a == a.floor());
                    match target {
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
