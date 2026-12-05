//! One device's page (`/devices/<id>`, PLAN.md §13): its samples for a day and that day's
//! events about it. The live state comes from the status stream, not from here.

use serde::{Deserialize, Serialize};

use crate::day::{DayPage, EventGroup, KindSamples};
use crate::events::{Filter, events_page};
use crate::fmt::LocalClock;
use crate::history::{DeviceKind, SiteDevice};

/// A device's day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DevicePage {
    /// The device's id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// Its kind.
    pub kind: DeviceKind,
    /// `YYYY-MM-DD`.
    pub date: String,
    /// "Sunday 15 November 2026".
    pub title: String,
    /// This page for the day before.
    pub prev: String,
    /// This page for the day after.
    pub next: String,
    /// This page for today, when this isn't today.
    pub today: Option<String>,
    /// Whether this is today (it keeps filling in).
    pub is_today: bool,
    /// First instant (Unix seconds).
    pub from: i64,
    /// First instant of the next day.
    pub to: i64,
    /// Local time for any instant in the day.
    pub clock: LocalClock,
    /// The day's hour starts (Unix seconds).
    pub hours: Vec<i64>,
    /// Sample times (Unix seconds).
    pub at: Vec<i64>,
    /// Its samples, `None` on a day it wasn't sampled.
    pub samples: Option<KindSamples>,
    /// The day's events about it, by hour, newest hour first.
    pub events: Vec<EventGroup>,
    /// The events page for this device and day.
    pub all_events: String,
}

/// The page for `device` on `day`.
pub fn device_page(device: &SiteDevice, day: &DayPage) -> DevicePage {
    let id = device.id.to_string();
    let href = |date: &str| format!("/devices/{id}?date={date}");
    let filter = Filter {
        kind: None,
        device: Some(id.clone()),
    };
    let events = events_page(day, &filter);
    DevicePage {
        name: device.name.clone(),
        kind: device.kind,
        date: day.date.clone(),
        title: day.title.clone(),
        prev: href(&day.prev),
        next: href(&day.next),
        today: (!day.is_today).then(|| format!("/devices/{id}")),
        is_today: day.is_today,
        from: day.from,
        to: day.to,
        clock: day.clock.clone(),
        hours: day.hours.iter().map(|h| h.start).collect(),
        at: day.samples.at.clone(),
        samples: day
            .devices
            .iter()
            .find(|d| d.id == id)
            .map(|d| d.detail.clone()),
        events: events.groups,
        all_events: format!("/events?date={}&device={id}", day.date),
        id,
    }
}

#[cfg(test)]
mod tests {
    use energybrain_core::ids::DeviceId;
    use jiff::civil::date;

    use super::*;
    use crate::day::day_page;
    use crate::history::fixtures::{day_history, site};
    use crate::history::{day_range, day_view};

    fn day(today: jiff::civil::Date) -> DayPage {
        let site = site();
        let d = date(2026, 11, 15);
        let range = day_range(&site.calendar, d).unwrap();
        day_page(&site, &day_view(&site, d, range, today, day_history()))
    }

    fn device(id: &str, kind: DeviceKind) -> SiteDevice {
        SiteDevice {
            id: DeviceId::new(id).unwrap(),
            name: format!("The {id}"),
            kind,
        }
    }

    #[test]
    fn a_floor_gets_its_samples_and_the_day_links_keep_the_device() {
        let page = device_page(
            &device("bathroom", DeviceKind::Floor),
            &day(date(2026, 11, 15)),
        );
        assert_eq!(
            (page.id.as_str(), page.name.as_str()),
            ("bathroom", "The bathroom")
        );
        assert_eq!(page.kind, DeviceKind::Floor);
        assert!(
            page.samples
                .as_ref()
                .and_then(KindSamples::as_floor)
                .is_some()
        );
        assert_eq!(
            page.at.len(),
            page.samples
                .as_ref()
                .and_then(KindSamples::as_floor)
                .unwrap()
                .reported
                .len()
        );
        assert_eq!(page.hours.len(), 24);
        assert_eq!(
            (
                page.prev.as_str(),
                page.next.as_str(),
                page.today.as_deref()
            ),
            (
                "/devices/bathroom?date=2026-11-14",
                "/devices/bathroom?date=2026-11-16",
                None
            )
        );
        assert_eq!(page.all_events, "/events?date=2026-11-15&device=bathroom");
        assert!(page.is_today);
    }

    #[test]
    fn a_device_without_samples_that_day_still_has_a_page() {
        let page = device_page(
            &device("nowhere", DeviceKind::Monitor),
            &day(date(2026, 11, 20)),
        );
        assert_eq!(page.samples, None);
        assert_eq!(page.events, vec![]);
        assert_eq!(page.today.as_deref(), Some("/devices/nowhere"));
        assert!(!page.is_today);
    }
}
