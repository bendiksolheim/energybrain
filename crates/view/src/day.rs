//! The day page: a [`DayView`] turned into what the browser draws, with every label and
//! description already written.

use energybrain_core::energy::Quality;
use energybrain_core::guard::GuardStatus;
use energybrain_core::units::Kwh;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::fmt::{LocalClock, num, qty};
use crate::history::{DayView, DeviceSeries, Series, Site};

/// A guard state worth shading in the hour-budget chart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Band {
    /// Shedding.
    Shedding,
    /// Shedding everything is not enough.
    LimitUnreachable,
    /// No fresh meter data.
    MeterStale,
}

/// One local hour of the day.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HourBar {
    /// Start (Unix seconds).
    pub start: i64,
    /// End (Unix seconds).
    pub end: i64,
    /// "17:00".
    pub label: String,
    /// "17:00–18:00".
    pub title: String,
    /// "1.20 kWh of 4.70 kWh (estimated)": the hour at a glance.
    pub summary: String,
    /// Whole-house energy.
    pub energy: Option<f64>,
    /// Estimated at the rollover, not yet measured.
    pub estimated: bool,
    /// Allowed energy, before the safety margin.
    pub allowed: Option<f64>,
    /// What the guard acted on.
    pub limit: Option<f64>,
    /// The energy went over the limit.
    pub over: bool,
}

/// The sample log, one entry per minute (gaps are all `None`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Samples {
    /// Sample times (Unix seconds).
    pub at: Vec<i64>,
    /// House power, kW.
    pub power: Vec<Option<f64>>,
    /// The heaters' power together, kW.
    pub heaters: Vec<Option<f64>>,
    /// The monitors' power together, kW.
    pub monitors: Vec<Option<f64>>,
    /// Heaters and monitors together, kW: the charger is stacked on it.
    pub measured: Vec<Option<f64>>,
    /// Energy used so far in the hour, kWh.
    pub used: Vec<Option<f64>>,
    /// Projection for the hour, kWh.
    pub projected: Vec<Option<f64>>,
    /// What the guard acts on, kWh.
    pub limit: Vec<Option<f64>>,
    /// Guard states to shade.
    pub band: Vec<Option<Band>>,
}

/// An EV charger's samples.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EvSamples {
    /// The charger's power, kW.
    pub power: Vec<Option<f64>>,
    /// Heaters and monitors + charger, kW (for stacking).
    pub stacked: Vec<Option<f64>>,
    /// Offered current, A.
    pub offered: Vec<Option<f64>>,
    /// The user's charger limit, A.
    pub max: Vec<Option<f64>>,
    /// The guard's limit, A (0 is a pause).
    pub limit: Vec<Option<f64>>,
    /// The app's temporary limit overrode the guard.
    pub overridden: Vec<bool>,
}

/// One device's samples: `{"id", "name", "kind", …kind's samples}`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceSamples {
    /// Device id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Its kind's samples.
    #[serde(flatten)]
    pub detail: KindSamples,
}

/// A device kind's samples.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KindSamples {
    /// A heater.
    Heater(HeaterSamples),
    /// An EV charger.
    EvCharger(EvSamples),
    /// A monitor.
    Monitor {
        /// Its power, kW.
        power: Vec<Option<f64>>,
        /// Drawing power.
        drawing: Vec<bool>,
    },
}

impl KindSamples {
    /// A heater's samples, if this is one.
    pub fn as_heater(&self) -> Option<&HeaterSamples> {
        match self {
            Self::Heater(h) => Some(h),
            Self::EvCharger(_) | Self::Monitor { .. } => None,
        }
    }

    /// An EV charger's samples, if this is one.
    pub fn as_ev_charger(&self) -> Option<&EvSamples> {
        match self {
            Self::EvCharger(e) => Some(e),
            Self::Heater(_) | Self::Monitor { .. } => None,
        }
    }
}

/// A heater's samples. A write-only heater reports no setpoint and an unmetered one no
/// power: those are all `None`, and it never shows as heating.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaterSamples {
    /// What the heater reported, °C.
    pub reported: Vec<Option<f64>>,
    /// What the engine wanted, °C.
    pub decision: Vec<Option<f64>>,
    /// The user's setpoint, °C.
    pub base: Vec<Option<f64>>,
    /// Its power, kW.
    pub power: Vec<Option<f64>>,
    /// Shed by the guard.
    pub shed: Vec<bool>,
    /// Drawing power (above the same threshold the status bar uses).
    pub heating: Vec<bool>,
}

