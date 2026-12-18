//! Monthly peaks and the hourly limit.
//!
//! The capacity tier is set by the average of the month's three highest *daily maximum*
//! hours. That average can only rise during a month, and only each day's highest hour can
//! count. The limit follows from those two facts (a user decision: always on, no
//! month-end relaxation):
//!
//! - **The aim** ([`aim`]) is the target tier's upper bound, until the target can no longer be
//!   reached this month. The **floor average** ([`MonthLedger::floor_average`]) is the sum of
//!   the three highest days so far divided by three, a missing day counting as 0: the lowest
//!   average the month can still end with. Once it reaches the target bound (bands are
//!   half-open, so exactly the bound is already over), the target tier is lost, and the aim
//!   becomes the upper bound of the tier the floor average is in: the cheapest tier still
//!   in reach. Shedding below that saves nothing. The open-ended top band has no bound and
//!   uses [`Tier::ceiling`](crate::tariff::Tier::ceiling).
//! - **Today already higher:** once today has an hour at some level, other hours today may
//!   reach that level too without changing the bill.
//!
//! The limit is the higher of the two, minus a safety margin.
//!
//! An hour no higher than the month's third-highest day can't change the bill either, but
//! that needs no rule of its own: the third-highest day is at most the floor average, which
//! is below the aim (outside the top band).
//!
//! The aim is a band's bound, as the target is: it does not work out how much room the top
//! days leave below it. With two days at 14 kW, days held just under a 10 kW aim still end
//! the month above 10 kW.

use std::collections::BTreeMap;

use jiff::civil::Date;

use crate::energy::{HourEnergy, Quality};
use crate::tariff::CapacityTariff;
use crate::time::{HourStart, LocalCalendar, LocalMonth};
use crate::units::{Kw, Kwh};

/// Number of days that set the capacity tier.
pub const TOP_DAYS: usize = 3;

/// One day's highest hour.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct DayPeak {
    /// Local date.
    pub date: Date,
    /// The day's highest hour.
    pub hour: HourStart,
    /// Its energy (`energy` in JSON, where the unit is part of the value).
    #[serde(rename = "energy")]
    pub kwh: Kwh,
}

/// Completed hours of one local month.
#[derive(Debug, Clone, PartialEq)]
pub struct MonthLedger {
    month: LocalMonth,
    hours: BTreeMap<HourStart, (Date, Kwh, Quality)>,
}

impl MonthLedger {
    /// An empty ledger for `month`.
    pub fn new(month: LocalMonth) -> Self {
        Self {
            month,
            hours: BTreeMap::new(),
        }
    }

    /// The month this ledger covers.
    pub fn month(&self) -> LocalMonth {
        self.month
    }

    /// Clears the ledger if `month` is a different month. Returns whether it rolled over.
    pub fn roll_to(&mut self, month: LocalMonth) -> bool {
        if month == self.month {
            return false;
        }
        *self = Self::new(month);
        true
    }

    /// Inserts or replaces an hour. Hours outside this ledger's month are ignored (they may
    /// still be persisted by the caller). Returns whether the hour was recorded.
    pub fn upsert(&mut self, cal: &LocalCalendar, e: HourEnergy) -> bool {
        let date = cal.date_of(e.hour);
        if LocalMonth::of(date) != self.month {
            return false;
        }
        self.hours.insert(e.hour, (date, e.kwh, e.quality));
        true
    }

    /// Number of recorded hours.
    pub fn len(&self) -> usize {
        self.hours.len()
    }

    /// Whether no hours are recorded.
    pub fn is_empty(&self) -> bool {
        self.hours.is_empty()
    }

    /// Each day's highest hour, ordered by date. Ties keep the earliest hour.
    pub fn day_peaks(&self) -> Vec<DayPeak> {
        let mut days: BTreeMap<Date, DayPeak> = BTreeMap::new();
        for (&hour, &(date, kwh, _)) in &self.hours {
            let candidate = DayPeak { date, hour, kwh };
            days.entry(date)
                .and_modify(|p| {
                    if kwh > p.kwh {
                        *p = candidate;
                    }
                })
                .or_insert(candidate);
        }
        days.into_values().collect()
    }

