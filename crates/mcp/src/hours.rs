//! The `hours` tool (PLAN.md §16): the meter's energy per hour next to every device's own,
//! what they track together and what's not measured, per hour or grouped by day, hour of day
//! or weekday. A CSV table under a few `#` lines saying how to read it.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use energybrain_core::energy::Quality;
use energybrain_core::time::HourStart;
use energybrain_core::units::Kwh;
use energybrain_view::history::{self, History, Site};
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

/// The `hours` tool's arguments.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct Request {
    /// First local date, `YYYY-MM-DD` (default: six days before `to`).
    pub from: Option<String>,
    /// Last local date, inclusive, `YYYY-MM-DD` (default: today).
    pub to: Option<String>,
    /// `hour` (default; at most 31 days), or `day`, `hour_of_day`, `weekday` (at most 366
    /// days).
    pub group: Option<Group>,
}

/// How rows are grouped.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Group {
    /// One row per hour.
    #[default]
    Hour,
    /// Totals per local day, with the day's peak hour.
    Day,
    /// Averages per local hour of the day (00:00–23:00).
    HourOfDay,
    /// Hourly averages per weekday.
    Weekday,
}

/// The local dates `[from, to]` a request covers, `today` being the default end.
pub fn dates(request: &Request, today: Date) -> Result<(Date, Date), String> {
    let parse = |s: &Option<String>| {
        s.as_deref()
            .map(history::parse_date)
            .transpose()
            .map_err(|e| e.to_string())
    };
    let to = parse(&request.to)?.unwrap_or(today);
    let from = match parse(&request.from)? {
        Some(from) => from,
        None => to.saturating_sub(DEFAULT_SPAN.days()),
    };
    if from > to {
        return Err(format!("from ({from}) is after to ({to})"));
    }
    let max = match request.group.unwrap_or_default() {
        Group::Hour => MAX_HOUR_DAYS,
        Group::Day | Group::HourOfDay | Group::Weekday => MAX_GROUPED_DAYS,
    };
    // Both dates parsed, so their distance in days fits.
    let days = (to - from).get_days() + 1;
    if days > max {
        return Err(format!(
            "{days} days is too many for group {:?}: at most {max} (group by day, hour_of_day \
             or weekday for longer ranges)",
            request.group.unwrap_or_default()
        ));
    }
    Ok((from, to))
}

/// The instants `[from, to)` the local dates `[from, to]` cover.
pub fn instants(site: &Site, from: Date, to: Date) -> Result<(Timestamp, Timestamp), String> {
    let start = history::day_range(&site.calendar, from).map_err(String::from)?;
    let end = history::day_range(&site.calendar, to).map_err(String::from)?;
    Ok((start.0, end.1))
}

/// One hour: the meter's energy and each column device's.
struct Hour {
    at: HourStart,
    meter: Option<(Kwh, Quality)>,
    devices: Vec<Option<Kwh>>,
}

impl Hour {
    /// The devices' energy together, if any reported.
    fn tracked(&self) -> Option<Kwh> {
        self.devices.iter().flatten().copied().reduce(|a, b| a + b)
    }

    /// The meter's energy the devices don't account for, never below 0.
    fn not_measured(&self) -> Option<Kwh> {
        let (meter, _) = self.meter?;
        let rest = meter - self.tracked().unwrap_or(Kwh::ZERO);
        Some(if rest < Kwh::ZERO { Kwh::ZERO } else { rest })
    }
}

