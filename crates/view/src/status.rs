//! The live header: what the engine's latest [`Status`] looks like on the page. The server
//! builds it for every status and streams it to the browser (`/api/stream`).

use energybrain_core::charger::{ChargerMode, ChargerTarget};
use energybrain_core::energy::Freshness;
use energybrain_core::guard::GuardStatus;
use energybrain_core::io::{DeviceDetail, DeviceStatus, HeatPumpStatus, Status};
use energybrain_core::tariff::Tier;
use energybrain_core::units::{Ampere, Celsius, Kw, Kwh};
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::dashboard::{Callout, Headline, MonthCard, callouts, headline, month_card};
use crate::fmt::{LocalClock, num, qty};

/// A device counts as drawing above this (as the engine's floor power learning does).
const HEATING: f64 = 0.05;

/// Whether a device drawing `kw` counts as drawing (a floor: heating).
pub(crate) fn heating(kw: f64) -> bool {
    kw > HEATING
}

/// How a tile or chip should stand out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// Nothing to note.
    Normal,
    /// Worth a look: the hour is heading over its limit.
    Warn,
    /// Something is wrong or the limit can't be held.
    Alert,
}

/// One labelled value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tile {
    /// Label.
    pub key: String,
    /// The value, with its unit.
    pub value: String,
    /// A second line.
    pub detail: Option<String>,
    /// Emphasis.
    pub tone: Tone,
}

impl Tile {
    fn new(key: &str, value: impl Into<String>, detail: Option<String>, tone: Tone) -> Self {
        Self {
            key: key.to_owned(),
            value: value.into(),
            detail,
            tone,
        }
    }
}

/// The running hour against its limit, for a progress bar.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HourBudget {
    /// "17:00–18:00".
    pub label: String,
    /// Used so far.
    pub used: f64,
    /// Projection for the hour.
    pub projected: Option<f64>,
    /// What the guard acts on.
    pub limit: f64,
    /// "1.20 of 4.70 kWh".
    pub text: String,
    /// "projected 5.20 kWh".
    pub detail: String,
    /// Emphasis: over the limit is an alert, a projection over it a warning.
    pub tone: Tone,
}

/// What a device is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    /// Not drawing power (or nothing known).
    Idle,
    /// Drawing power: a floor heating, a car charging, a monitored load running.
    Drawing,
    /// Shed by the guard (observe mode: would be): a floor at its cap, a charger limited.
    Shed,
    /// The user overrode it.
    Overridden,
}

/// One device, for the device list (and later the house view).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceChip {
    /// Device id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Its kind, as in the configuration (`floor`, `ev_charger`, `monitor`).
    pub kind: String,
    /// State.
    pub state: DeviceState,
    /// The state in words for its kind ("heating", "limit 10 A", "running", …).
    pub label: String,
    /// A floor's thermostat setpoint, or the current a charger offers the car ("16 A").
    pub setpoint: Option<String>,
    /// Small text under `setpoint`: a floor's own setpoint when it differs from the
    /// thermostat's ("base 26.5 °C"), or "offered" for a charger.
    pub base: Option<String>,
    /// Its power ("(est.)" when estimated).
    pub power: String,
    /// Shedding switched off for it.
    pub excluded: bool,
}

/// The header.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusBar {
    /// When the status was computed (Unix seconds).
    pub at: i64,
    /// `HH:MM` of `at`, local.
    pub updated: String,
    /// Mode, as configured (`off`, `observe`, `active`).
    pub mode: String,
    /// The house's power now (`"2.41 kW"`, `"–"` without a reading).
    pub power: String,
    /// The worst of the hour, the guard and the meter: the live pill's dot.
    pub health: Tone,
    /// The dashboard's headline.
    pub headline: Headline,
    /// The dashboard's month card.
    pub month: MonthCard,
    /// Devices in an exceptional state, for the dashboard's plan.
    pub callouts: Vec<Callout>,
    /// The running hour.
    pub hour: HourBudget,
    /// Mode, guard, power, EV, month.
    pub tiles: Vec<Tile>,
    /// Every device, in configuration order.
    pub devices: Vec<DeviceChip>,
}

