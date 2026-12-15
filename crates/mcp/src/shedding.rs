//! The `shedding` tool: how many minutes the guard held each heater below its
//! normal setpoint in Active mode, out of the minutes sampled, per hour or grouped. Read from
//! the per-minute samples (`ShedHour`), so it reaches back as far as they are kept.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use energybrain_core::time::HourStart;
use energybrain_view::history::{DeviceKind, ShedHour, Site, SiteDevice};
use jiff::civil::Date;
use rmcp::schemars;
use serde::Deserialize;

use crate::range::{Group, cells, group_key, group_label, hour_labels, zone_name};

/// The `shedding` tool's arguments.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct Request {
    /// First local date, `YYYY-MM-DD` (default: six days before `to`).
    pub from: Option<String>,
    /// Last local date, inclusive, `YYYY-MM-DD` (default: today).
    pub to: Option<String>,
    /// `hour` (default; at most 31 days), or `day`, `hour_of_day`, `weekday` (minutes added
    /// up; at most 366 days).
    pub group: Option<Group>,
}

/// One hour: the minutes sampled (the most of any heater) and each heater's shed minutes.
struct Hour {
    at: HourStart,
    sampled: u32,
    shed: Vec<Option<u32>>,
}

/// The table for the local dates `[from, to]` from `rows` (read with `Detail::Shed`).
pub fn table(site: &Site, from: Date, to: Date, group: Group, rows: &[ShedHour]) -> String {
    let heaters: Vec<_> = site
        .devices
        .iter()
        .filter(|d| d.kind == DeviceKind::Heater)
        .collect();
    let mut hours: BTreeMap<HourStart, Hour> = BTreeMap::new();
    // Each heater's (shed, sampled) minutes over the range.
    let mut totals = vec![(0, 0); heaters.len()];
    for r in rows {
        let Some(i) = heaters.iter().position(|f| f.id == r.device) else {
            continue;
        };
        let h = hours.entry(r.hour).or_insert_with(|| Hour {
            at: r.hour,
            sampled: 0,
            shed: vec![None; heaters.len()],
        });
        h.sampled = h.sampled.max(r.sampled);
        h.shed[i] = Some(r.shed);
        totals[i].0 += r.shed;
        totals[i].1 += r.sampled;
    }
    let hours: Vec<Hour> = hours.into_values().collect();

    let mut out = notes(site, from, to, group, hours.len(), &heaters, &totals);
    let heaters = cells(
        heaters
            .iter()
            .map(|f| format!("{}_shed_min", f.id.as_str())),
    );
    if group == Group::Hour {
        let _ = writeln!(out, "# Empty cell: the heater was not sampled that hour.");
        let _ = writeln!(out, "hour,sampled_min{heaters}");
        let starts: Vec<HourStart> = hours.iter().map(|h| h.at).collect();
        for (h, label) in hours.iter().zip(hour_labels(site, &starts)) {
            let shed = cells(
                h.shed
                    .iter()
                    .map(|m| m.map_or(String::new(), |m| m.to_string())),
            );
            let _ = writeln!(out, "{label},{}{shed}", h.sampled);
        }
        return out;
    }
    let _ = writeln!(out, "{},hours,sampled_min{heaters}", group.key());
    if group == Group::Day {
        let mut days: BTreeMap<Date, Vec<&Hour>> = BTreeMap::new();
        for h in &hours {
            days.entry(site.calendar.date_of(h.at)).or_default().push(h);
        }
        for (date, rows) in days {
            let label = format!("{date},{}", date.strftime("%a"));
            sum_row(&mut out, &label, &rows);
        }
    } else {
        let mut groups: BTreeMap<i8, Vec<&Hour>> = BTreeMap::new();
        for h in &hours {
            groups
                .entry(group_key(site, h.at, group))
                .or_default()
                .push(h);
        }
        for (key, rows) in groups {
            sum_row(&mut out, &group_label(key, group), &rows);
        }
    }
    out
}

