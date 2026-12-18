//! The dashboard: a headline sentence about the house right now, the month's
//! capacity card, and a callout for every device in an exceptional state (shed, overridden,
//! offline), pinned to the device on the house plan. Built with every status and streamed with
//! the [`StatusBar`](crate::status::StatusBar).

use energybrain_core::charger::{ChargerState, ChargerStatus, ChargerTarget};
use energybrain_core::energy::Freshness;
use energybrain_core::guard::GuardStatus;
use energybrain_core::io::{DeviceDetail, DeviceStatus, HeaterStatus, Status};
use energybrain_core::mode::Mode;
use energybrain_core::peaks::LimitBasis;
use energybrain_core::units::{Ampere, Celsius, Kw, Kwh};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::fmt::{LocalClock, num, qty};
use crate::house::PlanView;
use crate::status::Tone;

/// The big line at the top: the house's power and what it means for the hour.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Headline {
    /// The power now, without its unit (`"2.41"`, `"–"`).
    pub value: String,
    /// `"kW"`.
    pub unit: String,
    /// What is going on, in a few words.
    pub sentence: String,
    /// How much it should stand out.
    pub tone: Tone,
}

/// The month's capacity basis and the tier it lands in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MonthCard {
    /// The average of the month's three highest days, without its unit.
    pub value: String,
    /// `"kW"`.
    pub unit: String,
    /// The tier's band, `"2–5 kW"`.
    pub tier: String,
    /// The tier's price, `"250 kr/month"`.
    pub price: String,
    /// The days that make up the average, `"3.9 · 3.4 · 2.9 kW"` (highest first), if any.
    pub days: Option<String>,
    /// Once the target tier is lost, what that means for the limit: `"Can't stay under 5 kW
    /// this month · each hour may use up to 10 kWh"`.
    pub note: Option<String>,
}

/// A device in a state worth pointing at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Callout {
    /// The device's id (its page is `/devices/<id>`).
    pub device: String,
    /// Its name.
    pub name: String,
    /// What is going on, `"Shed to 22.5 °C · normally 26.5 °C"`.
    pub text: String,
    /// `Alert` for an offline device, else `Normal`: a shed is a decision, not a problem.
    pub tone: Tone,
    /// Whether the guard holds the device (it is drawn in the shed colour).
    pub shed: bool,
}

/// Where a device sits on the plan: its storey and position (percent of the plan's view box).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// The storey's index (bottom first).
    pub storey: usize,
    /// Percent from the left.
    pub left: f64,
    /// Percent from the top.
    pub top: f64,
}

/// The headline for `status`.
pub fn headline(status: &Status, tz: &TimeZone) -> Headline {
    let used = status.used.value();
    let limit = status.limit.effective.value();
    let projected = status.projected.map(Kwh::value);
    let kwh = |v: f64| qty(Some(v), 1, Kwh::UNIT);
    let shed: Vec<&str> = status
        .devices
        .iter()
        .filter(|d| d.shed_state().is_some_and(|s| s.shed))
        .map(|d| d.name.as_str())
        .collect();
    let observing = status.mode == Mode::Observe;
    let (sentence, tone) = match status.guard {
        GuardStatus::MeterStale => {
            let since = status.meter_last_seen.map_or_else(
                || "No reading from the meter yet".to_owned(),
                |t| {
                    format!(
                        "Meter quiet since {}",
                        LocalClock::of(tz, &[t]).hm(t.as_second())
                    )
                },
            );
            (since, Tone::Alert)
        }
        GuardStatus::LimitUnreachable => (
            format!(
                "Over the limit even with everything shed · {} of {}",
                num(Some(used), 1),
                kwh(limit)
            ),
            Tone::Alert,
        ),
        GuardStatus::Shedding | GuardStatus::Idle | GuardStatus::Disabled => {
            let left = format!("{} left this hour", kwh(limit - used));
            // The tone follows the hour's outcome: shedding is the guard doing its job.
            let (outcome, tone) = if used > limit {
                (
                    format!("Over the limit · {} of {}", num(Some(used), 1), kwh(limit)),
                    Tone::Alert,
                )
            } else if projected.is_some_and(|p| p > limit) {
                (
                    format!(
                        "Heading over · {} expected of {}",
                        num(projected, 1),
                        kwh(limit)
                    ),
                    Tone::Warn,
                )
            } else {
                match status.guard {
                    GuardStatus::Disabled => (format!("Guard off · {left}"), Tone::Normal),
                    GuardStatus::Shedding => (left, Tone::Normal),
                    GuardStatus::Idle | GuardStatus::LimitUnreachable | GuardStatus::MeterStale => {
                        (format!("Within budget · {left}"), Tone::Normal)
                    }
                }
            };
            if status.guard == GuardStatus::Shedding {
                let names = list(&shed);
                let (first, later) = if observing {
                    ("Would shed", "would shed")
                } else {
                    ("Shedding", "shedding")
                };
                // What matters most goes first: the decision in a calm hour, else the outcome.
                let sentence = if tone == Tone::Normal {
                    format!("{first} {names} · {outcome}")
                } else {
                    format!("{outcome} · {later} {names}")
                };
                (sentence, tone)
            } else {
                (outcome, tone)
            }
        }
    };
    Headline {
        value: num(status.power.map(Kw::value), 2),
        unit: Kw::UNIT.to_owned(),
        sentence,
        tone,
    }
}