/// The table for the local dates `[from, to]` from `history` (read with `Detail::Hours`).
pub fn table(site: &Site, from: Date, to: Date, group: Group, history: &History) -> String {
    let target = site.target.for_one_hour();
    // Devices with energy in the range, in configuration order.
    let columns: Vec<_> = site
        .devices
        .iter()
        .filter(|d| history.device_hours.iter().any(|(id, _, _)| id == &d.id))
        .collect();
    let silent: Vec<_> = site
        .devices
        .iter()
        .filter(|d| !columns.iter().any(|c| c.id == d.id))
        .map(|d| d.id.as_str())
        .collect();

    let mut hours: BTreeMap<HourStart, Hour> = BTreeMap::new();
    let n = columns.len();
    for h in &history.hours {
        entry(&mut hours, h.hour, n).meter = Some((h.kwh, h.quality));
    }
    for (id, at, kwh) in &history.device_hours {
        if let Some(i) = columns.iter().position(|c| &c.id == id) {
            entry(&mut hours, *at, n).devices[i] = Some(*kwh);
        }
    }
    let hours: Vec<Hour> = hours.into_values().collect();
    let metered = hours.iter().filter(|h| h.meter.is_some()).count();

    let mut out = notes(site, from, to, group, metered, &silent);
    let devices = |suffix: &str| -> String {
        cells(
            columns
                .iter()
                .map(|c| format!("{}_{suffix}", c.id.as_str())),
        )
    };
    match group {
        Group::Hour => {
            let _ = writeln!(
                out,
                "hour,meter_kwh,quality{},tracked_kwh,not_measured_kwh,over_target",
                devices("kwh")
            );
            hour_rows(&mut out, site, &hours, target);
        }
        Group::Day => {
            let _ = writeln!(
                out,
                "date,weekday,hours,meter_kwh,peak_kwh,peak_hour{},tracked_kwh,\
                 not_measured_kwh,over_target",
                devices("kwh")
            );
            day_rows(&mut out, site, &hours, target);
        }
        Group::HourOfDay | Group::Weekday => {
            let _ = writeln!(
                out,
                "{},hours,meter_kwh_avg,meter_kwh_max{},tracked_kwh_avg,not_measured_kwh_avg,\
                 over_target",
                if group == Group::Weekday {
                    "weekday"
                } else {
                    "hour"
                },
                devices("kwh_avg")
            );
            average_rows(&mut out, site, &hours, target, group);
        }
    }
    out
}

/// The `#` lines above the table: what it is and how to read it.
fn notes(
    site: &Site,
    from: Date,
    to: Date,
    group: Group,
    metered: usize,
    silent: &[&str],
) -> String {
    let mut out = String::new();
    let tz = site.calendar.time_zone().iana_name().unwrap_or("UTC");
    let what = match group {
        Group::Hour => "Energy per hour",
        Group::Day => "Energy per day",
        Group::HourOfDay => "Average energy per hour, by hour of the day",
        Group::Weekday => "Average energy per hour, by weekday",
    };
    let _ = writeln!(
        out,
        "# {what}, {from} to {to} ({tz} local time); {metered} hours with meter data."
    );
    let _ = writeln!(
        out,
        "# Target: at most {:.1} kWh in an hour; over_target: whether (per hour) or how many \
         hours (grouped) used more.",
        site.target.for_one_hour().value()
    );
    let _ = writeln!(
        out,
        "# tracked = the devices' own meters together; not_measured = meter - tracked, never \
         below 0 (everything without a meter of its own)."
    );
    if group != Group::Hour {
        let _ = writeln!(
            out,
            "# Only hours with meter data are counted, and a device's missing hour counts as 0, \
             so the device columns and not_measured add up to the meter."
        );
    }
    if !silent.is_empty() {
        let _ = writeln!(
            out,
            "# No energy recorded in this range: {}.",
            silent.join(", ")
        );
    }
    let _ = writeln!(out, "# Empty cell: no data.");

    out
}

/// The hour `at`, empty if new.
fn entry(hours: &mut BTreeMap<HourStart, Hour>, at: HourStart, devices: usize) -> &mut Hour {
    hours.entry(at).or_insert_with(|| Hour {
        at,
        meter: None,
        devices: vec![None; devices],
    })
}