    /// The up to three highest day peaks, highest first.
    pub fn top_days(&self) -> Vec<DayPeak> {
        let mut peaks = self.day_peaks();
        peaks.sort_by(|a, b| b.kwh.total_cmp(&a.kwh).then(a.date.cmp(&b.date)));
        peaks.truncate(TOP_DAYS);
        peaks
    }

    /// Average of the top days as power (kWh/h → kW). With fewer than three days so far it
    /// averages the days there are; with none it is zero.
    pub fn top_average(&self) -> Kw {
        let top = self.top_days();
        if top.is_empty() {
            return Kw::ZERO;
        }
        #[allow(clippy::cast_precision_loss)] // at most 3
        let n = top.len() as f64;
        (top.iter().map(|p| p.kwh).sum::<Kwh>() / n).per_hour()
    }

    /// The lowest average the month can still end with: the sum of the top days divided by
    /// three, so a day not seen yet counts as 0.
    pub fn floor_average(&self) -> Kw {
        #[allow(clippy::cast_precision_loss)] // 3
        let n = TOP_DAYS as f64;
        (self.top_days().iter().map(|p| p.kwh).sum::<Kwh>() / n).per_hour()
    }

    /// The highest completed hour on `date` before `before`, if any.
    pub fn day_max_before(&self, date: Date, before: HourStart) -> Option<Kwh> {
        self.hours
            .range(..before)
            .filter(|(_, (d, _, _))| *d == date)
            .map(|(_, (_, kwh, _))| *kwh)
            .reduce(Kwh::max)
    }
}

/// Why the limit has the value it has.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum LimitBasis {
    /// The target tier's upper bound.
    TierBound,
    /// The target tier is lost this month: the limit is the upper bound of the cheapest
    /// tier still in reach.
    TierLost {
        /// The target tier's upper bound, given up.
        target: Kw,
        /// The lowest average the month can still end with, at or above `target`.
        floor_average: Kw,
    },
    /// Today already has a higher hour, so up to that level is free.
    TodayAlreadyHigher {
        /// Today's highest completed hour.
        today_max: Kwh,
    },
}

/// The energy the running hour may use.
#[derive(Debug, Clone, Copy, PartialEq, serde::Serialize)]
pub struct HourLimit {
    /// Allowed energy for the hour before the safety margin.
    pub allowed: Kwh,
    /// `allowed` minus the safety margin; what the guard acts on.
    pub effective: Kwh,
    /// Where `allowed` came from.
    pub basis: LimitBasis,
}

/// The upper bound the month is held under: `target`, or once the month's floor average has
/// reached it, the bound of the tier the floor average is in. Never below `target`.
pub fn aim(ledger: &MonthLedger, tariff: &CapacityTariff, target: Kw) -> Kw {
    tariff
        .tier_for(ledger.floor_average())
        .ceiling()
        .max(target)
}

/// The limit for `hour`, given the tariff, the target tier's upper bound and a safety margin.
pub fn hour_limit(
    ledger: &MonthLedger,
    cal: &LocalCalendar,
    tariff: &CapacityTariff,
    hour: HourStart,
    target: Kw,
    margin: Kwh,
) -> HourLimit {
    let aim = aim(ledger, tariff, target);
    let aim_basis = if aim > target {
        LimitBasis::TierLost {
            target,
            floor_average: ledger.floor_average(),
        }
    } else {
        LimitBasis::TierBound
    };
    let bound = aim.for_one_hour();
    let (allowed, basis) = match ledger.day_max_before(cal.date_of(hour), hour) {
        Some(today_max) if today_max > bound => {
            (today_max, LimitBasis::TodayAlreadyHigher { today_max })
        }
        _ => (bound, aim_basis),
    };
    HourLimit {
        allowed,
        effective: allowed - margin,
        basis,
    }
}

#[cfg(test)]
mod tests {
    use jiff::civil::date;
    use jiff::tz::TimeZone;
    use jiff::{SignedDuration, Timestamp};
    use proptest::prelude::*;

    use super::*;
    use crate::tariff::Step;
    use crate::units::Kr;

    fn cal() -> LocalCalendar {
        LocalCalendar::new(TimeZone::get("Europe/Oslo").unwrap())
    }

    /// Example bands: 0–2, 2–5, 5–10, 10–15 and over 15 kW.
    fn tariff() -> CapacityTariff {
        let steps = [2.0, 5.0, 10.0, 15.0]
            .map(|to| Step {
                to: Kw::new(to),
                price: Kr::ZERO,
            })
            .to_vec();
        CapacityTariff::new(steps, Kr::ZERO).unwrap()
    }

