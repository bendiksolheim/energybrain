//! The events page (PLAN.md §13): one day's events, filtered by category and device through
//! the query string (`/events?date=…&kind=…&device=…`), so the chips are plain links.

use serde::{Deserialize, Serialize};

use crate::day::{DayPage, EventCategory, EventGroup};

/// A filter chip: a link that turns its filter on, or off again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chip {
    /// "Sheds", or a device's id.
    pub label: String,
    /// How many of the day's events it matches (with the other filter applied).
    pub count: usize,
    /// Whether it is the active filter.
    pub on: bool,
    /// Where tapping it goes.
    pub href: String,
}

/// One day of events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventsPage {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// "Sunday 15 November 2026".
    pub title: String,
    /// The day before, keeping the filters.
    pub prev: String,
    /// The day after, keeping the filters.
    pub next: String,
    /// Today with the filters, when this isn't today.
    pub today: Option<String>,
    /// Whether this is today (it keeps filling in).
    pub is_today: bool,
    /// One chip per category that occurs this day.
    pub kinds: Vec<Chip>,
    /// One chip per device that occurs this day, by id.
    pub devices: Vec<Chip>,
    /// The matching events by hour, newest hour first; hours without a match are left out.
    pub groups: Vec<EventGroup>,
    /// How many events match.
    pub shown: usize,
    /// How many events the day has.
    pub total: usize,
}

/// The filters from the query string; unknown values match nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// A category's key.
    pub kind: Option<String>,
    /// A device's id.
    pub device: Option<String>,
}

impl Filter {
    fn href(&self, date: Option<&str>) -> String {
        let parts: Vec<String> = [
            date.map(|d| format!("date={d}")),
            self.kind.as_ref().map(|k| format!("kind={k}")),
            self.device.as_ref().map(|d| format!("device={d}")),
        ]
        .into_iter()
        .flatten()
        .collect();
        if parts.is_empty() {
            "/events".to_owned()
        } else {
            format!("/events?{}", parts.join("&"))
        }
    }

    fn matches(&self, category: EventCategory, device: &str) -> bool {
        self.kind.as_deref().is_none_or(|k| k == category.key())
            && self.device.as_deref().is_none_or(|d| d == device)
    }
}