/// "A", "A and B", "A, B and C".
fn list(names: &[&str]) -> String {
    match names {
        [] => "nothing".to_owned(),
        [one] => (*one).to_owned(),
        [init @ .., last] => format!("{} and {last}", init.join(", ")),
    }
}

/// The month card for `status`.
pub fn month_card(status: &Status) -> MonthCard {
    let tier = &status.tier;
    let band = tier.to.map_or_else(
        || format!("over {} kW", num(Some(tier.from.value()), 0)),
        |to| {
            format!(
                "{}–{} kW",
                num(Some(tier.from.value()), 0),
                num(Some(to.value()), 0)
            )
        },
    );
    let mut days: Vec<f64> = status.top_days.iter().map(|d| d.kwh.value()).collect();
    days.sort_by(|a, b| b.total_cmp(a));
    let days = (!days.is_empty()).then(|| {
        let list: Vec<String> = days.iter().map(|d| num(Some(*d), 1)).collect();
        format!("{} {}", list.join(" · "), Kw::UNIT)
    });
    MonthCard {
        value: num(Some(status.top_average.value()), 2),
        unit: Kw::UNIT.to_owned(),
        tier: band,
        price: format!("{} kr/month", num(Some(tier.price.value()), 0)),
        days,
        note: lost_tier_note(status),
    }
}

/// The month card's note while the target tier is lost (the limit's basis says so).
fn lost_tier_note(status: &Status) -> Option<String> {
    match status.limit.basis {
        LimitBasis::TierLost { target, .. } => Some(format!(
            "Can't stay under {} this month · each hour may use up to {}",
            qty(Some(target.value()), 0, Kw::UNIT),
            qty(Some(status.limit.allowed.value()), 0, Kwh::UNIT)
        )),
        LimitBasis::TierBound | LimitBasis::TodayAlreadyHigher { .. } => None,
    }
}

/// A callout for every device in an exceptional state, in configuration order.
pub fn callouts(status: &Status, tz: &TimeZone) -> Vec<Callout> {
    let until = |t: Timestamp| LocalClock::of(tz, &[t]).hm(t.as_second());
    let celsius = |c: Option<Celsius>| qty(c.map(Celsius::value), 1, Celsius::UNIT);
    let verb = if status.mode == Mode::Observe {
        "Would shed"
    } else {
        "Shed"
    };
    status
        .devices
        .iter()
        .filter_map(|d| {
            let (text, tone) = match &d.detail {
                // A setpoint set back, or overridden.
                DeviceDetail::Heater(HeaterStatus {
                    shed,
                    decision,
                    base,
                    override_until,
                    ..
                }) => {
                    if *shed {
                        (
                            format!(
                                "{verb} to {} · normally {}",
                                celsius(*decision),
                                celsius(*base)
                            ),
                            Tone::Normal,
                        )
                    } else {
                        (
                            format!("Override until {}", until((*override_until)?)),
                            Tone::Normal,
                        )
                    }
                }
                DeviceDetail::Charger(c) if offline(c.freshness, c.reading.map(|r| r.state)) => {
                    ("Not responding".to_owned(), Tone::Alert)
                }
                DeviceDetail::Charger(ChargerStatus {
                    override_until: Some(t),
                    ..
                }) => (format!("App limit until {}", until(*t)), Tone::Normal),
                DeviceDetail::Charger(c) => {
                    let text = match c.limit? {
                        ChargerTarget::Pause if verb == "Shed" => "Paused".to_owned(),
                        ChargerTarget::Pause => "Would pause".to_owned(),
                        ChargerTarget::Limit(a) => format!(
                            "{} {}",
                            if verb == "Shed" {
                                "Limited to"
                            } else {
                                "Would limit to"
                            },
                            qty(Some(a.value()), 0, Ampere::UNIT)
                        ),
                    };
                    (text, Tone::Normal)
                }
                DeviceDetail::Monitor(_) => return None,
            };
            Some(callout(d, text, tone))
        })
        .collect()
}