    /// A ledger for November with one hour at 18:00 local on each given day.
    fn days(peaks: &[(i8, f64)]) -> MonthLedger {
        let c = cal();
        let mut l = MonthLedger::new(nov());
        for &(day, kwh) in peaks {
            let h = c.first_hour(date(2026, 11, day)).unwrap();
            l.upsert(
                &c,
                e(
                    HourStart::containing(h.start() + SignedDuration::from_hours(18)),
                    kwh,
                ),
            );
        }
        l
    }

    fn aim_of(l: &MonthLedger) -> Kw {
        aim(l, &tariff(), Kw::new(5.0))
    }

    fn hour(s: &str) -> HourStart {
        HourStart::containing(s.parse::<Timestamp>().unwrap())
    }

    fn e(h: HourStart, kwh: f64) -> HourEnergy {
        HourEnergy {
            hour: h,
            kwh: Kwh::new(kwh),
            quality: Quality::Measured,
        }
    }

    fn nov() -> LocalMonth {
        LocalMonth {
            year: 2026,
            month: 11,
        }
    }

    #[test]
    fn empty_ledger() {
        let l = MonthLedger::new(nov());
        assert!(l.is_empty());
        assert_eq!(l.len(), 0);
        assert_eq!(l.month(), nov());
        assert_eq!(l.top_average(), Kw::ZERO);
        assert_eq!(l.top_days(), Vec::<DayPeak>::new());
    }

    #[test]
    fn only_each_days_max_counts_and_local_days_are_used() {
        let c = cal();
        let mut l = MonthLedger::new(nov());
        // 23:00Z on the 14th is 00:00 local on the 15th.
        assert!(l.upsert(&c, e(hour("2026-11-14T23:00:00Z"), 6.0)));
        assert!(l.upsert(&c, e(hour("2026-11-15T17:00:00Z"), 4.0)));
        assert!(l.upsert(&c, e(hour("2026-11-15T18:00:00Z"), 6.0)));
        assert!(l.upsert(&c, e(hour("2026-11-14T17:00:00Z"), 3.0)));
        assert!(l.upsert(&c, e(hour("2026-11-13T17:00:00Z"), 2.0)));
        assert!(l.upsert(&c, e(hour("2026-11-12T17:00:00Z"), 1.0)));
        let peaks = l.day_peaks();
        assert_eq!(peaks.len(), 4);
        let fifteenth = peaks.iter().find(|p| p.date == date(2026, 11, 15)).unwrap();
        assert_eq!(fifteenth.kwh, Kwh::new(6.0));
        assert_eq!(
            fifteenth.hour,
            hour("2026-11-14T23:00:00Z"),
            "ties keep the earliest"
        );
        let top: Vec<_> = l.top_days().iter().map(|p| p.kwh.value()).collect();
        assert_eq!(top, [6.0, 3.0, 2.0]);
        assert!((l.top_average().value() - 11.0 / 3.0).abs() < 1e-12);
    }

    #[test]
    fn upsert_replaces_and_ignores_other_months() {
        let c = cal();
        let mut l = MonthLedger::new(nov());
        let h = hour("2026-11-15T17:00:00Z");
        l.upsert(&c, e(h, 9.0));
        l.upsert(&c, e(h, 4.0));
        assert_eq!(l.len(), 1);
        assert_eq!(l.top_days()[0].kwh, Kwh::new(4.0));
        // 23:00Z on 30 Nov is already 1 Dec locally.
        assert!(!l.upsert(&c, e(hour("2026-11-30T23:00:00Z"), 1.0)));
        assert_eq!(l.len(), 1);
    }

    #[test]
    fn month_rollover_resets() {
        let c = cal();
        let mut l = MonthLedger::new(nov());
        l.upsert(&c, e(hour("2026-11-15T17:00:00Z"), 4.0));
        assert!(!l.roll_to(nov()));
        assert_eq!(l.len(), 1);
        let dec = c.month_of(hour("2026-11-30T23:00:00Z"));
        assert!(l.roll_to(dec));
        assert!(l.is_empty());
        assert_eq!(l.month(), dec);
    }

