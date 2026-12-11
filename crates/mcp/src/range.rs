//! What the tools share: local date ranges, groupings, hour labels and CSV cells.

use std::collections::HashMap;

use energybrain_core::time::HourStart;
use energybrain_view::history::{self, Site};
use jiff::civil::Date;
use jiff::{Timestamp, ToSpan};
use rmcp::schemars;
use serde::Deserialize;

/// Most days the hour rows cover in one call.
pub const MAX_HOUR_DAYS: i32 = 31;
/// Most days a grouped table covers in one call.
pub const MAX_GROUPED_DAYS: i32 = 366;
/// Days before `to` that `from` defaults to.
const DEFAULT_SPAN: i32 = 6;

/// How rows are grouped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// One row per hour.
    #[default]
    Hour,
    /// One row per local day.
    Day,
    /// One row per local hour of the day (00:00–23:00).
    HourOfDay,
    /// One row per weekday.
    Weekday,
}

impl Group {
    /// The rows' key column.
    pub fn key(self) -> &'static str {
        match self {
            Self::Hour | Self::HourOfDay => "hour",
            Self::Day => "date,weekday",
            Self::Weekday => "weekday",
        }
    }
}

/// The local dates `[from, to]` (`YYYY-MM-DD`, inclusive) a request covers: `to` defaults to
/// `today` and `from` to six days before `to`. At most `max` days; `advice` follows the
/// error that says so.
pub fn dates(
    from: Option<&str>,
    to: Option<&str>,
    today: Date,
    max: i32,
    advice: &str,
) -> Result<(Date, Date), String> {
    let parse = |s: Option<&str>| {
        s.map(history::parse_date)
            .transpose()
            .map_err(|e| e.to_string())
    };
    let to = parse(to)?.unwrap_or(today);
    let from = match parse(from)? {
        Some(from) => from,
        None => to.saturating_sub(DEFAULT_SPAN.days()),
    };
    if from > to {
        return Err(format!("from ({from}) is after to ({to})"));
    }
    // Both dates parsed, so their distance in days fits.
    let days = (to - from).get_days() + 1;
    if days > max {
        return Err(format!("{days} days is too many: at most {max}{advice}"));
    }
    Ok((from, to))
}

/// [`dates`] for a grouped table: 31 days per hour, a year grouped.
pub fn grouped_dates(
    from: Option<&str>,
    to: Option<&str>,
    today: Date,
    group: Group,
) -> Result<(Date, Date), String> {
    match group {
        Group::Hour => dates(
            from,
            to,
            today,
            MAX_HOUR_DAYS,
            " per hour (group by day, hour_of_day or weekday for longer ranges)",
        ),
        Group::Day | Group::HourOfDay | Group::Weekday => {
            dates(from, to, today, MAX_GROUPED_DAYS, "")
        }
    }
}

/// The instants `[from, to)` the local dates `[from, to]` cover.
pub fn instants(site: &Site, from: Date, to: Date) -> Result<(Timestamp, Timestamp), String> {
    let start = history::day_range(&site.calendar, from).map_err(String::from)?;
    let end = history::day_range(&site.calendar, to).map_err(String::from)?;
    Ok((start.0, end.1))
}

/// Local `YYYY-MM-DD HH:MM` of each hour, with the UTC offset where a label repeats (the
/// hour clocks go back).
pub fn hour_labels(site: &Site, hours: &[HourStart]) -> Vec<String> {
    let tz = site.calendar.time_zone();
    let zoned: Vec<_> = hours
        .iter()
        .map(|h| h.start().to_zoned_datetime(tz.clone()))
        .collect();
    let plain: Vec<String> = zoned
        .iter()
        .map(|z| z.strftime("%Y-%m-%d %H:%M").to_string())
        .collect();
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for label in &plain {
        *seen.entry(label).or_default() += 1;
    }
    zoned
        .iter()
        .zip(&plain)
        .map(|(z, label)| {
            if seen[label.as_str()] > 1 {
                z.strftime("%Y-%m-%d %H:%M %:z").to_string()
            } else {
                label.clone()
            }
        })
        .collect()
}