/// One stored event, described.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventRow {
    /// When (Unix seconds).
    pub at: i64,
    /// What sort of event it is (the events page filters by it).
    pub category: EventCategory,
    /// "17:05".
    pub time: String,
    /// "Would shed".
    pub what: String,
    /// The device's id, or "–".
    pub device: String,
    /// The numbers behind it.
    pub detail: String,
}

/// What sort of event a row is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventCategory {
    /// A device shed, or the charger limited or paused.
    Shed,
    /// A device or the charger released.
    Release,
    /// The user's override started or ended, or the app's temporary charger limit.
    Override,
    /// The limit couldn't be reached by shedding, or a tier was lost and the limit raised.
    Limit,
    /// The mode changed.
    Mode,
    /// Anything else.
    Other,
}

impl EventCategory {
    /// Every category, in the order the page lists them.
    pub const ALL: [Self; 6] = [
        Self::Shed,
        Self::Release,
        Self::Override,
        Self::Limit,
        Self::Mode,
        Self::Other,
    ];

    /// Its key in a URL.
    pub fn key(self) -> &'static str {
        match self {
            Self::Shed => "shed",
            Self::Release => "release",
            Self::Override => "override",
            Self::Limit => "limit",
            Self::Mode => "mode",
            Self::Other => "other",
        }
    }

    /// Its name on a filter chip.
    pub fn label(self) -> &'static str {
        match self {
            Self::Shed => "Sheds",
            Self::Release => "Releases",
            Self::Override => "Overrides",
            Self::Limit => "Limit",
            Self::Mode => "Mode",
            Self::Other => "Other",
        }
    }

    /// The store's `kind` column values (`SqliteStore::events_matching`) of the category.
    pub fn stored_kinds(self) -> &'static [&'static str] {
        match self {
            Self::Shed => &["shed", "charger_limit"],
            Self::Release => &["release", "charger_release"],
            Self::Override => &["override", "override_expired", "charger_override"],
            Self::Limit => &["limit_unreachable", "tier_lost"],
            Self::Mode => &["mode_changed"],
            Self::Other => &[],
        }
    }

    /// The category of a stored event's `kind`.
    fn of(kind: &Value) -> Self {
        match (kind["type"].as_str(), kind["event"]["type"].as_str()) {
            (Some("guard"), Some("shed" | "charger_limit")) => Self::Shed,
            (Some("guard"), Some("release" | "charger_release")) => Self::Release,
            (Some("guard"), Some("limit_unreachable")) | (Some("tier_lost"), _) => Self::Limit,
            (Some("override" | "override_expired" | "charger_override"), _) => Self::Override,
            (Some("mode_changed"), _) => Self::Mode,
            _ => Self::Other,
        }
    }
}

/// The events of one hour.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventGroup {
    /// Index into [`DayPage::hours`].
    pub hour: usize,
    /// "17:00–18:00".
    pub title: String,
    /// "4.50 / 4.70 kWh · 2 events".
    pub summary: String,
    /// The hour went over its limit.
    pub over: bool,
    /// The events, newest first.
    pub rows: Vec<EventRow>,
}

/// The day page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayPage {
    /// `YYYY-MM-DD`.
    pub date: String,
    /// "Sunday 15 November 2026".
    pub title: String,
    /// The day before.
    pub prev: String,
    /// The day after.
    pub next: String,
    /// Whether this is today (it keeps filling in).
    pub is_today: bool,
    /// IANA time zone the times are in.
    pub time_zone: String,
    /// First instant (Unix seconds).
    pub from: i64,
    /// First instant of the next day.
    pub to: i64,
    /// Local time for any instant in the day.
    pub clock: LocalClock,
    /// One per local hour (23, 24 or 25).
    pub hours: Vec<HourBar>,
    /// The sample log.
    pub samples: Samples,
    /// Every floor, and chargers and monitors on days they were sampled, in configuration
    /// order.
    pub devices: Vec<DeviceSamples>,
    /// Events by hour, newest hour first.
    pub events: Vec<EventGroup>,
}

fn values(s: &Series) -> Vec<Option<f64>> {
    s.values.clone()
}