/// The header for `status`, with local times in `tz`.
pub fn status_bar(status: &Status, tz: &TimeZone) -> StatusBar {
    let hour = status.hour;
    let clock = LocalClock::of(tz, &[hour.start()]);
    let used = status.used.value();
    let projected = status.projected.map(Kwh::value);
    let limit = status.limit.effective.value();
    let hour = HourBudget {
        label: clock.span(hour.start().as_second(), hour.end().as_second()),
        used,
        projected,
        limit,
        text: format!(
            "{} of {}",
            num(Some(used), 2),
            qty(Some(limit), 2, Kwh::UNIT)
        ),
        detail: format!("projected {}", qty(projected, 2, Kwh::UNIT)),
        tone: if used > limit {
            Tone::Alert
        } else if projected.is_some_and(|p| p > limit) {
            Tone::Warn
        } else {
            Tone::Normal
        },
    };
    let power = qty(status.power.map(Kw::value), 2, Kw::UNIT);
    let tiles = vec![
        Tile::new("Mode", status.mode.as_str(), None, Tone::Normal),
        guard_tile(status.guard),
        Tile::new(
            "Power",
            power.clone(),
            match status.freshness {
                Freshness::Fresh => None,
                other => Some(format!("meter {}", freshness(other))),
            },
            if status.freshness == Freshness::Fresh {
                Tone::Normal
            } else {
                Tone::Alert
            },
        ),
        Tile::new(
            "Month",
            format!(
                "{} top-3 average",
                qty(Some(status.top_average.value()), 2, Kw::UNIT)
            ),
            Some(tier_text(&status.tier)),
            Tone::Normal,
        ),
    ];
    StatusBar {
        at: status.at.as_second(),
        updated: LocalClock::of(tz, &[status.at]).hm(status.at.as_second()),
        mode: status.mode.as_str().to_owned(),
        power,
        headline: headline(status, tz),
        month: month_card(status),
        callouts: callouts(status, tz),
        health: tiles.iter().map(|t| t.tone).fold(hour.tone, worst),
        hour,
        tiles,
        devices: status.devices.iter().map(device_chip).collect(),
    }
}

/// The tone that stands out more.
fn worst(a: Tone, b: Tone) -> Tone {
    match (a, b) {
        (Tone::Alert, _) | (_, Tone::Alert) => Tone::Alert,
        (Tone::Warn, _) | (_, Tone::Warn) => Tone::Warn,
        (Tone::Normal, Tone::Normal) => Tone::Normal,
    }
}

fn guard_tile(guard: GuardStatus) -> Tile {
    let tone = match guard {
        // Shedding is the guard doing its job.
        GuardStatus::Idle | GuardStatus::Disabled | GuardStatus::Shedding => Tone::Normal,
        GuardStatus::LimitUnreachable | GuardStatus::MeterStale => Tone::Alert,
    };
    Tile::new("Guard", guard.as_str().replace('_', " "), None, tone)
}

fn freshness(f: Freshness) -> &'static str {
    match f {
        Freshness::NoData => "no data",
        Freshness::Fresh => "fresh",
        Freshness::Stale => "stale",
    }
}

/// "2–5 kW · 233 kr/month".
pub fn tier_text(t: &Tier) -> String {
    let to =
        t.to.map_or_else(|| "∞".to_owned(), |to| num(Some(to.value()), 0));
    format!(
        "tier {}–{to} kW · {} kr/month",
        num(Some(t.from.value()), 0),
        num(Some(t.price.value()), 0)
    )
}

fn charger_mode(m: ChargerMode) -> String {
    match m {
        ChargerMode::Offline => "offline".to_owned(),
        ChargerMode::Disconnected => "no car".to_owned(),
        ChargerMode::AwaitingStart => "awaiting start".to_owned(),
        ChargerMode::Charging => "charging".to_owned(),
        ChargerMode::Completed => "completed".to_owned(),
        ChargerMode::Error => "error".to_owned(),
        ChargerMode::ReadyToCharge => "ready to charge".to_owned(),
        ChargerMode::AwaitingAuthentication => "awaiting authentication".to_owned(),
        ChargerMode::Deauthenticating => "deauthenticating".to_owned(),
        ChargerMode::Unknown(code) => format!("mode {code}"),
    }
}

