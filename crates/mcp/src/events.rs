//! The `events` tool: the guard's decisions, overrides and mode changes as CSV
//! rows, oldest first, described like the web app's events page.

use std::fmt::Write as _;

use energybrain_view::day::{EventCategory, event_row};
use energybrain_view::fmt::{DASH, LocalClock};
use energybrain_view::history::{EventFilter, Site};
use jiff::civil::Date;
use jiff::{SignedDuration, Timestamp};
use rmcp::schemars;
use serde::Deserialize;

use crate::range::{field, zone_name};

/// Most days one call covers.
pub const MAX_DAYS: i32 = 31;

/// The `events` tool's arguments.
#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct Request {
    /// First local date, `YYYY-MM-DD` (default: six days before `to`).
    pub from: Option<String>,
    /// Last local date, inclusive, `YYYY-MM-DD` (default: today). At most 31 days.
    pub to: Option<String>,
    /// Only events of this kind.
    pub kind: Option<Kind>,
    /// Only this device's events (its id, as in `setup`).
    pub device: Option<String>,
}

/// What sort of event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A heater shed, or the charger limited or paused.
    Shed,
    /// A heater or the charger given back.
    Release,
    /// The user's own setpoint or charger limit (the guard leaves the device alone), and its
    /// end.
    Override,
    /// The hour's limit could not be reached by shedding, or the month's tier was lost and
    /// the limit raised to the next tier's bound.
    Limit,
    /// The mode changed.
    Mode,
}

impl Kind {
    fn category(self) -> EventCategory {
        match self {
            Self::Shed => EventCategory::Shed,
            Self::Release => EventCategory::Release,
            Self::Override => EventCategory::Override,
            Self::Limit => EventCategory::Limit,
            Self::Mode => EventCategory::Mode,
        }
    }
}

/// What to read for `request`: one more than `limit` events, to tell whether there were
/// more. An unknown device is an error naming the known ones.
pub fn filter(site: &Site, request: &Request, limit: usize) -> Result<EventFilter, String> {
    let device = match &request.device {
        None => None,
        Some(name) => Some(
            site.devices
                .iter()
                .find(|d| d.id.as_str() == name)
                .map(|d| d.id.clone())
                .ok_or_else(|| {
                    let known: Vec<_> = site.devices.iter().map(|d| d.id.as_str()).collect();
                    format!("no device {name:?}; the devices are {}", known.join(", "))
                })?,
        ),
    };
    Ok(EventFilter {
        kinds: request.kind.map(|k| k.category().stored_kinds()),
        device,
        limit: limit + 1,
    })
}

/// The table of `events` (newest first, as read with `filter`'s [`EventFilter`]) between
/// the instants `[start, end)` of the local dates `[from, to]`: at most `limit`, the newest.
pub fn table(
    site: &Site,
    (from, to): (Date, Date),
    (start, end): (Timestamp, Timestamp),
    request: &Request,
    events: &[(Timestamp, serde_json::Value)],
    limit: usize,
) -> String {
    let tz = site.calendar.time_zone();
    let hours: Vec<Timestamp> = std::iter::successors(Some(start), |t| {
        t.checked_add(SignedDuration::from_hours(1))
            .ok()
            .filter(|t| *t < end)
    })
    .collect();
    let clock = LocalClock::of(tz, &hours);
    let shown = &events[..events.len().min(limit)];

    let mut out = String::new();
    let mut matching = String::new();
    if let Some(kind) = request.kind {
        let _ = write!(matching, ", kind {}", kind.category().key());
    }
    if let Some(device) = &request.device {
        let _ = write!(matching, ", device {device}");
    }
    let _ = writeln!(
        out,
        "# Events, {from} to {to} ({} local time), oldest first: {}{matching}.",
        zone_name(site),
        shown.len()
    );
    if events.len() > limit {
        let _ = writeln!(
            out,
            "# More than {limit} events match: only the newest {limit} are shown. Narrow the \
             range, or filter by kind or device."
        );
    }
    let _ = writeln!(
        out,
        "# mode: active (the guard acts) or observe (it only says what it would have done, \
         \"Would shed\")."
    );
    let _ = writeln!(
        out,
        "# kind: shed (a heater shed, or the charger limited or paused), release, override \
         (the user's own setpoint or charger limit, and its end), limit (shedding could not \
         keep the hour within its limit), mode."
    );
    let _ = writeln!(out, "time,mode,kind,device,event,detail");
    for (at, e) in shown.iter().rev() {
        let row = event_row(&clock, e);
        let device = if row.device == DASH { "" } else { &row.device };
        let _ = writeln!(
            out,
            "{},{},{},{},{},{}",
            time_label(site, *at),
            e["mode"].as_str().unwrap_or_default(),
            row.category.key(),
            field(device),
            field(&row.what),
            field(&row.detail)
        );
    }
    out
}