fn flags(v: &[Option<bool>]) -> Vec<bool> {
    v.iter().map(|b| b.unwrap_or(false)).collect()
}

/// One bar per local hour.
fn hour_bars(clock: &LocalClock, h: &crate::history::HourColumns, to: i64) -> Vec<HourBar> {
    h.start
        .iter()
        .enumerate()
        .map(|(i, start)| {
            let start = start.as_second();
            let energy = h.energy.values[i];
            let limit = h.limit.values[i];
            let end = h.start.get(i + 1).map_or(to, |t| t.as_second());
            let estimated = h.quality[i] == Some(Quality::Estimated);
            HourBar {
                start,
                end,
                label: clock.hm(start),
                title: clock.span(start, end),
                summary: hour_summary(energy, limit, estimated),
                energy,
                estimated,
                allowed: h.allowed.values[i],
                limit,
                over: energy.zip(limit).is_some_and(|(e, l)| e > l),
            }
        })
        .collect()
}

/// The page for `view`.
pub fn day_page(site: &Site, view: &DayView) -> DayPage {
    let clock = LocalClock::of(site.calendar.time_zone(), &view.hours.start);
    let to = view.to.as_second();
    let hours = hour_bars(&clock, &view.hours, to);
    let s = &view.samples;
    let samples = Samples {
        at: s.at.iter().map(|t| t.as_second()).collect(),
        power: values(&s.power),
        heaters: values(&s.heaters),
        monitors: values(&s.monitors),
        measured: values(&s.measured),
        used: values(&s.used),
        projected: values(&s.projected),
        limit: values(&s.limit),
        band: s
            .guard
            .iter()
            .map(|g| match g {
                Some(GuardStatus::Shedding) => Some(Band::Shedding),
                Some(GuardStatus::LimitUnreachable) => Some(Band::LimitUnreachable),
                Some(GuardStatus::MeterStale) => Some(Band::MeterStale),
                Some(GuardStatus::Idle | GuardStatus::Disabled) | None => None,
            })
            .collect(),
    };
    let drawing = |p: &Series| -> Vec<bool> {
        p.values
            .iter()
            .map(|p| p.is_some_and(crate::status::heating))
            .collect()
    };
    let devices = s
        .devices
        .iter()
        .map(|d| DeviceSamples {
            id: d.id.to_string(),
            name: d.name.clone(),
            detail: match &d.series {
                DeviceSeries::Heater(z) => KindSamples::Heater(HeaterSamples {
                    reported: values(&z.reported),
                    decision: values(&z.decision),
                    base: values(&z.base),
                    power: values(&z.power),
                    shed: flags(&z.shed),
                    heating: drawing(&z.power),
                }),
                DeviceSeries::EvCharger(e) => KindSamples::EvCharger(EvSamples {
                    power: values(&e.power),
                    stacked: values(&e.stacked),
                    offered: values(&e.offered),
                    max: values(&e.max),
                    limit: values(&e.limit),
                    overridden: flags(&e.overridden),
                }),
                DeviceSeries::Monitor { power } => KindSamples::Monitor {
                    power: values(power),
                    drawing: drawing(power),
                },
            },
        })
        .collect();
    let events = view
        .event_hours
        .iter()
        .map(|g| {
            let n = g.events.len();
            let bar = &hours[g.hour];
            EventGroup {
                hour: g.hour,
                title: clock.span(g.start.as_second(), g.end.as_second()),
                summary: format!(
                    "{} / {} · {n} {}",
                    num(bar.energy, 2),
                    qty(bar.limit, 2, Kwh::UNIT),
                    if n == 1 { "event" } else { "events" }
                ),
                over: g.over_limit,
                rows: g.events.iter().map(|e| event_row(&clock, e)).collect(),
            }
        })
        .collect();
    DayPage {
        date: view.date.to_string(),
        title: crate::fmt::long_date(view.date),
        // `day_range` already needed the next day, so only the day before can be missing.
        prev: view.date.yesterday().unwrap_or(view.date).to_string(),
        next: view.date.tomorrow().unwrap_or(view.date).to_string(),
        is_today: view.date == view.today,
        time_zone: view.time_zone.clone(),
        from: view.from.as_second(),
        to,
        clock,
        hours,
        samples,
        devices,
        events,
    }
}