/// A heat pump's chip parts. Nothing reports whether it runs: heating is what it is set to
/// do, and its setpoint is our last command (or its base).
fn heat_pump_chip(
    h: &HeatPumpStatus,
) -> (
    &'static str,
    DeviceState,
    String,
    Option<String>,
    Option<String>,
) {
    let celsius = |c: Celsius| qty(Some(c.value()), 1, Celsius::UNIT);
    let (state, label) = if h.shed {
        (DeviceState::Shed, "set back")
    } else if h.override_until.is_some() {
        (DeviceState::Overridden, "override")
    } else if h.base.is_some() {
        (DeviceState::Drawing, "heating")
    } else {
        (DeviceState::Idle, "off")
    };
    let base = h
        .base
        .filter(|_| h.shed)
        .map(|b| format!("base {}", celsius(b)));
    (
        "heat_pump",
        state,
        label.to_owned(),
        h.sent.or(h.base).map(celsius),
        base,
    )
}

fn device_chip(d: &DeviceStatus) -> DeviceChip {
    let celsius = |c: Option<Celsius>| qty(c.map(Celsius::value), 1, Celsius::UNIT);
    let drawing = d
        .load
        .is_some_and(|l| !l.estimated && heating(l.power.value()));
    let power = match d.load {
        Some(l) if l.estimated => format!("{} (est.)", qty(Some(l.power.value()), 2, Kw::UNIT)),
        Some(l) => qty(Some(l.power.value()), 2, Kw::UNIT),
        None => qty(None, 2, Kw::UNIT),
    };
    let (kind, state, label, setpoint, base) = match &d.detail {
        DeviceDetail::Floor(z) => {
            let state = if z.shed {
                DeviceState::Shed
            } else if z.override_until.is_some() {
                DeviceState::Overridden
            } else if z.power.is_some_and(|p| heating(p.value())) {
                DeviceState::Drawing
            } else {
                DeviceState::Idle
            };
            let label = match state {
                DeviceState::Idle => "idle",
                DeviceState::Drawing => "heating",
                DeviceState::Shed => "shed",
                DeviceState::Overridden => "override",
            };
            let base = (z.base != z.reported && z.base.is_some())
                .then(|| format!("base {}", celsius(z.base)));
            (
                "floor",
                state,
                label.to_owned(),
                Some(celsius(z.reported)),
                base,
            )
        }
        DeviceDetail::HeatPump(h) => heat_pump_chip(h),
        DeviceDetail::Charger(c) => {
            let (state, label) = if c.override_until.is_some() {
                (DeviceState::Overridden, "app limit".to_owned())
            } else if let Some(l) = c.limit {
                let label = match l {
                    ChargerTarget::Pause => "paused".to_owned(),
                    ChargerTarget::Limit(a) => {
                        format!("limit {}", qty(Some(a.value()), 0, Ampere::UNIT))
                    }
                };
                (DeviceState::Shed, label)
            } else {
                match c.reading.filter(|_| c.freshness == Freshness::Fresh) {
                    Some(r) if drawing => (DeviceState::Drawing, charger_mode(r.mode)),
                    Some(r) => (DeviceState::Idle, charger_mode(r.mode)),
                    None => (DeviceState::Idle, freshness(c.freshness).to_owned()),
                }
            };
            // The current the charger offers the car, in the slot a floor uses for its setpoint.
            let offered = c
                .reading
                .filter(|_| c.freshness == Freshness::Fresh)
                .map(|r| qty(Some(r.offered.value()), 0, Ampere::UNIT));
            let note = offered.is_some().then(|| "offered".to_owned());
            ("ev_charger", state, label, offered, note)
        }
        DeviceDetail::Monitor(_) => {
            let (state, label) = if drawing {
                (DeviceState::Drawing, "running")
            } else {
                (DeviceState::Idle, "idle")
            };
            ("monitor", state, label.to_owned(), None, None)
        }
    };
    DeviceChip {
        id: d.id.to_string(),
        name: d.name.clone(),
        kind: kind.to_owned(),
        state,
        label,
        setpoint,
        base,
        power,
        excluded: d.shed_state().is_some_and(|s| !s.allowed),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_core::charger::{ChargerReading, ChargerStatus};
    use energybrain_core::io::{FloorStatus, Load, fixtures};
    use energybrain_core::mode::Mode;
    use energybrain_core::peaks::{HourLimit, LimitBasis};
    use energybrain_core::tariff::TierIndex;
    use energybrain_core::time::HourStart;
    use energybrain_core::units::Kr;
    use jiff::Timestamp;

    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn oslo() -> TimeZone {
        TimeZone::get("Europe/Oslo").unwrap()
    }

    fn zone() -> FloorStatus {
        FloorStatus {
            base: Some(Celsius::new(26.5)),
            reported: Some(Celsius::new(26.5)),
            decision: Some(Celsius::new(26.5)),
            reasons: vec![],
            shed: false,
            shed_allowed: true,
            override_until: None,
            power: Some(Kw::new(0.01)),
            heating_kw: None,
        }
    }

    fn charger(limit: Option<ChargerTarget>) -> ChargerStatus {
        ChargerStatus {
            freshness: Freshness::Fresh,
            available: true,
            reading: Some(ChargerReading {
                at: ts("2026-11-15T17:19:30Z"),
                mode: ChargerMode::Charging,
                power: Kw::new(2.3),
                session: Kwh::new(4.0),
                dynamic_current: None,
                max_current: Some(Ampere::new(16.0)),
                offered: Ampere::new(16.0),
                connected: true,
            }),
            limit,
            shed_allowed: true,
            override_until: None,
        }
    }

    pub(crate) fn status() -> Status {
        let shed = FloorStatus {
            shed: true,
            reported: Some(Celsius::new(22.5)),
            decision: Some(Celsius::new(22.5)),
            power: Some(Kw::new(1.4)),
            ..zone()
        };
        let heating = FloorStatus {
            power: Some(Kw::new(0.6)),
            shed_allowed: false,
            ..zone()
        };
        let overridden = FloorStatus {
            override_until: Some(ts("2026-11-15T19:00:00Z")),
            ..zone()
        };
        Status {
            at: ts("2026-11-15T17:20:00Z"),
            mode: Mode::Observe,
            guard: GuardStatus::Shedding,
            hour: HourStart::containing(ts("2026-11-15T17:20:00Z")),
            used: Kwh::new(1.2),
            projected: Some(Kwh::new(5.2)),
            power: Some(Kw::new(6.0)),
            freshness: Freshness::Fresh,
            meter_last_seen: Some(ts("2026-11-15T17:19:58Z")),
            limit: HourLimit {
                allowed: Kwh::new(5.0),
                effective: Kwh::new(4.7),
                basis: LimitBasis::TierBound,
            },
            top_days: vec![],
            top_average: Kw::new(3.4),
            tier: Tier {
                index: TierIndex(1),
                from: Kw::new(2.0),
                to: Some(Kw::new(5.0)),
                price: Kr::new(233.0),
            },
            devices: vec![
                fixtures::floor("bathroom", shed),
                fixtures::floor("laundry", heating),
                fixtures::floor("hallway", overridden),
                fixtures::floor("basement", zone()),
                fixtures::charger(
                    "car",
                    charger(Some(ChargerTarget::Limit(Ampere::new(10.0)))),
                ),
                fixtures::monitor("heat_pump", Some(0.9)),
            ],
        }
    }

    #[test]
    fn status_bar_json() {
        let bar = status_bar(&status(), &oslo());
        insta::assert_snapshot!(serde_json::to_string_pretty(&bar).unwrap());
        let back: StatusBar = serde_json::from_str(&serde_json::to_string(&bar).unwrap()).unwrap();
        assert_eq!(back, bar);
    }

    #[test]
    fn the_hour_tone_follows_used_and_projected() {
        let mut s = status();
        let tone = |s: &Status| status_bar(s, &oslo()).hour.tone;
        assert_eq!(tone(&s), Tone::Warn);
        s.projected = None;
        assert_eq!(tone(&s), Tone::Normal);
        s.used = Kwh::new(4.8);
        assert_eq!(tone(&s), Tone::Alert);
    }

    #[test]
    fn health_is_the_worst_tone() {
        let health = |s: &Status| status_bar(s, &oslo()).health;
        let mut s = status();
        // Shedding: warn.
        assert_eq!(health(&s), Tone::Warn);
        s.guard = GuardStatus::Idle;
        s.projected = None;
        assert_eq!(health(&s), Tone::Normal);
        // A stale meter or an hour over the limit: alert.
        s.freshness = Freshness::Stale;
        assert_eq!(health(&s), Tone::Alert);
        s.freshness = Freshness::Fresh;
        s.used = Kwh::new(4.8);
        assert_eq!(health(&s), Tone::Alert);
        assert_eq!(worst(Tone::Warn, Tone::Normal), Tone::Warn);
    }

    #[test]
    fn guard_and_meter_tones() {
        let tiles = |s: &Status| status_bar(s, &oslo()).tiles;
        let mut s = status();
        for (guard, tone) in [
            (GuardStatus::Idle, Tone::Normal),
            (GuardStatus::Disabled, Tone::Normal),
            (GuardStatus::Shedding, Tone::Normal),
            (GuardStatus::LimitUnreachable, Tone::Alert),
            (GuardStatus::MeterStale, Tone::Alert),
        ] {
            s.guard = guard;
            assert_eq!(tiles(&s)[1].tone, tone, "{guard:?}");
        }
        s.freshness = Freshness::Stale;
        s.power = None;
        let power = &tiles(&s)[2];
        assert_eq!(
            (power.value.as_str(), power.detail.as_deref(), power.tone),
            ("–", Some("meter stale"), Tone::Alert)
        );
        s.freshness = Freshness::NoData;
        assert_eq!(tiles(&s)[2].detail.as_deref(), Some("meter no data"));
        // The charger is in the device list only, never a tile of its own.
        assert_eq!(
            tiles(&s).iter().map(|t| t.key.as_str()).collect::<Vec<_>>(),
            ["Mode", "Guard", "Power", "Month"]
        );
    }

    fn chip(d: &DeviceStatus) -> (String, DeviceState, String, String, bool) {
        let c = device_chip(d);
        (c.kind, c.state, c.label, c.power, c.excluded)
    }

    #[test]
    fn heat_pump_chips() {
        // Set back, overridden, heating, switched off from the remote.
        let pump = |h: HeatPumpStatus| device_chip(&fixtures::heat_pump("heat_pump", h));
        let set_back = pump(HeatPumpStatus {
            shed: true,
            decision: Some(Celsius::new(20.0)),
            sent: Some(Celsius::new(20.0)),
            ..fixtures::heat_pump_status()
        });
        assert_eq!(
            (
                set_back.kind.as_str(),
                set_back.state,
                set_back.label.as_str(),
                set_back.setpoint.as_deref(),
                set_back.base.as_deref(),
                set_back.power.as_str(),
            ),
            (
                "heat_pump",
                DeviceState::Shed,
                "set back",
                Some("20.0 °C"),
                Some("base 24.0 °C"),
                "1.00 kW (est.)"
            )
        );
        let overridden = pump(HeatPumpStatus {
            override_until: Some(ts("2026-11-15T19:00:00Z")),
            ..fixtures::heat_pump_status()
        });
        assert_eq!(
            (overridden.state, overridden.label.as_str()),
            (DeviceState::Overridden, "override")
        );
        let heating = pump(fixtures::heat_pump_status());
        assert_eq!(
            (
                heating.label.as_str(),
                heating.setpoint.as_deref(),
                heating.base
            ),
            ("heating", Some("24.0 °C"), None)
        );
        let off = pump(HeatPumpStatus {
            base: None,
            decision: None,
            ..fixtures::heat_pump_status()
        });
        assert_eq!(
            (off.state, off.label.as_str(), off.setpoint),
            (DeviceState::Idle, "off", None)
        );
    }

    #[test]
    fn device_chips_cover_every_kind() {
        let row = |kind: &str, state, label: &str, power: &str, excluded| {
            (
                kind.to_owned(),
                state,
                label.to_owned(),
                power.to_owned(),
                excluded,
            )
        };
        // A floor with an estimated load.
        let mut floor = fixtures::floor("bathroom", zone());
        floor.load = Some(Load {
            power: Kw::new(1.0),
            estimated: true,
        });
        assert_eq!(
            chip(&floor),
            row("floor", DeviceState::Idle, "idle", "1.00 kW (est.)", false)
        );
        // Chargers: the app's limit, a pause, a limit, charging, idle, stale.
        let with = |c: ChargerStatus, load: Option<f64>| {
            let mut d = fixtures::charger("car", c);
            d.load = load.map(|kw| Load {
                power: Kw::new(kw),
                estimated: false,
            });
            chip(&d)
        };
        let mut app = charger(None);
        app.override_until = Some(ts("2026-11-15T19:00:00Z"));
        assert_eq!(with(app, None).2, "app limit");
        assert_eq!(with(charger(Some(ChargerTarget::Pause)), None).2, "paused");
        assert_eq!(
            with(charger(Some(ChargerTarget::Limit(Ampere::new(8.0)))), None).1,
            DeviceState::Shed
        );
        assert_eq!(
            with(charger(None), Some(2.3)),
            row(
                "ev_charger",
                DeviceState::Drawing,
                "charging",
                "2.30 kW",
                false
            )
        );
        assert_eq!(with(charger(None), None).1, DeviceState::Idle);
        let mut stale = charger(None);
        stale.freshness = Freshness::Stale;
        stale.shed_allowed = false;
        assert_eq!(
            with(stale, None),
            row("ev_charger", DeviceState::Idle, "stale", "–", true)
        );
        let car = device_chip(&fixtures::charger("car", charger(None)));
        assert_eq!(
            (car.setpoint.as_deref(), car.base.as_deref()),
            (Some("16 A"), Some("offered"))
        );
        let mut unread = charger(None);
        unread.reading = None;
        assert_eq!(with(unread, None).2, "fresh");
        let unread = device_chip(&fixtures::charger("car", unread));
        assert_eq!((unread.setpoint, unread.base), (None, None));
        // Monitors.
        assert_eq!(
            chip(&fixtures::monitor("heat_pump", Some(0.9))),
            row("monitor", DeviceState::Drawing, "running", "0.90 kW", false)
        );
        assert_eq!(
            chip(&fixtures::monitor("heat_pump", None)).1,
            DeviceState::Idle
        );
    }

    #[test]
    fn charger_modes_read_as_words() {
        let modes = [
            ChargerMode::Offline,
            ChargerMode::Disconnected,
            ChargerMode::AwaitingStart,
            ChargerMode::Charging,
            ChargerMode::Completed,
            ChargerMode::Error,
            ChargerMode::ReadyToCharge,
            ChargerMode::AwaitingAuthentication,
            ChargerMode::Deauthenticating,
            ChargerMode::Unknown(42),
        ];
        assert_eq!(
            modes.map(charger_mode),
            [
                "offline",
                "no car",
                "awaiting start",
                "charging",
                "completed",
                "error",
                "ready to charge",
                "awaiting authentication",
                "deauthenticating",
                "mode 42"
            ]
        );
    }

    #[test]
    fn the_top_tier_is_open_ended() {
        let t = Tier {
            index: TierIndex(3),
            from: Kw::new(10.0),
            to: None,
            price: Kr::new(585.0),
        };
        assert_eq!(tier_text(&t), "tier 10–∞ kW · 585 kr/month");
    }
}
