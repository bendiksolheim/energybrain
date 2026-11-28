//! Prometheus text exposition, rendered from the latest status plus write counters.
//!
//! Metric names are fixed by PLAN.md so a dashboard can be built against them later; per-device
//! metrics carry a `device` label (PLAN.md §11).

use std::collections::BTreeMap;
use std::fmt::Write as _;

use energybrain_core::charger::ChargerStatus;
use energybrain_core::ids::DeviceId;
use energybrain_core::io::{Output, Status};
use energybrain_core::mode::Mode;

/// Write counters; everything else comes from the status at render time.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Metrics {
    writes: BTreeMap<DeviceId, u64>,
    would_writes: BTreeMap<DeviceId, u64>,
    charger_writes: u64,
    charger_would_writes: u64,
}

impl Metrics {
    /// Counts the writes and would-writes among the engine's outputs.
    pub fn record(&mut self, output: &Output) {
        match output {
            Output::WriteSetpoint { device, .. } => {
                *self.writes.entry(device.clone()).or_default() += 1;
            }
            Output::WouldWriteSetpoint { device, .. } => {
                *self.would_writes.entry(device.clone()).or_default() += 1;
            }
            Output::WriteCharger { .. } => self.charger_writes += 1,
            Output::WouldWriteCharger { .. } => self.charger_would_writes += 1,
            Output::PersistChargerWrite { .. }
            | Output::PublishStatus(_)
            | Output::PersistHour(_)
            | Output::PersistFloorWrite { .. }
            | Output::PersistFloorBase { .. }
            | Output::PersistOverride { .. }
            | Output::PersistDeviceHour { .. }
            | Output::PersistFloorStats { .. }
            | Output::PersistMode(_)
            | Output::PersistShedAllowed { .. }
            | Output::PersistEvent(_) => {}
        }
    }

    /// Renders every metric.
    pub fn render(&self, status: Option<&Status>, mqtt_connected: bool) -> String {
        let mut out = Text::default();
        out.gauge(
            "energybrain_mqtt_connected",
            &[],
            f64::from(u8::from(mqtt_connected)),
        );
        if let Some(s) = status {
            out.gauge("energybrain_hour_used_kwh", &[], s.used.value());
            if let Some(p) = s.projected {
                out.gauge("energybrain_hour_projected_kwh", &[], p.value());
            }
            out.gauge("energybrain_hour_limit_kwh", &[], s.limit.effective.value());
            if let Some(p) = s.power {
                out.gauge("energybrain_meter_power_kw", &[], p.value());
            }
            if let Some(t) = s.meter_last_seen {
                #[allow(clippy::cast_precision_loss)] // epoch seconds fit an f64 exactly
                out.gauge(
                    "energybrain_meter_last_seen_seconds",
                    &[],
                    t.as_second() as f64,
                );
            }
            for (i, day) in s.top_days.iter().enumerate() {
                let rank = (i + 1).to_string();
                out.gauge(
                    "energybrain_month_top_kwh",
                    &[("rank", &rank)],
                    day.kwh.value(),
                );
            }
            out.gauge("energybrain_month_avg_top3_kwh", &[], s.top_average.value());
            #[allow(clippy::cast_precision_loss)] // a handful of tiers
            out.gauge("energybrain_tier", &[], s.tier.index.0 as f64);
            for m in [Mode::Off, Mode::Observe, Mode::Active] {
                out.gauge(
                    "energybrain_mode",
                    &[("mode", m.as_str())],
                    f64::from(u8::from(m == s.mode)),
                );
            }
            for (d, z) in s.floors() {
                let id = d.id.as_str();
                for (kind, v) in [
                    ("base", z.base),
                    ("decision", z.decision),
                    ("reported", z.reported),
                ] {
                    if let Some(v) = v {
                        out.gauge(
                            "energybrain_zone_setpoint_celsius",
                            &[("device", id), ("kind", kind)],
                            v.value(),
                        );
                    }
                }
                out.gauge(
                    "energybrain_zone_shed",
                    &[("device", id)],
                    f64::from(u8::from(z.shed)),
                );
            }
            for d in &s.devices {
                if let Some(load) = d.load {
                    let source = if load.estimated {
                        "estimated"
                    } else {
                        "measured"
                    };
                    out.gauge(
                        "energybrain_device_load_kw",
                        &[("device", d.id.as_str()), ("source", source)],
                        load.power.value(),
                    );
                }
            }
            if let Some((_, c)) = s.chargers().next() {
                self.charger(&mut out, c);
            }
        }
        for (name, counts) in [
            ("energybrain_zone_writes_total", &self.writes),
            ("energybrain_zone_would_write_total", &self.would_writes),
        ] {
            for (device, n) in counts {
                #[allow(clippy::cast_precision_loss)] // counts stay far below 2^53
                out.counter(name, &[("device", device.as_str())], *n as f64);
            }
        }
        out.0
    }
}