/// The events page for `day`, filtered by `filter`.
pub fn events_page(day: &DayPage, filter: &Filter) -> EventsPage {
    let rows = || day.events.iter().flat_map(|g| &g.rows);
    let date = Some(day.date.as_str());
    let toggle = |f: Filter| f.href(date);

    let mut categories: Vec<EventCategory> = rows().map(|r| r.category).collect();
    categories.sort();
    categories.dedup();
    let kinds = categories
        .into_iter()
        .map(|c| {
            let on = filter.kind.as_deref() == Some(c.key());
            let kind = (!on).then(|| c.key().to_owned());
            let others = Filter {
                kind: None,
                ..filter.clone()
            };
            Chip {
                label: c.label().to_owned(),
                count: rows()
                    .filter(|r| r.category == c && others.matches(c, &r.device))
                    .count(),
                on,
                href: toggle(Filter {
                    kind,
                    ..filter.clone()
                }),
            }
        })
        .collect();

    let mut ids: Vec<&str> = rows()
        .map(|r| r.device.as_str())
        .filter(|d| *d != crate::fmt::DASH)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    let devices = ids
        .into_iter()
        .map(|id| {
            let on = filter.device.as_deref() == Some(id);
            let device = (!on).then(|| id.to_owned());
            let others = Filter {
                device: None,
                ..filter.clone()
            };
            Chip {
                label: id.to_owned(),
                count: rows()
                    .filter(|r| r.device == id && others.matches(r.category, &r.device))
                    .count(),
                on,
                href: toggle(Filter {
                    device,
                    ..filter.clone()
                }),
            }
        })
        .collect();

    let groups: Vec<EventGroup> = day
        .events
        .iter()
        .filter_map(|g| {
            let rows: Vec<_> = g
                .rows
                .iter()
                .filter(|r| filter.matches(r.category, &r.device))
                .cloned()
                .collect();
            (!rows.is_empty()).then(|| EventGroup { rows, ..g.clone() })
        })
        .collect();
    EventsPage {
        date: day.date.clone(),
        title: day.title.clone(),
        prev: filter.href(Some(&day.prev)),
        next: filter.href(Some(&day.next)),
        today: (!day.is_today).then(|| filter.href(None)),
        is_today: day.is_today,
        kinds,
        devices,
        shown: groups.iter().map(|g| g.rows.len()).sum(),
        total: rows().count(),
        groups,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::day::EventRow;

    fn row(category: EventCategory, device: &str) -> EventRow {
        EventRow {
            at: 0,
            category,
            time: "17:05".to_owned(),
            what: category.label().to_owned(),
            device: device.to_owned(),
            detail: String::new(),
        }
    }

    fn day(today: bool) -> DayPage {
        let group = |hour, rows| EventGroup {
            hour,
            title: format!("{hour}:00"),
            summary: String::new(),
            over: false,
            rows,
        };
        DayPage {
            date: "2026-11-15".to_owned(),
            title: "Sunday 15 November 2026".to_owned(),
            prev: "2026-11-14".to_owned(),
            next: "2026-11-16".to_owned(),
            is_today: today,
            time_zone: "Europe/Oslo".to_owned(),
            from: 0,
            to: 0,
            clock: crate::fmt::LocalClock::default(),
            hours: vec![],
            samples: crate::day::Samples::default(),
            devices: vec![],
            events: vec![
                group(
                    18,
                    vec![
                        row(EventCategory::Release, "bathroom"),
                        row(EventCategory::Shed, "car"),
                    ],
                ),
                group(
                    17,
                    vec![
                        row(EventCategory::Shed, "bathroom"),
                        row(EventCategory::Mode, crate::fmt::DASH),
                    ],
                ),
            ],
        }
    }

    fn chips(c: &[Chip]) -> Vec<(&str, usize, bool, &str)> {
        c.iter()
            .map(|c| (c.label.as_str(), c.count, c.on, c.href.as_str()))
            .collect()
    }

    #[test]
    fn unfiltered_the_page_shows_every_event_and_offers_every_filter() {
        let p = events_page(&day(false), &Filter::default());
        assert_eq!((p.shown, p.total, p.groups.len()), (4, 4, 2));
        assert_eq!(
            chips(&p.kinds),
            [
                ("Sheds", 2, false, "/events?date=2026-11-15&kind=shed"),
                ("Releases", 1, false, "/events?date=2026-11-15&kind=release"),
                ("Mode", 1, false, "/events?date=2026-11-15&kind=mode"),
            ]
        );
        assert_eq!(
            chips(&p.devices),
            [
                (
                    "bathroom",
                    2,
                    false,
                    "/events?date=2026-11-15&device=bathroom"
                ),
                ("car", 1, false, "/events?date=2026-11-15&device=car"),
            ]
        );
        assert_eq!(
            (p.prev.as_str(), p.next.as_str(), p.today.as_deref()),
            (
                "/events?date=2026-11-14",
                "/events?date=2026-11-16",
                Some("/events")
            )
        );
        assert!(events_page(&day(true), &Filter::default()).today.is_none());
    }

    #[test]
    fn filters_combine_and_chips_toggle_them() {
        let filter = Filter {
            kind: Some("shed".to_owned()),
            device: Some("bathroom".to_owned()),
        };
        let p = events_page(&day(true), &filter);
        // Only the 17:00 hour has a bathroom shed.
        assert_eq!((p.shown, p.total, p.groups.len()), (1, 4, 1));
        assert_eq!(p.groups[0].hour, 17);
        // Counts take the other filter into account; tapping an active chip turns it off.
        assert_eq!(
            chips(&p.kinds),
            [
                ("Sheds", 1, true, "/events?date=2026-11-15&device=bathroom"),
                (
                    "Releases",
                    1,
                    false,
                    "/events?date=2026-11-15&kind=release&device=bathroom"
                ),
                (
                    "Mode",
                    0,
                    false,
                    "/events?date=2026-11-15&kind=mode&device=bathroom"
                ),
            ]
        );
        assert_eq!(
            chips(&p.devices),
            [
                ("bathroom", 1, true, "/events?date=2026-11-15&kind=shed"),
                (
                    "car",
                    1,
                    false,
                    "/events?date=2026-11-15&kind=shed&device=car"
                ),
            ]
        );
        // The pager keeps the filters.
        assert_eq!(p.prev, "/events?date=2026-11-14&kind=shed&device=bathroom");
        // An unknown filter matches nothing.
        let none = events_page(
            &day(true),
            &Filter {
                kind: Some("nope".to_owned()),
                device: None,
            },
        );
        assert_eq!((none.shown, none.groups.len()), (0, 0));
    }

    #[test]
    fn every_category_has_a_key_and_a_label() {
        let keys: Vec<_> = EventCategory::ALL.iter().map(|c| c.key()).collect();
        assert_eq!(
            keys,
            ["shed", "release", "override", "limit", "mode", "other"]
        );
        assert!(EventCategory::ALL.iter().all(|c| !c.label().is_empty()));
    }
}