/// Local `YYYY-MM-DD HH:MM`, with the UTC offset where a label repeats (the hour clocks go
/// back).
fn hour_labels(site: &Site, hours: &[Hour]) -> Vec<String> {
    let tz = site.calendar.time_zone();
    let zoned: Vec<_> = hours
        .iter()
        .map(|h| h.at.start().to_zoned_datetime(tz.clone()))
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

fn hour_rows(out: &mut String, site: &Site, hours: &[Hour], target: Kwh) {
    for (h, label) in hours.iter().zip(hour_labels(site, hours)) {
        let (meter, quality) = match h.meter {
            Some((kwh, q)) => (kwh_cell(Some(kwh)), quality(q)),
            None => (String::new(), ""),
        };
        let devices = cells(h.devices.iter().map(|d| kwh_cell(*d)));
        let over = h.meter.map_or("", |(kwh, _)| yes_no(kwh > target));
        let _ = writeln!(
            out,
            "{label},{meter},{quality}{devices},{},{},{over}",
            kwh_cell(h.tracked()),
            kwh_cell(h.not_measured())
        );
    }
}

/// A group of hours with meter data, added up. A device's missing hour counts as 0, so the
/// devices and `not_measured` add up to the meter (but for `not_measured`'s floor at 0).
struct Totals {
    hours: usize,
    meter: Kwh,
    /// The hour with the most energy, and that energy.
    peak: (HourStart, Kwh),
    devices: Vec<Kwh>,
    tracked: Kwh,
    not_measured: Kwh,
    over: usize,
}

impl Totals {
    /// The totals of `rows`, which is not empty and holds only hours with meter data.
    fn of(rows: &[&Hour], target: Kwh) -> Self {
        let meter = |h: &Hour| h.meter.map_or(Kwh::ZERO, |(kwh, _)| kwh);
        let first = rows[0];
        let mut t = Self {
            hours: 0,
            meter: Kwh::ZERO,
            peak: (first.at, meter(first)),
            devices: vec![Kwh::ZERO; first.devices.len()],
            tracked: Kwh::ZERO,
            not_measured: Kwh::ZERO,
            over: 0,
        };
        for &h in rows {
            let kwh = meter(h);
            t.hours += 1;
            t.meter += kwh;
            if kwh > t.peak.1 {
                t.peak = (h.at, kwh);
            }
            for (total, device) in t.devices.iter_mut().zip(&h.devices) {
                *total += device.unwrap_or(Kwh::ZERO);
            }
            t.tracked += h.tracked().unwrap_or(Kwh::ZERO);
            t.not_measured += h.not_measured().unwrap_or(Kwh::ZERO);
            t.over += usize::from(kwh > target);
        }
        t
    }

    /// `kwh` per hour of the group.
    fn per_hour(&self, kwh: Kwh) -> String {
        // A count of hours, far below 2^52.
        #[allow(clippy::cast_precision_loss)]
        let n = self.hours as f64;
        kwh_cell(Some(Kwh::new(kwh.value() / n)))
    }
}

fn day_rows(out: &mut String, site: &Site, hours: &[Hour], target: Kwh) {
    let mut days: BTreeMap<Date, Vec<&Hour>> = BTreeMap::new();
    for h in hours.iter().filter(|h| h.meter.is_some()) {
        days.entry(site.calendar.date_of(h.at)).or_default().push(h);
    }
    let tz = site.calendar.time_zone();
    for (date, day) in days {
        let t = Totals::of(&day, target);
        let peak_hour = t
            .peak
            .0
            .start()
            .to_zoned_datetime(tz.clone())
            .strftime("%H:%M");
        let devices = cells(t.devices.iter().map(|&kwh| kwh_cell(Some(kwh))));
        let _ = writeln!(
            out,
            "{date},{},{},{},{},{peak_hour}{devices},{},{},{}",
            date.strftime("%a"),
            t.hours,
            kwh_cell(Some(t.meter)),
            kwh_cell(Some(t.peak.1)),
            kwh_cell(Some(t.tracked)),
            kwh_cell(Some(t.not_measured)),
            t.over
        );
    }
}

fn average_rows(out: &mut String, site: &Site, hours: &[Hour], target: Kwh, group: Group) {
    // Keyed by the hour of the day (0–23) or the weekday (Monday 0).
    let mut groups: BTreeMap<i8, Vec<&Hour>> = BTreeMap::new();
    let tz = site.calendar.time_zone();
    for h in hours.iter().filter(|h| h.meter.is_some()) {
        let local = h.at.start().to_zoned_datetime(tz.clone());
        let key = if group == Group::Weekday {
            local.weekday().to_monday_zero_offset()
        } else {
            local.hour()
        };
        groups.entry(key).or_default().push(h);
    }
    for (key, rows) in groups {
        let label = if group == Group::Weekday {
            WEEKDAYS[usize::from(key.unsigned_abs())].to_owned()
        } else {
            format!("{key:02}:00")
        };
        let t = Totals::of(&rows, target);
        let devices = cells(t.devices.iter().map(|&kwh| t.per_hour(kwh)));
        let _ = writeln!(
            out,
            "{label},{},{},{}{devices},{},{},{}",
            t.hours,
            t.per_hour(t.meter),
            kwh_cell(Some(t.peak.1)),
            t.per_hour(t.tracked),
            t.per_hour(t.not_measured),
            t.over
        );
    }
}

/// Each value after a comma.
fn cells(values: impl Iterator<Item = String>) -> String {
    values.fold(String::new(), |mut out, v| {
        out.push(',');
        out.push_str(&v);
        out
    })
}

const WEEKDAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];