    #[test]
    fn limit_is_the_tier_bound_by_default() {
        let l = MonthLedger::new(nov());
        let lim = hour_limit(
            &l,
            &cal(),
            &tariff(),
            hour("2026-11-15T17:00:00Z"),
            Kw::new(5.0),
            Kwh::new(0.3),
        );
        assert_eq!(lim.allowed, Kwh::new(5.0));
        assert!((lim.effective.value() - 4.7).abs() < 1e-12);
        assert_eq!(lim.basis, LimitBasis::TierBound);
    }

    #[test]
    fn limit_relaxes_to_todays_earlier_peak() {
        let c = cal();
        let mut l = MonthLedger::new(nov());
        l.upsert(&c, e(hour("2026-11-15T07:00:00Z"), 7.0));
        // Yesterday's high hour does not relax today (7 + 6 kWh doesn't lose the tier yet).
        l.upsert(&c, e(hour("2026-11-14T17:00:00Z"), 6.0));
        let lim = hour_limit(
            &l,
            &c,
            &tariff(),
            hour("2026-11-15T17:00:00Z"),
            Kw::new(5.0),
            Kwh::ZERO,
        );
        assert_eq!(lim.allowed, Kwh::new(7.0));
        assert_eq!(
            lim.basis,
            LimitBasis::TodayAlreadyHigher {
                today_max: Kwh::new(7.0)
            }
        );
        // A lower earlier hour today does not change the bound.
        let mut l = MonthLedger::new(nov());
        l.upsert(&c, e(hour("2026-11-15T07:00:00Z"), 3.0));
        let lim = hour_limit(
            &l,
            &c,
            &tariff(),
            hour("2026-11-15T17:00:00Z"),
            Kw::new(5.0),
            Kwh::ZERO,
        );
        assert_eq!(lim.basis, LimitBasis::TierBound);
    }

    #[test]
    fn later_hours_do_not_relax_the_current_one() {
        let c = cal();
        let mut l = MonthLedger::new(nov());
        l.upsert(&c, e(hour("2026-11-15T18:00:00Z"), 9.0));
        let lim = hour_limit(
            &l,
            &c,
            &tariff(),
            hour("2026-11-15T17:00:00Z"),
            Kw::new(5.0),
            Kwh::ZERO,
        );
        assert_eq!(lim.basis, LimitBasis::TierBound);
    }

    #[test]
    fn floor_average_counts_missing_days_as_zero() {
        assert_eq!(days(&[]).floor_average(), Kw::ZERO);
        assert_eq!(days(&[(1, 6.0)]).floor_average(), Kw::new(2.0));
        assert_eq!(days(&[(1, 6.0), (2, 3.0)]).floor_average(), Kw::new(3.0));
        // Only the three highest days count.
        let four = days(&[(1, 6.0), (2, 3.0), (3, 1.0), (4, 9.0)]);
        assert_eq!(four.floor_average(), Kw::new(6.0));
        // With fewer than three days, the displayed average is higher.
        assert_eq!(days(&[(1, 6.0)]).top_average(), Kw::new(6.0));
    }

    #[test]
    fn the_target_is_lost_once_the_floor_average_reaches_it() {
        // 14.9 kWh over three days: the month can still end below 5 kW.
        assert_eq!(aim_of(&days(&[(1, 5.0), (2, 5.0), (3, 4.9)])), Kw::new(5.0));
        // Exactly 15: an average of 5 kW is already in the 5–10 band.
        assert_eq!(
            aim_of(&days(&[(1, 5.0), (2, 5.0), (3, 5.0)])),
            Kw::new(10.0)
        );
        // Two days lose it on their own.
        assert_eq!(aim_of(&days(&[(1, 8.0), (2, 7.0)])), Kw::new(10.0));
        // One very high day too.
        assert_eq!(aim_of(&days(&[(1, 16.0)])), Kw::new(10.0));
    }

    #[test]
    fn the_aim_cascades_and_never_falls_below_the_target() {
        assert_eq!(aim_of(&days(&[])), Kw::new(5.0));
        // A low month is held at the target, not the cheaper band it is in.
        assert_eq!(aim_of(&days(&[(1, 1.0)])), Kw::new(5.0));
        // Past two bands at once: 36 / 3 = 12 kW is in 10–15.
        assert_eq!(
            aim_of(&days(&[(1, 12.0), (2, 12.0), (3, 12.0)])),
            Kw::new(15.0)
        );
        // The open-ended top band (over 15) uses twice its lower bound.
        assert_eq!(
            aim_of(&days(&[(1, 20.0), (2, 20.0), (3, 20.0)])),
            Kw::new(30.0)
        );
    }