/// A charger that stopped answering, or says it's offline or broken.
fn offline(freshness: Freshness, state: Option<ChargerState>) -> bool {
    freshness == Freshness::Stale || state == Some(ChargerState::Offline)
}

fn callout(d: &DeviceStatus, text: String, tone: Tone) -> Callout {
    Callout {
        device: d.id.to_string(),
        name: d.name.clone(),
        text,
        tone,
        shed: d.shed_state().is_some_and(|s| s.shed),
    }
}

impl PlanView {
    /// Where `device` is drawn: at its own position, else in its room. `None` if it isn't on
    /// the plan.
    pub fn anchor(&self, device: &str) -> Option<Anchor> {
        self.storeys.iter().enumerate().find_map(|(storey, s)| {
            let pin = s
                .pins
                .iter()
                .find(|p| p.icon.device == device)
                .map(|p| (p.left, p.top));
            let room = || {
                s.rooms
                    .iter()
                    .find(|r| {
                        r.icons.iter().any(|i| i.device == device)
                            || r.heaters.iter().any(|f| f == device)
                    })
                    .map(|r| (r.left, r.top))
            };
            pin.or_else(room)
                .map(|(left, top)| Anchor { storey, left, top })
        })
    }
}

#[cfg(test)]
mod tests {
    use energybrain_core::charger::ChargerReading;
    use energybrain_core::io::fixtures;
    use energybrain_core::peaks::DayPeak;
    use energybrain_core::tariff::Tier;
    use energybrain_core::tariff::TierIndex;
    use energybrain_core::units::Kr;
    use jiff::civil::date;

    use super::*;
    use crate::status::tests::status;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn oslo() -> TimeZone {
        TimeZone::get("Europe/Oslo").unwrap()
    }

    fn sentence(s: &Status) -> (String, Tone) {
        let h = headline(s, &oslo());
        (h.sentence, h.tone)
    }

    #[test]
    fn the_headline_follows_the_guard_and_the_hour() {
        let mut s = status();
        let h = headline(&s, &oslo());
        assert_eq!((h.value.as_str(), h.unit.as_str()), ("6.00", "kW"));
        // The fixture's hour is projected over its limit: that, not the shedding, warns.
        assert_eq!(
            sentence(&s),
            (
                "Heading over · 5.2 expected of 4.7 kWh · would shed bathroom and car".to_owned(),
                Tone::Warn
            )
        );
        s.mode = Mode::Active;
        assert_eq!(
            sentence(&s),
            (
                "Heading over · 5.2 expected of 4.7 kWh · shedding bathroom and car".to_owned(),
                Tone::Warn
            )
        );
        // Shedding within the limit is calm.
        s.projected = Some(Kwh::new(4.0));
        assert_eq!(
            sentence(&s),
            (
                "Shedding bathroom and car · 3.5 kWh left this hour".to_owned(),
                Tone::Normal
            )
        );
        s.mode = Mode::Observe;
        assert_eq!(
            sentence(&s),
            (
                "Would shed bathroom and car · 3.5 kWh left this hour".to_owned(),
                Tone::Normal
            )
        );
        let used = s.used;
        s.used = Kwh::new(4.9);
        assert_eq!(
            sentence(&s),
            (
                "Over the limit · 4.9 of 4.7 kWh · would shed bathroom and car".to_owned(),
                Tone::Alert
            )
        );
        s.used = used;
        s.projected = Some(Kwh::new(5.2));
        s.guard = GuardStatus::LimitUnreachable;
        assert_eq!(
            sentence(&s),
            (
                "Over the limit even with everything shed · 1.2 of 4.7 kWh".to_owned(),
                Tone::Alert
            )
        );
        s.guard = GuardStatus::MeterStale;
        assert_eq!(
            sentence(&s),
            ("Meter quiet since 18:19".to_owned(), Tone::Alert)
        );
        s.meter_last_seen = None;
        assert_eq!(
            sentence(&s),
            ("No reading from the meter yet".to_owned(), Tone::Alert)
        );
        s.guard = GuardStatus::Idle;
        assert_eq!(
            sentence(&s),
            (
                "Heading over · 5.2 expected of 4.7 kWh".to_owned(),
                Tone::Warn
            )
        );
        s.projected = None;
        assert_eq!(
            sentence(&s),
            (
                "Within budget · 3.5 kWh left this hour".to_owned(),
                Tone::Normal
            )
        );
        s.guard = GuardStatus::Disabled;
        assert_eq!(
            sentence(&s),
            (
                "Guard off · 3.5 kWh left this hour".to_owned(),
                Tone::Normal
            )
        );
        s.used = Kwh::new(4.9);
        assert_eq!(
            sentence(&s),
            ("Over the limit · 4.9 of 4.7 kWh".to_owned(), Tone::Alert)
        );
        s.power = None;
        assert_eq!(headline(&s, &oslo()).value, "–");
    }