impl Metrics {
    /// The EV charger's metrics (PLAN.md §9). The limit is only present while limited
    /// (0 = paused).
    fn charger(&self, out: &mut Text, c: &ChargerStatus) {
        out.gauge(
            "energybrain_ev_available",
            &[],
            f64::from(u8::from(c.available)),
        );
        if let Some(r) = &c.reading {
            out.gauge("energybrain_ev_power_kw", &[], r.power.value());
            out.gauge("energybrain_ev_offered_amps", &[], r.offered.value());
        }
        if let Some(l) = c.limit {
            out.gauge("energybrain_ev_limit_amps", &[], l.current().value());
        }
        #[allow(clippy::cast_precision_loss)] // counts stay far below 2^53
        {
            out.counter(
                "energybrain_ev_writes_total",
                &[],
                self.charger_writes as f64,
            );
            out.counter(
                "energybrain_ev_would_write_total",
                &[],
                self.charger_would_writes as f64,
            );
        }
    }
}

/// Builds the text format, emitting each `# TYPE` line once.
#[derive(Default)]
struct Text(String, Vec<&'static str>);

impl Text {
    fn gauge(&mut self, name: &'static str, labels: &[(&str, &str)], v: f64) {
        self.sample(name, "gauge", labels, v);
    }

    fn counter(&mut self, name: &'static str, labels: &[(&str, &str)], v: f64) {
        self.sample(name, "counter", labels, v);
    }

    fn sample(&mut self, name: &'static str, kind: &str, labels: &[(&str, &str)], v: f64) {
        if !self.1.contains(&name) {
            self.1.push(name);
            let _ = writeln!(self.0, "# TYPE {name} {kind}");
        }
        let labels: Vec<String> = labels.iter().map(|(k, v)| format!("{k}=\"{v}\"")).collect();
        let labels = if labels.is_empty() {
            String::new()
        } else {
            format!("{{{}}}", labels.join(","))
        };
        let _ = writeln!(self.0, "{name}{labels} {v}");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_core::charger::{ChargerMode, ChargerReading, ChargerTarget, ChargerWrite};
    use energybrain_core::energy::{Freshness, HourEnergy, Quality};
    use energybrain_core::guard::GuardStatus;
    use energybrain_core::io::{Event, EventKind, FloorStatus, fixtures};
    use energybrain_core::peaks::{DayPeak, HourLimit, LimitBasis};
    use energybrain_core::tariff::{Tier, TierIndex};
    use energybrain_core::time::HourStart;
    use energybrain_core::units::Ampere;
    use energybrain_core::units::{Celsius, Kr, Kw, Kwh};
    use jiff::SignedDuration;
    use jiff::Timestamp;

    use super::*;

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    pub(crate) fn status() -> Status {
        let hour = HourStart::containing(ts("2026-11-15T17:00:00Z"));
        Status {
            at: ts("2026-11-15T17:20:00Z"),
            mode: Mode::Observe,
            guard: GuardStatus::Shedding,
            hour,
            used: Kwh::new(1.5),
            projected: Some(Kwh::new(5.25)),
            power: Some(Kw::new(6.0)),
            freshness: Freshness::Fresh,
            meter_last_seen: Some(ts("2026-11-15T17:19:58Z")),
            limit: HourLimit {
                allowed: Kwh::new(5.0),
                effective: Kwh::new(4.7),
                basis: LimitBasis::TierBound,
            },
            top_days: vec![
                DayPeak {
                    date: jiff::civil::date(2026, 11, 14),
                    hour,
                    kwh: Kwh::new(4.5),
                },
                DayPeak {
                    date: jiff::civil::date(2026, 11, 13),
                    hour,
                    kwh: Kwh::new(4.0),
                },
            ],
            top_average: Kw::new(4.25),
            tier: Tier {
                index: TierIndex(1),
                from: Kw::new(2.0),
                to: Some(Kw::new(5.0)),
                price: Kr::new(233.0),
            },
            devices: vec![fixtures::floor(
                "bathroom",
                FloorStatus {
                    base: Some(Celsius::new(26.5)),
                    reported: Some(Celsius::new(26.5)),
                    decision: Some(Celsius::new(22.5)),
                    reasons: vec![],
                    shed: true,
                    shed_allowed: true,
                    override_until: None,
                    power: Some(Kw::new(1.5)),
                    heating_kw: Some(Kw::new(1.5)),
                },
            )],
        }
    }

    fn set_charger(s: &mut Status, c: ChargerStatus) {
        s.devices.truncate(1);
        s.devices.push(fixtures::charger("car", c));
    }

    fn bathroom() -> DeviceId {
        DeviceId::new("bathroom").unwrap()
    }

    #[test]
    fn renders_every_metric() {
        let mut m = Metrics::default();
        let write = Output::WriteSetpoint {
            device: bathroom(),
            value: Celsius::new(22.5),
            reasons: vec![],
        };
        let would = Output::WouldWriteSetpoint {
            device: bathroom(),
            value: Celsius::new(22.5),
            reasons: vec![],
        };
        m.record(&write);
        m.record(&would);
        m.record(&would);
        let charger_write = ChargerWrite {
            current: Ampere::new(8.0),
            ttl: SignedDuration::from_mins(10),
        };
        m.record(&Output::WriteCharger {
            device: DeviceId::new("car").unwrap(),
            write: charger_write,
            reason: String::new(),
        });
        m.record(&Output::WouldWriteCharger {
            device: DeviceId::new("car").unwrap(),
            write: charger_write,
            reason: String::new(),
        });
        let mut s = status();
        set_charger(
            &mut s,
            ChargerStatus {
                freshness: Freshness::Fresh,
                available: true,
                reading: Some(ChargerReading {
                    at: ts("2026-11-15T17:19:40Z"),
                    mode: ChargerMode::Charging,
                    power: Kw::new(1.84),
                    session: Kwh::new(3.0),
                    dynamic_current: Some(Ampere::new(8.0)),
                    max_current: Some(Ampere::new(16.0)),
                    offered: Ampere::new(8.0),
                    connected: true,
                }),
                limit: Some(ChargerTarget::Limit(Ampere::new(8.0))),
                shed_allowed: true,
                override_until: None,
            },
        );
        s.devices.push(fixtures::monitor("heat_pump", Some(0.9)));
        s.devices[0].load = Some(energybrain_core::io::Load {
            power: Kw::new(1.5),
            estimated: true,
        });
        insta::assert_snapshot!(m.render(Some(&s), true));
        // Without a reading or a limit, only availability and the counters.
        set_charger(
            &mut s,
            ChargerStatus {
                freshness: Freshness::NoData,
                available: false,
                reading: None,
                limit: None,
                shed_allowed: true,
                override_until: None,
            },
        );
        let text = m.render(Some(&s), true);
        assert!(text.contains("energybrain_ev_available 0"));
        assert!(!text.contains("energybrain_ev_power_kw") && !text.contains("ev_limit_amps"));
    }

    #[test]
    fn without_a_status_only_connection_and_counters() {
        let mut s = status();
        s.projected = None;
        s.power = None;
        s.meter_last_seen = None;
        s.devices[0] = fixtures::floor("bathroom", fixtures::floor_status());
        let text = Metrics::default().render(Some(&s), false);
        assert!(
            !text.contains("projected")
                && !text.contains("meter_power")
                && !text.contains("kind=\"base\"")
        );
        assert_eq!(
            Metrics::default().render(None, false),
            "# TYPE energybrain_mqtt_connected gauge\nenergybrain_mqtt_connected 0\n"
        );
    }

    #[test]
    fn other_outputs_are_not_counted() {
        let mut m = Metrics::default();
        let hour = HourStart::containing(ts("2026-11-15T17:00:00Z"));
        let outputs = [
            Output::PublishStatus(Box::new(status())),
            Output::PersistHour(HourEnergy {
                hour,
                kwh: Kwh::ZERO,
                quality: Quality::Measured,
            }),
            Output::PersistFloorWrite {
                device: bathroom(),
                value: Celsius::new(1.0),
                at: ts("2026-11-15T17:00:00Z"),
            },
            Output::PersistFloorBase {
                device: bathroom(),
                value: Celsius::new(1.0),
            },
            Output::PersistOverride {
                device: bathroom(),
                manual: None,
            },
            Output::PersistDeviceHour {
                device: bathroom(),
                hour,
                kwh: Kwh::ZERO,
            },
            Output::PersistFloorStats {
                device: bathroom(),
                heating_kw: Kw::ZERO,
            },
            Output::PersistMode(Mode::Off),
            Output::PersistChargerWrite {
                device: DeviceId::new("car").unwrap(),
                write: None,
            },
            Output::PersistShedAllowed {
                device: bathroom(),
                allowed: true,
            },
            Output::PersistEvent(Event {
                at: ts("2026-11-15T17:00:00Z"),
                mode: Mode::Off,
                kind: EventKind::OverrideExpired { device: bathroom() },
            }),
        ];
        for o in &outputs {
            m.record(o);
        }
        assert_eq!(m, Metrics::default());
    }
}