    #[test]
    fn a_lost_tier_raises_the_limit_and_says_why() {
        let c = cal();
        let mut l = days(&[(1, 8.0), (2, 7.0)]);
        let at = hour("2026-11-15T17:00:00Z");
        let lim = hour_limit(&l, &c, &tariff(), at, Kw::new(5.0), Kwh::new(0.3));
        assert_eq!(lim.allowed, Kwh::new(10.0));
        assert_eq!(
            lim.basis,
            LimitBasis::TierLost {
                target: Kw::new(5.0),
                floor_average: Kw::new(5.0),
            }
        );
        // An earlier hour today above the raised aim still wins.
        l.upsert(&c, e(hour("2026-11-15T07:00:00Z"), 11.0));
        let lim = hour_limit(&l, &c, &tariff(), at, Kw::new(5.0), Kwh::new(0.3));
        assert_eq!(lim.allowed, Kwh::new(11.0));
        assert_eq!(
            lim.basis,
            LimitBasis::TodayAlreadyHigher {
                today_max: Kwh::new(11.0)
            }
        );
        // A new month starts at the target again.
        let dec = c.month_of(hour("2026-11-30T23:00:00Z"));
        l.roll_to(dec);
        let lim = hour_limit(
            &l,
            &c,
            &tariff(),
            hour("2026-12-01T17:00:00Z"),
            Kw::new(5.0),
            Kwh::ZERO,
        );
        assert_eq!(lim.allowed, Kwh::new(5.0));
        assert_eq!(lim.basis, LimitBasis::TierBound);
    }

    proptest! {
        /// If no earlier day broke the target, ending the hour at the effective limit keeps the
        /// month within the target tier.
        #[test]
        fn allowed_value_keeps_an_unbroken_month_in_tier(
            days in prop::collection::vec(0.0f64..4.99, 0..14),
            today_before in prop::option::of(0.0f64..10.0),
        ) {
            let c = cal();
            let target = Kw::new(5.0);
            let mut l = MonthLedger::new(nov());
            for (i, kwh) in days.iter().enumerate() {
                let d = date(2026, 11, 1 + i8::try_from(i).unwrap());
                let h = c.first_hour(d).unwrap();
                l.upsert(&c, e(h.next().next(), *kwh));
            }
            let now = c.first_hour(date(2026, 11, 20)).unwrap().next().next().next();
            if let Some(kwh) = today_before {
                l.upsert(&c, e(c.first_hour(date(2026, 11, 20)).unwrap(), kwh));
            }
            let lim = hour_limit(&l, &c, &tariff(), now, target, Kwh::new(0.3));
            prop_assert!(lim.allowed >= target.for_one_hour());
            l.upsert(&c, e(now, lim.effective.value()));
            let today_broke = today_before.is_some_and(|k| k > 5.0);
            if !today_broke {
                // Bands are half-open, so staying in tier means strictly below the bound.
                prop_assert!(l.top_average() < target);
            }
            prop_assert_eq!(l.day_peaks().len(), days.len() + 1);
        }
        /// Adding hours never lowers the aim within a month, and it never falls below the target.
        #[test]
        fn the_aim_only_rises_as_hours_are_added(
            hours in prop::collection::vec((1i8..=30, 0u8..24, 0.0f64..40.0), 0..40),
        ) {
            let c = cal();
            let mut l = MonthLedger::new(nov());
            let mut last = aim_of(&l);
            prop_assert_eq!(last, Kw::new(5.0));
            for (day, h, kwh) in hours {
                let first = c.first_hour(date(2026, 11, day)).unwrap();
                let at = HourStart::containing(first.start() + SignedDuration::from_hours(h.into()));
                // New hours only: a replaced hour may be lower (a correction).
                let before = l.len();
                let mut next = l.clone();
                next.upsert(&c, e(at, kwh));
                if next.len() == before {
                    continue;
                }
                l = next;
                let now = aim_of(&l);
                prop_assert!(now >= last);
                prop_assert!(now >= Kw::new(5.0));
                last = now;
            }
        }
    }
}