    #[test]
    fn names_are_listed_in_prose() {
        assert_eq!(list(&[]), "nothing");
        assert_eq!(list(&["a"]), "a");
        assert_eq!(list(&["a", "b"]), "a and b");
        assert_eq!(list(&["a", "b", "c"]), "a, b and c");
    }

    #[test]
    fn the_month_card_shows_the_tier_and_its_days() {
        let mut s = status();
        assert_eq!(
            month_card(&s),
            MonthCard {
                value: "3.40".to_owned(),
                unit: "kW".to_owned(),
                tier: "2–5 kW".to_owned(),
                price: "250 kr/month".to_owned(),
                days: None,
                note: None,
            }
        );
        s.top_days = [(1, 2.9), (2, 3.9), (3, 3.4)]
            .into_iter()
            .map(|(d, kwh)| DayPeak {
                date: date(2026, 11, d),
                hour: HourStartFor::at(d),
                kwh: Kwh::new(kwh),
            })
            .collect();
        s.tier = Tier {
            index: TierIndex(14),
            from: Kw::new(500.0),
            to: None,
            price: Kr::new(21473.0),
        };
        let card = month_card(&s);
        assert_eq!(card.days.as_deref(), Some("3.9 · 3.4 · 2.9 kW"));
        assert_eq!(card.tier, "over 500 kW");
    }

    #[test]
    fn a_lost_tier_is_explained_on_the_month_card() {
        let mut s = status();
        s.limit.allowed = Kwh::new(10.0);
        s.limit.basis = LimitBasis::TierLost {
            target: Kw::new(5.0),
            floor_average: Kw::new(6.1),
        };
        assert_eq!(
            month_card(&s).note.as_deref(),
            Some("Can't stay under 5 kW this month · each hour may use up to 10 kWh")
        );
        // Today's higher hour says nothing about the month.
        s.limit.basis = LimitBasis::TodayAlreadyHigher {
            today_max: Kwh::new(10.0),
        };
        assert_eq!(month_card(&s).note, None);
    }

    /// Hour starts for made-up day peaks.
    struct HourStartFor;
    impl HourStartFor {
        fn at(day: i8) -> energybrain_core::time::HourStart {
            energybrain_core::time::HourStart::containing(ts(&format!(
                "2026-11-{day:02}T17:00:00Z"
            )))
        }
    }

    fn charger(f: impl FnOnce(&mut ChargerStatus)) -> DeviceStatus {
        let mut c = ChargerStatus {
            freshness: Freshness::Fresh,
            available: true,
            reading: Some(ChargerReading {
                at: ts("2026-11-15T17:19:30Z"),
                state: ChargerState::Charging,
                power: Kw::new(2.3),
                session_energy: Some(Kwh::new(4.0)),
                limit: None,
                ceiling: Some(Ampere::new(16.0)),
                offered: Some(Ampere::new(16.0)),
                reachable: true,
            }),
            limit: None,
            shed_allowed: true,
            override_until: None,
        };
        f(&mut c);
        fixtures::charger("car", c)
    }