/// "1.20 kWh of 4.70 kWh (estimated)", "no data".
fn hour_summary(energy: Option<f64>, limit: Option<f64>, estimated: bool) -> String {
    let Some(e) = energy else {
        return "no data".to_owned();
    };
    let of = limit.map(|l| format!(" of {}", qty(Some(l), 2, Kwh::UNIT)));
    format!(
        "{}{}{}",
        qty(Some(e), 2, Kwh::UNIT),
        of.unwrap_or_default(),
        if estimated { " (estimated)" } else { "" }
    )
}

/// `{"value": 4.7, "unit": "kWh"}` as text.
fn quantity(v: &Value, digits: usize) -> String {
    match (v["value"].as_f64(), v["unit"].as_str()) {
        (Some(x), Some(unit)) => qty(Some(x), digits, unit),
        _ => crate::fmt::DASH.to_owned(),
    }
}

fn release_reason(v: &Value) -> String {
    let reason = v.as_str().unwrap_or_default();
    match reason {
        "below_limit" => "projection back below the limit",
        "meter_stale" => "meter stale",
        "not_sheddable" => "no longer sheddable (switched off or overridden)",
        "guard_off" => "guard turned off",
        "car_disconnected" => "car unplugged",
        "charger_unavailable" => "charger reading stale or offline",
        other => other,
    }
    .to_owned()
}

fn time_of(clock: &LocalClock, v: &Value) -> String {
    v.as_str()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .map_or_else(|| crate::fmt::DASH.to_owned(), |t| clock.hm(t.as_second()))
}

fn dash() -> String {
    crate::fmt::DASH.to_owned()
}

/// `(what, device, detail)` of a guard decision.
fn guard_event(g: &Value, would: bool) -> (String, String, String) {
    let w = |would_text: &str, did: &str| if would { would_text } else { did }.to_owned();
    let budget = |extra: &str, key: &str| {
        format!(
            "projected {}, limit {}, {extra} {}",
            quantity(&g["projected"], 2),
            quantity(&g["limit"], 2),
            quantity(&g[key], 2)
        )
    };
    match g["type"].as_str() {
        Some("shed") => (
            w("Would shed", "Shed"),
            name(&g["device"]),
            budget("load", "load"),
        ),
        Some("release") => (
            w("Would release", "Released"),
            name(&g["device"]),
            release_reason(&g["reason"]),
        ),
        Some("charger_limit") => {
            let what = if g["current"]["value"].as_f64() == Some(0.0) {
                w("Would pause EV", "Paused EV")
            } else {
                format!(
                    "{} {}",
                    w("Would limit EV to", "Limited EV to"),
                    quantity(&g["current"], 0)
                )
            };
            (what, name(&g["device"]), budget("saves", "saving"))
        }
        Some("charger_release") => (
            w("Would release EV", "Released EV"),
            name(&g["device"]),
            release_reason(&g["reason"]),
        ),
        Some("limit_unreachable") => (
            "Limit unreachable".to_owned(),
            dash(),
            budget("shedding saves", "available"),
        ),
        other => (other.unwrap_or("guard").to_owned(), dash(), g.to_string()),
    }
}

fn name(v: &Value) -> String {
    v.as_str().map_or_else(dash, str::to_owned)
}

