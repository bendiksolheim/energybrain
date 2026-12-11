//! The `month` tool (PLAN.md §16): what the capacity tariff bills for a month (its top days,
//! their average and the tier), the hours against the target and what used the energy of
//! those over it, and every day's energy and peak hour. Notes, then a CSV table of days.

use std::fmt::Write as _;

use energybrain_core::tariff::Tier;
use energybrain_view::history::{self, MonthView, Site};
use jiff::Timestamp;
use jiff::civil::Date;
use rmcp::schemars;
use serde::Deserialize;

use crate::range::zone_name;

/// The `month` tool's arguments.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct Request {
    /// The month, `YYYY-MM` (default: this month).
    pub month: Option<String>,
}

/// The first day of the month `request` asks for, this month by default.
pub fn first_day(request: &Request, today: Date) -> Result<Date, String> {
    request.month.as_deref().map_or_else(
        || Ok(today.first_of_month()),
        |m| history::parse_month(m).map_err(String::from),
    )
}

/// `"2–5 kW, 233 kr/month"`.
fn tier(t: &Tier) -> String {
    let (from, price) = (t.from.value(), t.price.value());
    match t.to {
        Some(to) => format!("{from}–{} kW, {price} kr/month", to.value()),
        None => format!("{from} kW and up, {price} kr/month"),
    }
}

/// The table for `view`.
pub fn table(site: &Site, view: &MonthView) -> String {
    let tz = site.calendar.time_zone();
    let local = |t: Timestamp| t.to_zoned_datetime(tz.clone());
    let mut out = String::new();
    let running = if view.today < view.days.date.last().copied().unwrap_or(view.today) {
        format!(", through today {} (still running)", view.today)
    } else {
        String::new()
    };
    let _ = writeln!(
        out,
        "# Month {} ({} local time){running}.",
        view.month,
        zone_name(site)
    );
    let _ = writeln!(
        out,
        "# Capacity tariff: the month's tier is set by the average of its 3 highest days, each \
         counting its highest hour's kWh (= average kW)."
    );
    let top: Vec<String> = view
        .top_days
        .iter()
        .map(|d| {
            format!(
                "{} {:.2} kWh at {}",
                d.date,
                d.kwh.value(),
                local(d.hour.start()).strftime("%H:%M")
            )
        })
        .collect();
    if top.is_empty() {
        let _ = writeln!(out, "# No hours with meter data yet.");
    } else {
        let _ = writeln!(
            out,
            "# Top days: {}; average {:.2} kW: tier {}.",
            top.join(", "),
            view.top_average.value(),
            tier(&view.tier)
        );
    }
    let target = site.tariff.tiers().find(|t| t.to == Some(view.target));
    let o = &view.over;
    let _ = writeln!(
        out,
        "# Target: at most {:.1} kWh in an hour{}. {} hours with meter data, {} over the \
         target; those used {:.2} kWh, {:.2} kWh of it above the target.",
        view.target.value(),
        target.map_or_else(String::new, |t| format!(" (tier {})", tier(&t))),
        o.hours,
        o.over,
        o.energy.value(),
        o.above.value()
    );
    if o.over > 0 {
        let parts: Vec<String> = o
            .parts
            .iter()
            .map(|p| format!("{} {:.2} kWh", p.name, p.energy.value()))
            .collect();
        let _ = writeln!(
            out,
            "# What used the energy of the hours over the target: {}.",
            parts.join(", ")
        );
    }
    let _ = writeln!(
        out,
        "# energy_kwh: the day's known hours added up. top_day: one of the days the tier is \
         set by. Empty cell: no data."
    );
    let _ = writeln!(out, "date,weekday,energy_kwh,peak_kwh,peak_hour,top_day");
    let d = &view.days;
    for (i, date) in d.date.iter().enumerate().filter(|(_, d)| **d <= view.today) {
        let kwh = |v: Option<f64>| v.map_or(String::new(), |v| format!("{v:.2}"));
        let peak_hour =
            d.peak_hour[i].map_or(String::new(), |t| local(t).strftime("%H:%M").to_string());
        let _ = writeln!(
            out,
            "{date},{},{},{},{peak_hour},{}",
            date.strftime("%a"),
            kwh(d.energy.values[i]),
            kwh(d.peak.values[i]),
            if d.top[i] { "yes" } else { "no" }
        );
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_core::energy::Quality;
    use energybrain_core::time::HourStart;
    use energybrain_core::units::Kwh;
    use energybrain_view::history::fixtures::{hour, id, site, ts};
    use energybrain_view::history::{History, month_range, month_view};
    use jiff::civil::date;

    use super::*;

    /// The first days of November 2026: one hour over the target, with the car charging.
    pub(crate) fn history() -> History {
        History {
            hours: vec![
                hour("2026-11-01T16:00:00Z", 6.0, Quality::Measured),
                hour("2026-11-01T17:00:00Z", 3.0, Quality::Measured),
                hour("2026-11-02T06:00:00Z", 4.5, Quality::Interpolated),
                hour("2026-11-04T16:00:00Z", 2.5, Quality::Estimated),
            ],
            device_hours: vec![
                (
                    id("car"),
                    HourStart::containing(ts("2026-11-01T16:00:00Z")),
                    Kwh::new(3.5),
                ),
                (
                    id("bathroom"),
                    HourStart::containing(ts("2026-11-01T16:00:00Z")),
                    Kwh::new(1.0),
                ),
            ],
            ..History::default()
        }
    }

    fn view(day: Date, today: Date, history: &History) -> MonthView {
        let range = month_range(&site().calendar, day).unwrap();
        month_view(&site(), day, range, today, history)
    }

    #[test]
    fn a_running_month() {
        let out = table(
            &site(),
            &view(date(2026, 11, 1), date(2026, 11, 4), &history()),
        );
        insta::assert_snapshot!(out);
    }

    #[test]
    fn an_empty_month_has_no_top_days() {
        let out = table(
            &site(),
            &view(date(2026, 9, 1), date(2026, 11, 4), &History::default()),
        );
        assert!(
            out.starts_with("# Month 2026-09 (Europe/Oslo local time).\n"),
            "{out}"
        );
        assert!(out.contains("# No hours with meter data yet.\n"), "{out}");
        assert!(!out.contains("What used"), "{out}");
        assert!(
            out.ends_with("2026-09-30,Wed,,,,no\n"),
            "a past month has every day"
        );
    }

    #[test]
    fn months_are_parsed() {
        let today = date(2026, 11, 15);
        let request = |m: Option<&str>| Request {
            month: m.map(str::to_owned),
        };
        assert_eq!(first_day(&request(None), today), Ok(date(2026, 11, 1)));
        assert_eq!(
            first_day(&request(Some("2026-02")), today),
            Ok(date(2026, 2, 1))
        );
        assert!(
            first_day(&request(Some("February")), today)
                .unwrap_err()
                .starts_with("month \"February\"")
        );
    }

    #[test]
    fn the_top_tier_is_open_ended() {
        let top = site().tariff.tiers().last().unwrap();
        assert_eq!(tier(&top), "10 kW and up, 585 kr/month");
    }
}