/// The `#` lines above the table: what it is, how to read it and each heater's total.
fn notes(
    site: &Site,
    from: Date,
    to: Date,
    group: Group,
    hours: usize,
    heaters: &[&SiteDevice],
    totals: &[(u32, u32)],
) -> String {
    let mut out = String::new();
    let what = match group {
        Group::Hour => "per hour",
        Group::Day => "per day",
        Group::HourOfDay => "added up by hour of the day",
        Group::Weekday => "added up by weekday",
    };
    let _ = writeln!(
        out,
        "# Minutes each heater was shed, {what}, {from} to {to} ({} local time); {} hours with \
         samples.",
        zone_name(site),
        hours
    );
    let _ = writeln!(
        out,
        "# Shed: the guard held the heater below its normal setpoint, in Active mode only. \
         sampled_min: the minutes energybrain sampled (once a minute while running, Observe \
         mode included); shed minutes are out of those."
    );
    let _ = writeln!(
        out,
        "# Samples are kept for 90 days by default: older days have none."
    );
    let total: Vec<String> = heaters
        .iter()
        .zip(totals)
        .map(|(f, &(shed, sampled))| {
            if sampled == 0 {
                format!("{} not sampled", f.id.as_str())
            } else {
                format!(
                    "{} {:.1} h shed of {:.1} h sampled ({:.0} %)",
                    f.id.as_str(),
                    f64::from(shed) / 60.0,
                    f64::from(sampled) / 60.0,
                    f64::from(shed) / f64::from(sampled) * 100.0
                )
            }
        })
        .collect();
    let _ = writeln!(out, "# In total: {}.", total.join("; "));
    out
}

/// `label`, the number of hours, and the minutes of `rows` added up (a heater's missing hour
/// as 0).
fn sum_row(out: &mut String, label: &str, rows: &[&Hour]) {
    let sampled: u32 = rows.iter().map(|h| h.sampled).sum();
    let shed = (0..rows[0].shed.len()).map(|i| {
        rows.iter()
            .map(|h| h.shed[i].unwrap_or(0))
            .sum::<u32>()
            .to_string()
    });
    let _ = writeln!(out, "{label},{},{sampled}{}", rows.len(), cells(shed));
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_view::history::fixtures::{id, site, ts};
    use jiff::civil::date;

    use super::*;

    /// Shed minutes around the October DST change (2026-10-25: 03:00 CEST → 02:00 CET).
    pub(crate) fn rows() -> Vec<ShedHour> {
        let row = |device: &str, at: &str, shed: u32, sampled: u32| {
            ShedHour::from((id(device), HourStart::containing(ts(at)), shed, sampled))
        };
        vec![
            // Saturday 17:00 and 18:00.
            row("bathroom", "2026-10-24T15:00:00Z", 40, 60),
            row("basement", "2026-10-24T15:00:00Z", 10, 60),
            row("bathroom", "2026-10-24T16:00:00Z", 20, 60),
            row("basement", "2026-10-24T16:00:00Z", 0, 60),
            // Sunday 02:00 twice; the basement wasn't sampled in the first.
            row("bathroom", "2026-10-25T00:00:00Z", 0, 30),
            row("bathroom", "2026-10-25T01:00:00Z", 5, 60),
            row("basement", "2026-10-25T01:00:00Z", 0, 60),
            // Monday 17:00.
            row("bathroom", "2026-10-26T16:00:00Z", 60, 60),
            row("basement", "2026-10-26T16:00:00Z", 30, 60),
            // Not a configured heater: left out.
            row("sauna", "2026-10-26T16:00:00Z", 60, 60),
        ]
    }

    fn snapshot(group: Group) -> String {
        table(
            &site(),
            date(2026, 10, 24),
            date(2026, 10, 26),
            group,
            &rows(),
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
    fn without_samples_heaters_are_named_not_sampled() {
        let out = table(
            &site(),
            date(2026, 12, 1),
            date(2026, 12, 1),
            Group::Day,
            &[],
        );
        assert!(
            out.ends_with(
                "# In total: bathroom not sampled; basement not sampled.\n\
                 date,weekday,hours,sampled_min,bathroom_shed_min,basement_shed_min\n"
            ),
            "{out}"
        );
    }
}