/// Describes a stored event (its JSON, as the engine wrote it). Unknown kinds show their JSON.
pub fn event_row(clock: &LocalClock, e: &Value) -> EventRow {
    let at = e["at"]
        .as_str()
        .and_then(|s| s.parse::<Timestamp>().ok())
        .map_or(0, Timestamp::as_second);
    let k = &e["kind"];
    let (what, device, detail) = match k["type"].as_str() {
        Some("guard") => guard_event(&k["event"], e["mode"].as_str() != Some("active")),
        Some("override") => (
            "Override".to_owned(),
            name(&k["device"]),
            format!(
                "{} until {}",
                quantity(&k["setpoint"], 1),
                time_of(clock, &k["until"])
            ),
        ),
        Some("override_expired") => (
            "Override ended".to_owned(),
            name(&k["device"]),
            String::new(),
        ),
        Some("remote_seen") => (
            "Remote".to_owned(),
            name(&k["device"]),
            if k["setpoint"].is_null() {
                "switched off, or out of heating".to_owned()
            } else {
                format!("set to {}", quantity(&k["setpoint"], 1))
            },
        ),
        Some("charger_override") => (
            "Temporary limit".to_owned(),
            name(&k["device"]),
            format!(
                "{} from the app, guard leaves the charger alone until {}",
                quantity(&k["current"], 0),
                time_of(clock, &k["until"])
            ),
        ),
        Some("tier_lost") => (
            "Tier lost".to_owned(),
            dash(),
            format!(
                "can't stay under {} this month (top 3 days already average {}) · limit raised to {}",
                quantity(&k["from"], 0),
                quantity(&k["floor_average"], 1),
                quantity(&k["to"], 0)
            ),
        ),
        Some("mode_changed") => (
            "Mode changed".to_owned(),
            dash(),
            format!(
                "{} → {}",
                k["from"].as_str().unwrap_or_default(),
                k["to"].as_str().unwrap_or_default()
            ),
        ),
        kind => (kind.unwrap_or("event").to_owned(), dash(), k.to_string()),
    };
    EventRow {
        at,
        category: EventCategory::of(k),
        time: clock.hm(at),
        what,
        device,
        detail,
    }
}

#[cfg(test)]
mod tests {
    use energybrain_core::guard::{GuardEvent, ReleaseReason};
    use energybrain_core::ids::DeviceId;
    use energybrain_core::io::{ChargerSample, HeaterSample};
    use energybrain_core::io::{Event, EventKind};
    use energybrain_core::mode::Mode;
    use energybrain_core::units::{Ampere, Celsius, Kw};
    use jiff::civil::date;

    use super::*;
    use crate::history::fixtures::{self, day_history, site, ts};
    use crate::history::{day_range, day_view};

    fn page_of(d: jiff::civil::Date, history: crate::history::History) -> DayPage {
        let site = site();
        let range = day_range(&site.calendar, d).unwrap();
        day_page(
            &site,
            &day_view(&site, d, range, date(2026, 11, 15), history),
        )
    }

    #[test]
    fn day_page_json() {
        let page = page_of(date(2026, 11, 15), day_history());
        insta::assert_snapshot!(serde_json::to_string_pretty(&page).unwrap());
        let back: DayPage = serde_json::from_str(&serde_json::to_string(&page).unwrap()).unwrap();
        assert_eq!(back, page);
    }

    #[test]
    fn a_zone_heats_while_it_draws_more_than_the_threshold() {
        let mut history = day_history();
        let bathroom = |power: Option<f64>| {
            fixtures::heater_sample(
                "bathroom",
                HeaterSample {
                    power: power.map(Kw::new),
                    ..fixtures::bathroom(true)
                },
            )
        };
        history.samples[1].devices[0] = bathroom(Some(0.05));
        history.samples[2].devices[0] = bathroom(None);
        let page = page_of(date(2026, 11, 15), history);
        assert_eq!(page.devices[0].name, "Bathroom");
        assert_eq!(page.devices[0].detail.as_ev_charger(), None);
        let zone = page.devices[0].detail.as_heater().unwrap();
        // The fourth point is the gap while the service was down.
        assert_eq!(zone.heating, [true, false, false, false, true]);
    }

    #[test]
    fn fall_back_has_25_hours_and_the_repeated_hour_twice() {
        let page = page_of(date(2026, 10, 25), crate::history::History::default());
        assert_eq!(page.hours.len(), 25);
        let labels: Vec<&str> = page.hours[..4].iter().map(|h| h.label.as_str()).collect();
        assert_eq!(labels, ["00:00", "01:00", "02:00", "02:00"]);
        assert_eq!(page.hours[24].end, page.to);
        assert!(!page.is_today);
        assert_eq!(
            (page.prev.as_str(), page.next.as_str()),
            ("2026-10-24", "2026-10-26")
        );
    }

    #[test]
    fn guard_states_become_bands() {
        let mut h = day_history();
        h.samples[0].guard = GuardStatus::LimitUnreachable;
        h.samples[1].guard = GuardStatus::MeterStale;
        h.samples[2].guard = GuardStatus::Disabled;
        let page = page_of(date(2026, 11, 15), h);
        assert_eq!(
            page.samples.band,
            [
                Some(Band::LimitUnreachable),
                Some(Band::MeterStale),
                None,
                None,
                None
            ]
        );
    }