/// Local `YYYY-MM-DD HH:MM:SS`, with the UTC offset in an hour that happens twice (the hour
/// clocks go back).
fn time_label(site: &Site, at: Timestamp) -> String {
    let tz = site.calendar.time_zone();
    let hour = |t: Timestamp| {
        t.to_zoned_datetime(tz.clone())
            .strftime("%Y-%m-%d %H")
            .to_string()
    };
    let local = at.to_zoned_datetime(tz.clone());
    let hour_away = SignedDuration::from_hours(1);
    let repeated = [at.checked_sub(hour_away), at.checked_add(hour_away)]
        .into_iter()
        .flatten()
        .any(|t| hour(t) == hour(at));
    let format = if repeated {
        "%Y-%m-%d %H:%M:%S %:z"
    } else {
        "%Y-%m-%d %H:%M:%S"
    };
    local.strftime(format).to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_core::guard::{GuardEvent, ReleaseReason};
    use energybrain_core::io::{Event, EventKind};
    use energybrain_core::mode::Mode;
    use energybrain_core::units::{Ampere, Celsius, Kw, Kwh};
    use energybrain_view::history::fixtures::{id, site, ts};
    use jiff::civil::date;

    use super::*;

    fn event(at: &str, mode: Mode, kind: EventKind) -> (Timestamp, serde_json::Value) {
        let at = ts(at);
        (at, serde_json::to_value(Event { at, mode, kind }).unwrap())
    }

    /// Events around the October DST change (2026-10-25: 03:00 CEST → 02:00 CET), newest
    /// first like the store returns them.
    pub(crate) fn events() -> Vec<(Timestamp, serde_json::Value)> {
        let guard = |event| EventKind::Guard { event };
        vec![
            event(
                "2026-10-26T16:30:00Z",
                Mode::Active,
                EventKind::ChargerOverride {
                    device: id("car"),
                    current: Ampere::new(8.0),
                    until: ts("2026-10-26T18:30:00Z"),
                },
            ),
            event(
                "2026-10-26T16:10:00Z",
                Mode::Active,
                guard(GuardEvent::ChargerLimit {
                    device: id("car"),
                    current: Ampere::new(6.0),
                    saving: Kw::new(0.9),
                    projected: Kwh::new(5.4),
                    limit: Kwh::new(4.7),
                }),
            ),
            event(
                "2026-10-26T16:05:00Z",
                Mode::Observe,
                EventKind::ModeChanged {
                    from: Mode::Observe,
                    to: Mode::Active,
                },
            ),
            // Sunday 02:00 twice.
            event(
                "2026-10-25T01:20:00Z",
                Mode::Observe,
                guard(GuardEvent::Release {
                    device: id("bathroom"),
                    reason: ReleaseReason::BelowLimit,
                }),
            ),
            event(
                "2026-10-25T00:40:00Z",
                Mode::Observe,
                guard(GuardEvent::Shed {
                    device: id("bathroom"),
                    load: Kw::new(1.5),
                    projected: Kwh::new(5.2),
                    limit: Kwh::new(4.7),
                }),
            ),
            event(
                "2026-10-24T15:50:00Z",
                Mode::Observe,
                guard(GuardEvent::LimitUnreachable {
                    projected: Kwh::new(6.1),
                    limit: Kwh::new(4.7),
                    available: Kwh::new(0.4),
                }),
            ),
            event(
                "2026-10-24T15:20:00Z",
                Mode::Observe,
                EventKind::Override {
                    device: id("basement"),
                    value: Celsius::new(18.0),
                    until: ts("2026-10-24T17:20:00Z"),
                },
            ),
        ]
    }

    fn table_of(
        request: &Request,
        events: &[(Timestamp, serde_json::Value)],
        limit: usize,
    ) -> String {
        let (from, to) = (date(2026, 10, 24), date(2026, 10, 26));
        let range = crate::range::instants(&site(), from, to).unwrap();
        table(&site(), (from, to), range, request, events, limit)
    }

    #[test]
    fn oldest_first() {
        insta::assert_snapshot!(table_of(&Request::default(), &events(), 1000));
    }

    #[test]
    fn a_cap_keeps_the_newest_and_says_so() {
        let request = Request {
            kind: Some(Kind::Shed),
            device: Some("car".to_owned()),
            ..Request::default()
        };
        let out = table_of(&request, &events()[..3], 2);
        assert!(
            out.starts_with(
                "# Events, 2026-10-24 to 2026-10-26 (Europe/Oslo local time), oldest first: 2, \
                 kind shed, device car.\n\
                 # More than 2 events match: only the newest 2 are shown."
            ),
            "{out}"
        );
        let last = out.lines().last().unwrap();
        assert!(
            last.starts_with("2026-10-26 17:30:00,active,override,car,Temporary limit,"),
            "{out}"
        );
        assert!(!out.contains("Mode changed"), "{out}");
    }

    #[test]
    fn filters_name_known_devices_only() {
        let request = |kind, device: Option<&str>| Request {
            kind,
            device: device.map(str::to_owned),
            ..Request::default()
        };
        assert_eq!(
            filter(&site(), &request(Some(Kind::Override), Some("car")), 1000),
            Ok(EventFilter {
                kinds: Some(&["override", "override_expired", "charger_override"]),
                device: Some(id("car")),
                limit: 1001,
            })
        );
        assert_eq!(
            filter(&site(), &request(None, None), 10),
            Ok(EventFilter {
                kinds: None,
                device: None,
                limit: 11,
            })
        );
        assert_eq!(
            filter(&site(), &request(None, Some("sauna")), 10),
            Err(
                "no device \"sauna\"; the devices are bathroom, basement, car, heat_pump"
                    .to_owned()
            )
        );
        let kinds: Vec<_> = [Kind::Shed, Kind::Release, Kind::Limit, Kind::Mode]
            .map(Kind::category)
            .into();
        assert_eq!(
            kinds,
            [
                EventCategory::Shed,
                EventCategory::Release,
                EventCategory::Limit,
                EventCategory::Mode
            ]
        );
    }
}