    fn texts(s: &Status) -> Vec<(String, String, Tone)> {
        callouts(s, &oslo())
            .into_iter()
            .map(|c| (c.device, c.text, c.tone))
            .collect()
    }

    fn row(device: &str, text: &str, tone: Tone) -> (String, String, Tone) {
        (device.to_owned(), text.to_owned(), tone)
    }

    #[test]
    fn callouts_point_at_exceptions_only() {
        let mut s = status();
        // The fixture: bathroom shed, hallway overridden, the car limited; the rest is normal.
        assert_eq!(
            texts(&s),
            [
                row(
                    "bathroom",
                    "Would shed to 22.5 °C · normally 26.5 °C",
                    Tone::Normal
                ),
                row("hallway", "Override until 20:00", Tone::Normal),
                row("car", "Would limit to 10 A", Tone::Normal),
            ]
        );
        let shed: Vec<bool> = callouts(&s, &oslo()).iter().map(|c| c.shed).collect();
        assert_eq!(shed, [true, false, true]);
        assert_eq!(callouts(&s, &oslo())[0].name, "bathroom");
        s.mode = Mode::Active;
        s.devices = vec![
            fixtures::heater(
                "bathroom",
                HeaterStatus {
                    shed: true,
                    ..fixtures::heater_status()
                },
            ),
            fixtures::write_only(
                "heat_pump",
                HeaterStatus {
                    shed: true,
                    decision: Some(Celsius::new(20.0)),
                    ..fixtures::write_only_status()
                },
            ),
            fixtures::write_only("idle_pump", fixtures::write_only_status()),
            charger(|c| c.limit = Some(ChargerTarget::Limit(Ampere::new(6.0)))),
            charger(|c| c.limit = Some(ChargerTarget::Pause)),
            charger(|c| c.override_until = Some(ts("2026-11-15T19:30:00Z"))),
            charger(|c| c.freshness = Freshness::Stale),
            charger(|c| c.reading.as_mut().unwrap().state = ChargerState::Offline),
            charger(|_| ()),
        ];
        assert_eq!(
            texts(&s),
            [
                row("bathroom", "Shed to – · normally –", Tone::Normal),
                row(
                    "heat_pump",
                    "Shed to 20.0 °C · normally 24.0 °C",
                    Tone::Normal
                ),
                row("car", "Limited to 6 A", Tone::Normal),
                row("car", "Paused", Tone::Normal),
                row("car", "App limit until 20:30", Tone::Normal),
                row("car", "Not responding", Tone::Alert),
                row("car", "Not responding", Tone::Alert),
            ]
        );
        s.mode = Mode::Observe;
        s.devices = vec![charger(|c| c.limit = Some(ChargerTarget::Pause))];
        assert_eq!(texts(&s), [row("car", "Would pause", Tone::Normal)]);
    }

    #[test]
    fn devices_are_anchored_at_their_pin_or_room() {
        let plan = crate::house::tests::example_plan();
        // Every device the example places is found; something unplaced isn't.
        let placed: Vec<_> = plan
            .storeys
            .iter()
            .flat_map(|s| {
                s.rooms
                    .iter()
                    .flat_map(|r| {
                        r.heaters
                            .iter()
                            .cloned()
                            .chain(r.icons.iter().map(|i| i.device.clone()))
                    })
                    .chain(s.pins.iter().map(|p| p.icon.device.clone()))
            })
            .collect();
        assert_ne!(placed, Vec::<String>::new());
        for d in &placed {
            assert!(plan.anchor(d).is_some(), "{d}");
        }
        assert_eq!(plan.anchor("nowhere"), None);
        // A pin wins over the room.
        let (storey, pin) = plan
            .storeys
            .iter()
            .enumerate()
            .find_map(|(i, s)| s.pins.first().map(|p| (i, p.clone())))
            .expect("the example pins a device");
        assert_eq!(
            plan.anchor(&pin.icon.device),
            Some(Anchor {
                storey,
                left: pin.left,
                top: pin.top
            })
        );
    }
}