    #[test]
    fn the_charger_gets_its_samples() {
        let mut h = day_history();
        h.samples[0].devices.push(fixtures::charger_sample(
            "car",
            ChargerSample {
                power: Some(Kw::new(2.3)),
                offered: Some(Ampere::new(10.0)),
                max: Some(Ampere::new(16.0)),
                limit: Some(Ampere::new(10.0)),
                overridden: true,
            },
        ));
        h.samples[0]
            .devices
            .push(energybrain_core::io::DeviceSample {
                id: DeviceId::new("heat_pump").unwrap(),
                detail: energybrain_core::io::SampleDetail::Monitor(Some(Kw::new(0.9))),
            });
        let page = page_of(date(2026, 11, 15), h);
        assert_eq!(page.devices[2].detail.as_heater(), None);
        assert_eq!(page.devices[3].detail.as_ev_charger(), None);
        assert_eq!(
            page.devices[3].detail,
            KindSamples::Monitor {
                power: vec![Some(0.9), None, None, None, None],
                drawing: vec![true, false, false, false, false],
            }
        );
        let ev = page.devices[2].detail.as_ev_charger().unwrap();
        assert_eq!(ev.offered[0], Some(10.0));
        assert_eq!(ev.overridden, [true, false, false, false, false]);
    }

    #[test]
    fn a_write_only_heater_gets_its_samples() {
        let mut site = site();
        site.devices.push(fixtures::device(
            "living_room",
            "Living room",
            crate::history::DeviceKind::Heater,
        ));
        let mut h = day_history();
        h.samples[0]
            .devices
            .push(energybrain_core::io::DeviceSample {
                id: DeviceId::new("living_room").unwrap(),
                detail: energybrain_core::io::SampleDetail::Heater(HeaterSample {
                    base: Some(Celsius::new(24.0)),
                    reported: None,
                    decision: Some(Celsius::new(20.0)),
                    power: None,
                    shed: true,
                    overridden: false,
                }),
            });
        let d = date(2026, 11, 15);
        let range = day_range(&site.calendar, d).unwrap();
        let page = day_page(&site, &day_view(&site, d, range, d, h));
        let pump = page.devices.last().unwrap();
        assert_eq!(pump.name, "Living room");
        assert_eq!(
            pump.detail,
            KindSamples::Heater(HeaterSamples {
                reported: vec![None; 5],
                decision: vec![Some(20.0), None, None, None, None],
                base: vec![Some(24.0), None, None, None, None],
                power: vec![None; 5],
                shed: vec![true, false, false, false, false],
                heating: vec![false; 5],
            })
        );
    }

    #[test]
    fn stored_kinds_are_of_their_category() {
        const GUARD: [&str; 5] = [
            "shed",
            "release",
            "charger_limit",
            "charger_release",
            "limit_unreachable",
        ];
        for category in EventCategory::ALL {
            for &kind in category.stored_kinds() {
                let json = if GUARD.contains(&kind) {
                    serde_json::json!({ "type": "guard", "event": { "type": kind } })
                } else {
                    serde_json::json!({ "type": kind })
                };
                assert_eq!(EventCategory::of(&json), category, "{kind}");
            }
        }
    }

    fn row(mode: Mode, kind: EventKind) -> EventRow {
        let e = serde_json::to_value(Event {
            at: ts("2026-11-15T17:05:00Z"),
            mode,
            kind,
        })
        .unwrap();
        event_row(&page_of(date(2026, 11, 15), day_history()).clock, &e)
    }

    fn text(r: &EventRow) -> String {
        format!(
            "{} | {} | {} | {} | {}",
            r.time,
            r.category.key(),
            r.what,
            r.device,
            r.detail
        )
    }