fn kwh_cell(kwh: Option<Kwh>) -> String {
    kwh.map_or(String::new(), |k| format!("{:.2}", k.value()))
}

fn quality(q: Quality) -> &'static str {
    match q {
        Quality::Estimated => "estimated",
        Quality::Interpolated => "interpolated",
        Quality::Measured => "measured",
    }
}

fn yes_no(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_core::units::Kwh;
    use energybrain_view::history::fixtures::{hour, id, site, ts};
    use jiff::civil::date;

    use super::*;

    fn request(from: Option<&str>, to: Option<&str>, group: Option<Group>) -> Request {
        Request {
            from: from.map(str::to_owned),
            to: to.map(str::to_owned),
            group,
        }
    }

    #[test]
    fn the_default_is_the_last_seven_days() {
        let today = date(2026, 12, 10);
        assert_eq!(
            dates(&request(None, None, None), today),
            Ok((date(2026, 12, 4), today))
        );
        assert_eq!(
            dates(&request(None, Some("2026-11-30"), None), today),
            Ok((date(2026, 11, 24), date(2026, 11, 30)))
        );
        assert_eq!(
            dates(&request(Some("2026-12-10"), None, None), today),
            Ok((today, today))
        );
    }

    #[test]
    fn ranges_are_checked() {
        let today = date(2026, 12, 10);
        let bad = dates(&request(Some("2026-12-32"), None, None), today);
        assert!(bad.unwrap_err().starts_with("date \"2026-12-32\""));
        let bad = dates(&request(None, Some("tomorrow"), None), today);
        assert!(bad.unwrap_err().starts_with("date \"tomorrow\""));
        assert_eq!(
            dates(&request(Some("2026-12-11"), None, None), today),
            Err("from (2026-12-11) is after to (2026-12-10)".to_owned())
        );
        assert_eq!(
            dates(&request(Some("2026-11-09"), None, None), today),
            Err(
                "32 days is too many for group Hour: at most 31 (group by day, hour_of_day or \
                 weekday for longer ranges)"
                    .to_owned()
            )
        );
        assert_eq!(
            dates(&request(Some("2026-11-10"), None, None), today),
            Ok((date(2026, 11, 10), today))
        );
        for group in [Group::Day, Group::HourOfDay, Group::Weekday] {
            assert!(dates(&request(Some("2025-12-10"), None, Some(group)), today).is_ok());
            assert!(dates(&request(Some("2025-12-09"), None, Some(group)), today).is_err());
        }
    }

    #[test]
    fn the_instants_are_local_midnights() {
        let (from, to) = instants(&site(), date(2026, 10, 24), date(2026, 10, 25)).unwrap();
        assert_eq!(from, ts("2026-10-23T22:00:00Z"));
        assert_eq!(to, ts("2026-10-25T23:00:00Z"));
    }

    /// Hours around the October DST change (2026-10-25: 03:00 CEST → 02:00 CET).
    pub(crate) fn history() -> History {
        let kwh = |device: &str, at: &str, kwh: f64| {
            (id(device), HourStart::containing(ts(at)), Kwh::new(kwh))
        };
        History {
            hours: vec![
                // Saturday 17:00 and 18:00.
                hour("2026-10-24T15:00:00Z", 5.6, Quality::Measured),
                hour("2026-10-24T16:00:00Z", 3.1, Quality::Interpolated),
                // Sunday 02:00 twice; the floor reports more than the meter in the first.
                hour("2026-10-25T00:00:00Z", 0.8, Quality::Estimated),
                hour("2026-10-25T01:00:00Z", 1.0, Quality::Measured),
                // Monday 17:00.
                hour("2026-10-26T16:00:00Z", 4.0, Quality::Measured),
            ],
            device_hours: vec![
                kwh("bathroom", "2026-10-24T15:00:00Z", 1.2),
                kwh("car", "2026-10-24T15:00:00Z", 3.0),
                kwh("bathroom", "2026-10-24T16:00:00Z", 1.0),
                kwh("bathroom", "2026-10-25T00:00:00Z", 1.5),
                // Sunday 06:00: the floor reported, the meter didn't.
                kwh("bathroom", "2026-10-25T05:00:00Z", 0.4),
                kwh("bathroom", "2026-10-26T16:00:00Z", 0.9),
                // Not configured: left out.
                kwh("sauna", "2026-10-26T16:00:00Z", 6.0),
            ],
            ..History::default()
        }
    }

    fn snapshot(group: Group) -> String {
        table(
            &site(),
            date(2026, 10, 24),
            date(2026, 10, 26),
            group,
            &history(),
        )
    }

    #[test]
    fn per_hour() {
        insta::assert_snapshot!(snapshot(Group::Hour));
    }

    #[test]
    fn per_day() {
        insta::assert_snapshot!(snapshot(Group::Day));
    }

    #[test]
    fn by_hour_of_day() {
        insta::assert_snapshot!(snapshot(Group::HourOfDay));
    }

    #[test]
    fn by_weekday() {
        insta::assert_snapshot!(snapshot(Group::Weekday));
    }

    #[test]
    fn an_empty_range_is_a_header() {
        let out = table(
            &site(),
            date(2026, 12, 1),
            date(2026, 12, 1),
            Group::Hour,
            &History::default(),
        );
        assert!(out.ends_with(
            "# No energy recorded in this range: bathroom, basement, car, heat_pump.\n\
             # Empty cell: no data.\n\
             hour,meter_kwh,quality,tracked_kwh,not_measured_kwh,over_target\n"
        ));
    }

    #[test]
    fn with_every_device_reporting_none_is_named_silent() {
        let at = "2026-12-01T12:00:00Z";
        let history = History {
            hours: vec![hour(at, 2.0, Quality::Measured)],
            device_hours: ["bathroom", "basement", "car", "heat_pump"]
                .into_iter()
                .map(|d| (id(d), HourStart::containing(ts(at)), Kwh::new(0.25)))
                .collect(),
            ..History::default()
        };
        let out = table(
            &site(),
            date(2026, 12, 1),
            date(2026, 12, 1),
            Group::Hour,
            &history,
        );
        assert!(!out.contains("No energy recorded"), "{out}");
        assert!(out.ends_with("2026-12-01 13:00,2.00,measured,0.25,0.25,0.25,0.25,1.00,1.00,no\n"));
    }
}