/// The local hour of the day (0–23) or the weekday (Monday 0) of `at`.
pub fn group_key(site: &Site, at: HourStart, group: Group) -> i8 {
    let local = at
        .start()
        .to_zoned_datetime(site.calendar.time_zone().clone());
    if group == Group::Weekday {
        local.weekday().to_monday_zero_offset()
    } else {
        local.hour()
    }
}

/// The label of a [`group_key`]: `"17:00"` or `"Mon"`.
pub fn group_label(key: i8, group: Group) -> String {
    if group == Group::Weekday {
        WEEKDAYS[usize::from(key.unsigned_abs())].to_owned()
    } else {
        format!("{key:02}:00")
    }
}

/// Each value after a comma.
pub fn cells(values: impl Iterator<Item = String>) -> String {
    values.fold(String::new(), |mut out, v| {
        out.push(',');
        out.push_str(&v);
        out
    })
}

/// `s` as a CSV field: quoted if it holds a comma, quote or line break.
pub fn field(s: &str) -> String {
    if s.contains([',', '"', '\n']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

/// The time zone's name, for the notes.
pub fn zone_name(site: &Site) -> &str {
    site.calendar.time_zone().iana_name().unwrap_or("UTC")
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

#[cfg(test)]
mod tests {
    use energybrain_view::history::fixtures::{site, ts};
    use jiff::civil::date;

    use super::*;

    #[test]
    fn the_default_is_the_last_seven_days() {
        let today = date(2026, 12, 10);
        let dates = |from, to| grouped_dates(from, to, today, Group::Hour);
        assert_eq!(dates(None, None), Ok((date(2026, 12, 4), today)));
        assert_eq!(
            dates(None, Some("2026-11-30")),
            Ok((date(2026, 11, 24), date(2026, 11, 30)))
        );
        assert_eq!(dates(Some("2026-12-10"), None), Ok((today, today)));
    }

    #[test]
    fn ranges_are_checked() {
        let today = date(2026, 12, 10);
        let dates = |from, group| grouped_dates(from, None, today, group);
        let bad = dates(Some("2026-12-32"), Group::Hour);
        assert!(bad.unwrap_err().starts_with("date \"2026-12-32\""));
        let bad = grouped_dates(None, Some("tomorrow"), today, Group::Hour);
        assert!(bad.unwrap_err().starts_with("date \"tomorrow\""));
        assert_eq!(
            dates(Some("2026-12-11"), Group::Hour),
            Err("from (2026-12-11) is after to (2026-12-10)".to_owned())
        );
        assert_eq!(
            dates(Some("2026-11-09"), Group::Hour),
            Err(
                "32 days is too many: at most 31 per hour (group by day, hour_of_day or \
                 weekday for longer ranges)"
                    .to_owned()
            )
        );
        assert_eq!(
            dates(Some("2026-11-10"), Group::Hour),
            Ok((date(2026, 11, 10), today))
        );
        for group in [Group::Day, Group::HourOfDay, Group::Weekday] {
            assert!(dates(Some("2025-12-10"), group).is_ok());
            assert_eq!(
                dates(Some("2025-12-09"), group),
                Err("367 days is too many: at most 366".to_owned())
            );
        }
    }

    #[test]
    fn the_instants_are_local_midnights() {
        let (from, to) = instants(&site(), date(2026, 10, 24), date(2026, 10, 25)).unwrap();
        assert_eq!(from, ts("2026-10-23T22:00:00Z"));
        assert_eq!(to, ts("2026-10-25T23:00:00Z"));
    }

    #[test]
    fn groups_name_their_key_columns() {
        let keys: Vec<_> = [Group::Hour, Group::Day, Group::HourOfDay, Group::Weekday]
            .map(Group::key)
            .into();
        assert_eq!(keys, ["hour", "date,weekday", "hour", "weekday"]);
    }

    #[test]
    fn fields_with_commas_or_quotes_are_quoted() {
        assert_eq!(field("plain"), "plain");
        assert_eq!(field("1.5 kW, 5.2 kWh"), "\"1.5 kW, 5.2 kWh\"");
        assert_eq!(field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}