    #[test]
    fn events_are_described() {
        let zone = || DeviceId::new("bathroom").unwrap();
        let car = || DeviceId::new("car").unwrap();
        let guard = |event| EventKind::Guard { event };
        let release = |reason| {
            guard(GuardEvent::Release {
                device: zone(),
                reason,
            })
        };
        let charger = |a: f64| {
            guard(GuardEvent::ChargerLimit {
                device: car(),
                current: Ampere::new(a),
                saving: Kw::new(0.9),
                projected: Kwh::new(5.1),
                limit: Kwh::new(4.7),
            })
        };
        let rows = [
            row(
                Mode::Observe,
                guard(GuardEvent::Shed {
                    device: zone(),
                    load: Kw::new(1.4),
                    projected: Kwh::new(5.2),
                    limit: Kwh::new(4.7),
                }),
            ),
            row(Mode::Active, release(ReleaseReason::BelowLimit)),
            row(Mode::Observe, release(ReleaseReason::MeterStale)),
            row(Mode::Active, release(ReleaseReason::NotSheddable)),
            row(Mode::Active, release(ReleaseReason::GuardOff)),
            row(Mode::Observe, charger(10.0)),
            row(Mode::Active, charger(10.0)),
            row(Mode::Observe, charger(0.0)),
            row(Mode::Active, charger(0.0)),
            row(
                Mode::Observe,
                guard(GuardEvent::ChargerRelease {
                    device: car(),
                    reason: ReleaseReason::CarDisconnected,
                }),
            ),
            row(
                Mode::Active,
                guard(GuardEvent::ChargerRelease {
                    device: car(),
                    reason: ReleaseReason::ChargerUnavailable,
                }),
            ),
            row(
                Mode::Active,
                guard(GuardEvent::LimitUnreachable {
                    projected: Kwh::new(7.0),
                    limit: Kwh::new(4.7),
                    available: Kwh::new(1.0),
                }),
            ),
            row(
                Mode::Active,
                EventKind::Override {
                    device: zone(),
                    value: Celsius::new(24.0),
                    until: ts("2026-11-15T19:05:00Z"),
                },
            ),
            row(Mode::Active, EventKind::OverrideExpired { device: zone() }),
            row(
                Mode::Active,
                EventKind::ChargerOverride {
                    device: car(),
                    current: Ampere::new(8.0),
                    until: ts("2026-11-15T19:05:00Z"),
                },
            ),
            row(
                Mode::Active,
                EventKind::ModeChanged {
                    from: Mode::Observe,
                    to: Mode::Active,
                },
            ),
            row(
                Mode::Active,
                EventKind::RemoteSeen {
                    device: DeviceId::new("heat_pump").unwrap(),
                    setpoint: Some(Celsius::new(23.0)),
                },
            ),
            row(
                Mode::Observe,
                EventKind::RemoteSeen {
                    device: DeviceId::new("heat_pump").unwrap(),
                    setpoint: None,
                },
            ),
        ];
        insta::assert_snapshot!(rows.iter().map(text).collect::<Vec<_>>().join("\n"));
    }

    #[test]
    fn a_lost_tier_is_described() {
        let r = row(
            Mode::Active,
            EventKind::TierLost {
                from: Kw::new(5.0),
                to: Kw::new(10.0),
                floor_average: Kw::new(6.13),
            },
        );
        assert_eq!(
            text(&r),
            "18:05 | limit | Tier lost | – | can't stay under 5 kW this month (top 3 days \
             already average 6.1 kW) · limit raised to 10 kW"
        );
    }

    #[test]
    fn unknown_and_malformed_events_still_show() {
        let clock = LocalClock::default();
        let r = event_row(
            &clock,
            &serde_json::json!({ "kind": { "type": "something_new", "x": 1 } }),
        );
        assert_eq!(
            text(&r),
            r#"00:00 | other | something_new | – | {"type":"something_new","x":1}"#
        );
        let r = event_row(&clock, &serde_json::json!({}));
        assert_eq!(text(&r), "00:00 | other | event | – | null");
        let r = event_row(
            &clock,
            &serde_json::json!({ "kind": { "type": "override", "setpoint": 3, "until": 5 } }),
        );
        assert_eq!(text(&r), "00:00 | override | Override | – | – until –");
        let r = event_row(
            &clock,
            &serde_json::json!({ "kind": { "type": "guard", "event": { "type": "release", "reason": "new_reason" } } }),
        );
        assert_eq!(r.detail, "new_reason");
        let r = event_row(
            &clock,
            &serde_json::json!({ "kind": { "type": "guard", "event": { "type": "new_decision" } } }),
        );
        assert_eq!(
            text(&r),
            r#"00:00 | other | new_decision | – | {"type":"new_decision"}"#
        );
        let r = event_row(&clock, &serde_json::json!({ "kind": { "type": "guard" } }));
        assert_eq!(text(&r), "00:00 | other | guard | – | null");
    }
}
