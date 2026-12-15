//! Shed time per heater: how long the guard held each heater below its base in
//! Active mode, per local day, so the user can see how much a heater was denied its chance to
//! work. Read from the per-minute samples, so it reaches back as far as they are kept.

use std::collections::BTreeMap;

use jiff::civil::Date;
use jiff::{Span, Timestamp};
use serde::{Deserialize, Serialize};

use crate::fmt::{num, short_date};
use crate::history::{DeviceKind, RangeError, ShedHour, Site, range};

/// Days shown per heater, today included.
pub const DAYS: i64 = 14;

/// Days in the summary, today included.
pub const WEEK: usize = 7;

/// Every heater's shed time, in configuration order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShedTime {
    /// The heaters.
    pub heaters: Vec<HeaterShed>,
}

/// One heater's shed time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaterShed {
    /// The heater's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Shed time over the last [`WEEK`] days, `"31.5 h"`.
    pub week: String,
    /// Its share of the time sampled in those days, `"19 %"` (`"–"` without samples).
    pub share: String,
    /// The same share, 0–1.
    pub fraction: f64,
    /// The last [`DAYS`] days, oldest first.
    pub days: Vec<ShedDay>,
}

/// One heater's day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ShedDay {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// `"Sun 15"`.
    pub label: String,
    /// Hours shed; `None` on a day without samples.
    pub hours: Option<f64>,
    /// `"Sun 15: 3.5 h shed of 24 h"`, or `"Sun 15: no samples"`.
    pub text: String,
}

impl ShedTime {
    /// The heater `id`, if it is one.
    pub fn heater(&self, id: &str) -> Option<&HeaterShed> {
        self.heaters.iter().find(|f| f.id == id)
    }
}

/// The days shown, oldest first, ending with `today`.
fn dates(today: Date) -> Vec<Date> {
    (0..DAYS)
        .rev()
        .filter_map(|n| today.checked_sub(Span::new().days(n)).ok())
        .collect()
}

/// `[first instant of the oldest day shown, first instant after today)`.
pub fn shed_range(site: &Site, today: Date) -> Result<(Timestamp, Timestamp), RangeError> {
    let first = today
        .checked_sub(Span::new().days(DAYS - 1))
        .map_err(|e| RangeError(format!("{DAYS} days before {today}: {e}")))?;
    range(&site.calendar, first, today.tomorrow())
}

/// "3.5 h".
fn hours(minutes: u32) -> String {
    format!("{} h", num(Some(f64::from(minutes) / 60.0), 1))
}

/// Every configured heater's shed time for the days up to `today`, from `rows`.
pub fn shed_time(site: &Site, today: Date, rows: &[ShedHour]) -> ShedTime {
    let mut by_day: BTreeMap<(&str, Date), (u32, u32)> = BTreeMap::new();
    for r in rows {
        let day = by_day
            .entry((r.device.as_str(), site.calendar.date_of(r.hour)))
            .or_default();
        day.0 += r.shed;
        day.1 += r.sampled;
    }
    let dates = dates(today);
    let heaters = site
        .devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Heater)
        .map(|d| {
            let minutes = |date: &Date| {
                by_day
                    .get(&(d.id.as_str(), *date))
                    .copied()
                    .unwrap_or_default()
            };
            let (shed, sampled) = dates
                .iter()
                .rev()
                .take(WEEK)
                .map(minutes)
                .fold((0, 0), |(a, b), (s, n)| (a + s, b + n));
            let fraction = if sampled == 0 {
                0.0
            } else {
                f64::from(shed) / f64::from(sampled)
            };
            HeaterShed {
                id: d.id.to_string(),
                name: d.name.clone(),
                week: hours(shed),
                share: if sampled == 0 {
                    "–".to_owned()
                } else {
                    format!("{} %", num(Some(fraction * 100.0), 0))
                },
                fraction,
                days: dates
                    .iter()
                    .map(|date| {
                        let (shed, sampled) = minutes(date);
                        let label = short_date(*date);
                        let text = if sampled == 0 {
                            format!("{label}: no samples")
                        } else {
                            format!("{label}: {} shed of {}", hours(shed), hours(sampled))
                        };
                        ShedDay {
                            date: date.to_string(),
                            label,
                            hours: (sampled > 0).then(|| f64::from(shed) / 60.0),
                            text,
                        }
                    })
                    .collect(),
            }
        })
        .collect();
    ShedTime { heaters }
}

#[cfg(test)]
mod tests {
    use energybrain_core::time::HourStart;
    use jiff::civil::date;

    use super::*;
    use crate::history::fixtures::{id, site, ts};

    fn row(device: &str, at: &str, shed: u32, sampled: u32) -> ShedHour {
        ShedHour::from((id(device), HourStart::containing(ts(at)), shed, sampled))
    }

    #[test]
    fn the_range_covers_two_weeks_up_to_today() {
        assert_eq!(
            shed_range(&site(), date(2026, 11, 15)).unwrap(),
            (ts("2026-11-01T23:00:00Z"), ts("2026-11-15T23:00:00Z"))
        );
        let e = String::from(shed_range(&site(), date(-9999, 1, 5)).unwrap_err());
        assert!(e.starts_with("14 days before -009999-01-05"), "{e}");
    }

    #[test]
    fn shed_minutes_add_up_per_local_day_and_week() {
        let today = date(2026, 11, 15);
        let t = shed_time(
            &site(),
            today,
            &[
                // 00:30 local on the 15th: today, not the 14th.
                row("bathroom", "2026-11-14T23:30:00Z", 30, 60),
                row("bathroom", "2026-11-15T17:00:00Z", 60, 60),
                // Eight days ago: shown per day, but not in the week.
                row("bathroom", "2026-11-07T12:00:00Z", 45, 60),
                row("basement", "2026-11-15T17:00:00Z", 0, 60),
                // Not a heater of this site.
                row("sauna", "2026-11-15T17:00:00Z", 60, 60),
            ],
        );
        let names: Vec<&str> = t.heaters.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, ["Bathroom", "Basement"]);
        let bathroom = t.heater("bathroom").unwrap();
        assert_eq!(
            (bathroom.week.as_str(), bathroom.share.as_str()),
            ("1.5 h", "75 %")
        );
        assert!((bathroom.fraction - 0.75).abs() < 1e-9);
        assert_eq!(bathroom.days.len(), 14);
        let first = &bathroom.days[0];
        assert_eq!(
            (first.date.as_str(), first.label.as_str(), first.hours),
            ("2026-11-02", "Mon 2", None)
        );
        assert_eq!(first.text, "Mon 2: no samples");
        let last = &bathroom.days[13];
        assert_eq!(last.hours, Some(1.5));
        assert_eq!(last.text, "Sun 15: 1.5 h shed of 2.0 h");
        assert_eq!(bathroom.days[5].hours, Some(0.75));
        let basement = t.heater("basement").unwrap();
        assert_eq!(
            (basement.week.as_str(), basement.share.as_str()),
            ("0.0 h", "0 %")
        );
        assert!(t.heater("car").is_none());
        // Nothing sampled.
        let empty = shed_time(&site(), today, &[]);
        let b = empty.heater("bathroom").unwrap();
        assert_eq!((b.share.as_str(), b.fraction), ("–", 0.0));
    }
}
