//! Pure translation between MQTT messages and engine inputs/outputs.
//!
//! Inbound: HAN frames on the meter topic, plain-number values from the `zwave_thermostat`
//! driver's topics (Z-Wave JS UI "value only"), what a `tasmota_ir` blaster received, and our
//! own Easy MQTT control topics (`<prefix>/…/set`). Outbound: setpoint writes to
//! `<setpoint topic>/set`, heat pump commands to the blaster's command topic, and retained
//! status topics for HomeKit: every sheddable device has `<prefix>/device/<id>/shed` and
//! `<prefix>/device/<id>/shed_allowed` (+ `/set`), whatever its kind (a charger is "shed"
//! while limited). Retained topics are only re-published when their payload changes, and all
//! of them again after a reconnect.

use std::collections::{BTreeMap, HashMap};

use energybrain_config::{HeatPumpIr, TopicConfig};
use energybrain_core::guard::GuardStatus;
use energybrain_core::ids::DeviceId;
use energybrain_core::io::{Input, Output, Status};
use energybrain_core::mode::Mode;
use energybrain_core::units::{Celsius, Kw, Kwh};
use energybrain_han::HanError;
use jiff::Timestamp;
use jiff::tz::TimeZone;

/// A message to publish.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publish {
    /// Topic.
    pub topic: String,
    /// Payload (UTF-8 text for everything we send).
    pub payload: String,
    /// Whether the broker should retain it.
    pub retain: bool,
}

/// What an inbound message meant.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    /// Inputs for the engine.
    Inputs(Vec<Input>),
    /// Not for us (or deliberately ignored, like the Pulse's own JSON status).
    Ignored,
    /// For us, but malformed. Worth a warning.
    Invalid {
        /// The topic.
        topic: String,
        /// What was wrong.
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// What a device topic carries, by driver: `zwave_thermostat` (a floor) or `mqtt` (a
/// monitor).
enum Reading {
    Setpoint,
    FloorPower,
    FloorEnergy,
    MonitorPower,
    MonitorEnergy,
}

/// Translates between MQTT and the engine. Holds only the retained-topic cache.
#[derive(Debug, Clone)]
pub struct Translator {
    meter: String,
    prefix: String,
    tz: TimeZone,
    device_topics: HashMap<String, (DeviceId, Reading)>,
    setpoint_topics: HashMap<DeviceId, String>,
    heat_pumps: Vec<HeatPumpIr>,
    sheddable: Vec<DeviceId>,
    retained: BTreeMap<String, String>,
}

impl Translator {
    /// A translator for the configured topics. `tz` resolves the meter's local clock.
    pub fn new(topics: &TopicConfig, tz: TimeZone) -> Self {
        let mut device_topics = HashMap::new();
        let mut setpoint_topics = HashMap::new();
        for z in &topics.thermostats {
            device_topics.insert(z.setpoint.clone(), (z.device.clone(), Reading::Setpoint));
            for (t, v) in [
                (&z.power, Reading::FloorPower),
                (&z.energy, Reading::FloorEnergy),
            ] {
                device_topics.extend(t.clone().map(|t| (t, (z.device.clone(), v))));
            }
            setpoint_topics.insert(z.device.clone(), z.setpoint.clone());
        }
        for m in &topics.monitors {
            for (t, v) in [
                (&m.power, Reading::MonitorPower),
                (&m.energy, Reading::MonitorEnergy),
            ] {
                device_topics.extend(t.clone().map(|t| (t, (m.device.clone(), v))));
            }
        }
        Self {
            meter: topics.meter.clone(),
            prefix: topics.prefix.clone(),
            tz,
            device_topics,
            setpoint_topics,
            heat_pumps: topics.heat_pumps.clone(),
            sheddable: topics.sheddable.clone(),
            retained: BTreeMap::new(),
        }
    }

    /// Topic filters to subscribe to.
    pub fn subscriptions(&self) -> Vec<String> {
        let mut subs = vec![self.meter.clone()];
        let mut zone_topics: Vec<String> = self
            .device_topics
            .keys()
            .chain(self.heat_pumps.iter().map(|h| &h.received))
            .cloned()
            .collect();
        zone_topics.sort();
        subs.extend(zone_topics);
        let p = &self.prefix;
        subs.push(format!("{p}/mode/set"));
        subs.push(format!("{p}/active/set"));
        subs.push(format!("{p}/device/+/shed_allowed/set"));
        subs
    }

    /// Interprets one inbound message received at `now`.
    pub fn decode(&self, topic: &str, payload: &[u8], now: Timestamp) -> Decoded {
        let invalid = |reason: String| Decoded::Invalid {
            topic: topic.to_owned(),
            reason,
        };
        if topic == self.meter {
            return self.decode_meter(payload, now).unwrap_or_else(invalid);
        }
        if let Some(ir) = self.heat_pumps.iter().find(|h| h.received == topic) {
            return match crate::tasmota::decode(ir, payload) {
                Ok(Some(state)) => Decoded::Inputs(vec![Input::HeatPumpRemote {
                    device: ir.device.clone(),
                    at: now,
                    state,
                }]),
                Ok(None) => Decoded::Ignored,
                Err(reason) => invalid(reason),
            };
        }
        let text = String::from_utf8_lossy(payload);
        let text = text.trim();
        if let Some((device, kind)) = self.device_topics.get(topic) {
            let Some(v) = number(text) else {
                return invalid(format!("not a number: {text:?}"));
            };
            let device = device.clone();
            let input = match kind {
                Reading::Setpoint => Input::ThermostatSetpoint {
                    device,
                    at: now,
                    value: Celsius::new(v),
                },
                Reading::FloorPower => Input::FloorPower {
                    device,
                    at: now,
                    power: Kw::new(v / 1000.0),
                },
                Reading::FloorEnergy => Input::FloorEnergy {
                    device,
                    at: now,
                    total: Kwh::new(v),
                },
                Reading::MonitorPower => Input::MonitorPower {
                    device,
                    at: now,
                    power: Kw::new(v / 1000.0),
                },
                Reading::MonitorEnergy => Input::MonitorEnergy {
                    device,
                    at: now,
                    total: Kwh::new(v),
                },
            };
            return Decoded::Inputs(vec![input]);
        }
        let Some(rest) = topic
            .strip_prefix(self.prefix.as_str())
            .and_then(|r| r.strip_prefix('/'))
            .and_then(|r| r.strip_suffix("/set"))
        else {
            return Decoded::Ignored;
        };
        let control = match rest.split('/').collect::<Vec<_>>().as_slice() {
            ["mode"] => Mode::parse(text)
                .map(|mode| Input::SetMode { at: now, mode })
                .ok_or_else(|| format!("unknown mode {text:?}")),
            ["active"] => switch(text).map(|on| Input::SetMode {
                at: now,
                mode: if on { Mode::Active } else { Mode::Observe },
            }),
            ["device", id, "shed_allowed"] => {
                match self.sheddable.iter().find(|d| d.as_str() == *id) {
                    Some(device) => switch(text).map(|allowed| Input::SetShedAllowed {
                        device: device.clone(),
                        allowed,
                    }),
                    None => Err(format!("unknown device {id:?}")),
                }
            }
            _ => return Decoded::Ignored,
        };
        control.map_or_else(invalid, |input| Decoded::Inputs(vec![input]))
    }

    fn decode_meter(&self, payload: &[u8], now: Timestamp) -> Result<Decoded, String> {
        let reading = match energybrain_han::parse(payload) {
            Ok(r) => r,
            Err(HanError::NotHdlc) => return Ok(Decoded::Ignored),
            Err(e) => return Err(e.to_string()),
        };
        let mut inputs = vec![Input::MeterPower {
            at: now,
            power: reading.import_power,
        }];
        if let Some(reg) = reading.register {
            let at = reg.captured_at(&self.tz).map_err(|e| e.to_string())?;
            inputs.push(Input::MeterCumulative {
                at,
                total: reg.import,
            });
        }
        Ok(Decoded::Inputs(inputs))
    }

    /// What to publish for an engine output.
    pub fn encode(&mut self, output: &Output) -> Vec<Publish> {
        match output {
            Output::WriteSetpoint { device, value, .. } => self
                .setpoint_topics
                .get(device)
                .map(|t| Publish {
                    topic: format!("{t}/set"),
                    payload: value.value().to_string(),
                    retain: false,
                })
                .into_iter()
                .collect(),
            Output::WriteHeatPump {
                device, setpoint, ..
            } => self
                .heat_pumps
                .iter()
                .find(|h| &h.device == device)
                .map(|ir| crate::tasmota::encode(ir, *setpoint))
                .into_iter()
                .collect(),
            Output::PublishStatus(status) => self.status(status),
            // Charger writes go to Easee, not MQTT.
            Output::WouldWriteSetpoint { .. }
            | Output::WouldWriteHeatPump { .. }
            | Output::PersistHeatPumpBase { .. }
            | Output::WriteCharger { .. }
            | Output::WouldWriteCharger { .. }
            | Output::PersistChargerWrite { .. }
            | Output::PersistHour(_)
            | Output::PersistSetpointWrite { .. }
            | Output::PersistFloorBase { .. }
            | Output::PersistOverride { .. }
            | Output::PersistDeviceHour { .. }
            | Output::PersistFloorStats { .. }
            | Output::PersistMode(_)
            | Output::PersistShedAllowed { .. }
            | Output::PersistEvent(_) => Vec::new(),
        }
    }

    /// Everything retained, for republishing after a reconnect.
    pub fn retained(&self) -> Vec<Publish> {
        self.retained
            .iter()
            .map(|(topic, payload)| Publish {
                topic: topic.clone(),
                payload: payload.clone(),
                retain: true,
            })
            .collect()
    }

    fn status(&mut self, s: &Status) -> Vec<Publish> {
        let p = self.prefix.clone();
        let flag = |b: bool| if b { "1" } else { "0" }.to_owned();
        let guard_active = match s.guard {
            GuardStatus::Shedding | GuardStatus::LimitUnreachable => true,
            GuardStatus::Idle | GuardStatus::MeterStale | GuardStatus::Disabled => false,
        };
        let mut topics = vec![
            (format!("{p}/mode"), s.mode.as_str().to_owned()),
            (format!("{p}/active"), flag(s.mode == Mode::Active)),
            (format!("{p}/peakguard/active"), flag(guard_active)),
        ];
        let sheddable = s
            .devices
            .iter()
            .filter_map(|d| d.shed_state().map(|st| (&d.id, st)));
        for (id, st) in sheddable {
            topics.push((format!("{p}/device/{id}/shed"), flag(st.shed)));
            topics.push((format!("{p}/device/{id}/shed_allowed"), flag(st.allowed)));
        }
        // Serializing plain data structs to a String cannot fail.
        #[allow(clippy::expect_used)]
        let json = serde_json::to_string(s).expect("status serializes");
        topics.push((format!("{p}/status"), json));
        let mut out = Vec::new();
        for (topic, payload) in topics {
            if self.retained.get(&topic) == Some(&payload) {
                continue;
            }
            self.retained.insert(topic.clone(), payload.clone());
            out.push(Publish {
                topic,
                payload,
                retain: true,
            });
        }
        out
    }
}

fn number(text: &str) -> Option<f64> {
    text.parse::<f64>().ok().filter(|v| v.is_finite())
}

fn switch(text: &str) -> Result<bool, String> {
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Ok(true),
        "0" | "false" | "off" => Ok(false),
        _ => Err(format!("expected 1/0, true/false or on/off, got {text:?}")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_config::{MonitorTopics, ThermostatTopics};
    use energybrain_core::energy::{Freshness, HourEnergy, Quality};
    use energybrain_core::io::{Event, EventKind, FloorStatus, fixtures};
    use energybrain_core::peaks::{HourLimit, LimitBasis};
    use energybrain_core::tariff::{Tier, TierIndex};
    use energybrain_core::time::HourStart;
    use energybrain_core::units::Kr;

    use super::*;

    pub(crate) fn topics() -> TopicConfig {
        let zone = |id: &str, dev: &str| ThermostatTopics {
            device: DeviceId::new(id).unwrap(),
            setpoint: format!("zwave/{dev}/67/1/setpoint/1"),
            power: Some(format!("zwave/{dev}/50/1/value/66049")),
            energy: Some(format!("zwave/{dev}/50/1/value/65537")),
        };
        TopicConfig {
            meter: "tibber".to_owned(),
            prefix: "energybrain".to_owned(),
            thermostats: vec![
                zone("bathroom", "Bathroom/Floor_bathroom"),
                zone("hallway", "Hallway/Floor_hallway"),
                ThermostatTopics {
                    power: None,
                    energy: None,
                    ..zone("guest_1", "Guest/Floor_guest_1")
                },
            ],
            monitors: vec![
                MonitorTopics {
                    device: DeviceId::new("heat_pump").unwrap(),
                    power: Some("shellies/heat_pump/power".to_owned()),
                    energy: Some("shellies/heat_pump/energy".to_owned()),
                },
                MonitorTopics {
                    device: DeviceId::new("sauna").unwrap(),
                    power: None,
                    energy: Some("sauna/energy".to_owned()),
                },
            ],
            heat_pumps: vec![crate::tasmota::tests::ir()],
            sheddable: vec![
                DeviceId::new("bathroom").unwrap(),
                DeviceId::new("hallway").unwrap(),
                DeviceId::new("car").unwrap(),
            ],
        }
    }

    pub(crate) fn translator() -> Translator {
        Translator::new(&topics(), TimeZone::get("Europe/Oslo").unwrap())
    }

    fn ts(s: &str) -> Timestamp {
        s.parse().unwrap()
    }

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!(
            "{}/../../tests/fixtures/han/{name}.hex",
            env!("CARGO_MANIFEST_DIR")
        );
        let hex = std::fs::read_to_string(path).unwrap();
        let hex = hex.trim();
        (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect()
    }

    const NOW: &str = "2026-11-15T21:00:10Z";

    fn decode(topic: &str, payload: &[u8]) -> Decoded {
        translator().decode(topic, payload, ts(NOW))
    }

    fn bathroom() -> DeviceId {
        DeviceId::new("bathroom").unwrap()
    }

    #[test]
    fn subscribes_to_meter_zones_and_controls() {
        let subs = translator().subscriptions();
        assert_eq!(subs[0], "tibber");
        assert!(subs.contains(&"zwave/Bathroom/Floor_bathroom/67/1/setpoint/1".to_owned()));
        assert!(subs.contains(&"zwave/Hallway/Floor_hallway/50/1/value/65537".to_owned()));
        assert_eq!(
            &subs[subs.len() - 3..],
            [
                "energybrain/mode/set",
                "energybrain/active/set",
                "energybrain/device/+/shed_allowed/set"
            ]
        );
    }

    #[test]
    fn han_frames_become_power_and_register_inputs() {
        assert_eq!(
            decode("tibber", &fixture("kaifa_ma304h3e_list1")),
            Decoded::Inputs(vec![Input::MeterPower {
                at: ts(NOW),
                power: Kw::new(6.371),
            }])
        );
        assert_eq!(
            decode("tibber", &fixture("kaifa_ma304h3e_list3")),
            Decoded::Inputs(vec![
                Input::MeterPower {
                    at: ts(NOW),
                    power: Kw::new(5.616),
                },
                Input::MeterCumulative {
                    at: ts("2026-11-15T21:00:00Z"),
                    total: Kwh::new(263_743.035),
                },
            ])
        );
        assert_eq!(decode("tibber", br#"{"status":{}}"#), Decoded::Ignored);
        let mut corrupt = fixture("kaifa_ma304h3e_list1");
        corrupt[20] ^= 0xff;
        assert_eq!(
            decode("tibber", &corrupt),
            Decoded::Invalid {
                topic: "tibber".to_owned(),
                reason: "frame checksum mismatch".to_owned(),
            }
        );
    }

    #[test]
    fn register_with_an_unresolvable_clock_is_invalid() {
        // Fixed UTC-2 zone: the meter's year-9999 clock cannot become an instant.
        let mut t = Translator::new(
            &topics(),
            TimeZone::fixed(jiff::tz::Offset::from_hours(-2).unwrap()),
        );
        t.meter = "m".to_owned();
        let mut f = fixture("kaifa_ma304h3e_list3");
        // Patch the list-3 clock's year to 9999 and the month/day to 12-31 23:59.
        let at = f
            .windows(4)
            .rposition(|w| w == [0x09, 0x0c, 0x07, 0xea])
            .unwrap();
        f[at + 2..at + 10].copy_from_slice(&[0x27, 0x0f, 12, 31, 4, 23, 59, 59]);
        let n = f.len();
        let fcs = crc(&f[1..n - 3]).to_le_bytes();
        f[n - 3] = fcs[0];
        f[n - 2] = fcs[1];
        assert!(
            matches!(t.decode("m", &f, ts(NOW)), Decoded::Invalid { reason, .. } if reason.starts_with("bad date-time"))
        );
    }

    fn crc(data: &[u8]) -> u16 {
        let mut c: u16 = 0xffff;
        for &b in data {
            c ^= u16::from(b);
            for _ in 0..8 {
                c = if c & 1 == 1 {
                    (c >> 1) ^ 0x8408
                } else {
                    c >> 1
                };
            }
        }
        !c
    }

    #[test]
    fn thermostat_values_are_plain_numbers() {
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/67/1/setpoint/1", b"26.5"),
            Decoded::Inputs(vec![Input::ThermostatSetpoint {
                device: bathroom(),
                at: ts(NOW),
                value: Celsius::new(26.5),
            }])
        );
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/50/1/value/66049", b" 1500\n"),
            Decoded::Inputs(vec![Input::FloorPower {
                device: bathroom(),
                at: ts(NOW),
                power: Kw::new(1.5),
            }])
        );
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/50/1/value/65537", b"9558.2"),
            Decoded::Inputs(vec![Input::FloorEnergy {
                device: bathroom(),
                at: ts(NOW),
                total: Kwh::new(9558.2),
            }])
        );
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/67/1/setpoint/1", b"NaN"),
            Decoded::Invalid {
                topic: "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1".to_owned(),
                reason: "not a number: \"NaN\"".to_owned(),
            }
        );
        assert_eq!(
            decode("zwave/Living/Ceiling_light/50/0/value/66050", b"1"),
            Decoded::Ignored
        );
    }

    #[test]
    fn monitor_values_are_plain_watts_and_kwh() {
        let heat_pump = || DeviceId::new("heat_pump").unwrap();
        assert_eq!(
            decode("shellies/heat_pump/power", b"850"),
            Decoded::Inputs(vec![Input::MonitorPower {
                device: heat_pump(),
                at: ts(NOW),
                power: Kw::new(0.85),
            }])
        );
        assert_eq!(
            decode("shellies/heat_pump/energy", b"1234.5"),
            Decoded::Inputs(vec![Input::MonitorEnergy {
                device: heat_pump(),
                at: ts(NOW),
                total: Kwh::new(1234.5),
            }])
        );
        assert!(
            translator()
                .subscriptions()
                .contains(&"sauna/energy".to_owned())
        );
        // Monitors have no HomeKit switch.
        assert!(matches!(
            decode("energybrain/device/heat_pump/shed_allowed/set", b"1"),
            Decoded::Invalid { .. }
        ));
    }

    #[test]
    fn easy_mqtt_controls() {
        let mode = |m| {
            Decoded::Inputs(vec![Input::SetMode {
                at: ts(NOW),
                mode: m,
            }])
        };
        assert_eq!(
            decode("energybrain/mode/set", b"active"),
            mode(Mode::Active)
        );
        assert_eq!(decode("energybrain/mode/set", b"OFF"), mode(Mode::Off));
        assert_eq!(decode("energybrain/active/set", b"1"), mode(Mode::Active));
        assert_eq!(
            decode("energybrain/active/set", b"false"),
            mode(Mode::Observe)
        );
        assert_eq!(
            decode("energybrain/device/bathroom/shed_allowed/set", b"off"),
            Decoded::Inputs(vec![Input::SetShedAllowed {
                device: bathroom(),
                allowed: false,
            }])
        );
        assert_eq!(
            decode("energybrain/device/hallway/shed_allowed/set", b"ON"),
            Decoded::Inputs(vec![Input::SetShedAllowed {
                device: DeviceId::new("hallway").unwrap(),
                allowed: true,
            }])
        );
        let invalid = |topic: &str, reason: &str| Decoded::Invalid {
            topic: topic.to_owned(),
            reason: reason.to_owned(),
        };
        assert_eq!(
            decode("energybrain/mode/set", b"turbo"),
            invalid("energybrain/mode/set", "unknown mode \"turbo\"")
        );
        assert_eq!(
            decode("energybrain/active/set", b"maybe"),
            invalid(
                "energybrain/active/set",
                "expected 1/0, true/false or on/off, got \"maybe\""
            )
        );
        assert_eq!(
            decode("energybrain/device/sauna/shed_allowed/set", b"1"),
            invalid(
                "energybrain/device/sauna/shed_allowed/set",
                "unknown device \"sauna\""
            )
        );
        for ignored in [
            "energybrain/mode",
            "energybrain/other/set",
            "energybrainx/mode/set",
            "other/mode/set",
        ] {
            assert_eq!(decode(ignored, b"active"), Decoded::Ignored, "{ignored}");
        }
    }

    pub(crate) fn status(mode: Mode, guard: GuardStatus, shed: bool) -> Status {
        let hour = HourStart::containing(ts(NOW));
        Status {
            at: ts(NOW),
            mode,
            guard,
            hour,
            used: Kwh::ZERO,
            projected: None,
            power: None,
            freshness: Freshness::NoData,
            meter_last_seen: None,
            limit: HourLimit {
                allowed: Kwh::new(5.0),
                effective: Kwh::new(4.7),
                basis: LimitBasis::TierBound,
            },
            top_days: vec![],
            top_average: Kw::ZERO,
            tier: Tier {
                index: TierIndex(0),
                from: Kw::ZERO,
                to: Some(Kw::new(2.0)),
                price: Kr::new(131.0),
            },
            devices: vec![fixtures::floor(
                "bathroom",
                FloorStatus {
                    shed,
                    ..fixtures::floor_status()
                },
            )],
        }
    }

    fn topics_of(p: &[Publish]) -> Vec<(&str, &str)> {
        p.iter()
            .filter(|p| !p.topic.ends_with("/status"))
            .map(|p| (p.topic.as_str(), p.payload.as_str()))
            .collect()
    }

    #[test]
    fn setpoint_writes_go_to_the_set_topic() {
        let mut t = translator();
        let write = |device: DeviceId, v: f64| Output::WriteSetpoint {
            device,
            value: Celsius::new(v),
            reasons: vec![],
        };
        assert_eq!(
            t.encode(&write(bathroom(), 22.5)),
            [Publish {
                topic: "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set".to_owned(),
                payload: "22.5".to_owned(),
                retain: false,
            }]
        );
        assert_eq!(t.encode(&write(bathroom(), 18.0))[0].payload, "18");
        assert_eq!(
            t.encode(&write(DeviceId::new("ghost").unwrap(), 18.0)),
            Vec::<Publish>::new()
        );
    }

    #[test]
    fn a_heat_pump_is_commanded_and_its_remote_read_through_the_blaster() {
        let mut t = translator();
        let heat_pump = DeviceId::new("heat_pump").unwrap();
        assert!(
            t.subscriptions()
                .contains(&"tele/varmepumpe/RESULT".to_owned())
        );
        let write = |device: DeviceId| Output::WriteHeatPump {
            device,
            setpoint: Celsius::new(20.0),
            reasons: vec![],
        };
        let sent = t.encode(&write(heat_pump.clone()));
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].topic, "cmnd/varmepumpe/IRhvac");
        assert!(
            sent[0].payload.contains(r#""Temp":20"#),
            "{}",
            sent[0].payload
        );
        assert_eq!(t.encode(&write(bathroom())), Vec::<Publish>::new());
        let received = |payload: &str| decode("tele/varmepumpe/RESULT", payload.as_bytes());
        assert_eq!(
            received(
                r#"{"IrReceived":{"IRHVAC":{"Vendor":"MITSUBISHI_AC","Power":"On","Mode":"Heat","Temp":23}}}"#
            ),
            Decoded::Inputs(vec![Input::HeatPumpRemote {
                device: heat_pump,
                at: ts(NOW),
                state: energybrain_core::heat_pump::HeatPumpState::Heating(Celsius::new(23.0)),
            }])
        );
        assert_eq!(received(r#"{"IRSend":"Done"}"#), Decoded::Ignored);
        assert!(matches!(
            received("Done"),
            Decoded::Invalid { topic, reason }
                if topic == "tele/varmepumpe/RESULT" && reason.starts_with("not JSON")
        ));
    }

    #[test]
    fn status_becomes_retained_homekit_topics_published_on_change() {
        let mut t = translator();
        let first = t.encode(&Output::PublishStatus(Box::new(status(
            Mode::Active,
            GuardStatus::Shedding,
            true,
        ))));
        assert!(first.iter().all(|p| p.retain));
        assert_eq!(
            topics_of(&first),
            [
                ("energybrain/mode", "active"),
                ("energybrain/active", "1"),
                ("energybrain/peakguard/active", "1"),
                ("energybrain/device/bathroom/shed", "1"),
                ("energybrain/device/bathroom/shed_allowed", "1"),
            ]
        );
        let json = &first.last().unwrap();
        assert_eq!(json.topic, "energybrain/status");
        assert!(
            json.payload
                .starts_with(r#"{"at":"2026-11-15T21:00:10Z","mode":"active""#)
        );
        // Same status again: nothing new.
        let again = t.encode(&Output::PublishStatus(Box::new(status(
            Mode::Active,
            GuardStatus::Shedding,
            true,
        ))));
        assert_eq!(again, Vec::<Publish>::new());
        // Changes only.
        let changed = t.encode(&Output::PublishStatus(Box::new(status(
            Mode::Observe,
            GuardStatus::Idle,
            false,
        ))));
        assert_eq!(
            topics_of(&changed),
            [
                ("energybrain/mode", "observe"),
                ("energybrain/active", "0"),
                ("energybrain/peakguard/active", "0"),
                ("energybrain/device/bathroom/shed", "0"),
            ]
        );
        // After a reconnect everything retained is sent again.
        let all = t.retained();
        assert_eq!(all.len(), 6);
        assert!(
            all.iter()
                .any(|p| p.topic == "energybrain/mode" && p.payload == "observe")
        );
    }

    #[test]
    fn guard_states_map_to_the_contact_sensor() {
        let active = |g| {
            let mut t = translator();
            let out = t.encode(&Output::PublishStatus(Box::new(status(
                Mode::Observe,
                g,
                false,
            ))));
            out.iter()
                .find(|p| p.topic == "energybrain/peakguard/active")
                .unwrap()
                .payload
                .clone()
        };
        assert_eq!(active(GuardStatus::LimitUnreachable), "1");
        assert_eq!(active(GuardStatus::MeterStale), "0");
        assert_eq!(active(GuardStatus::Disabled), "0");
    }

    #[test]
    fn persistence_outputs_publish_nothing() {
        let mut t = translator();
        let hour = HourStart::containing(ts(NOW));
        let outputs = [
            Output::WouldWriteSetpoint {
                device: bathroom(),
                value: Celsius::new(1.0),
                reasons: vec![],
            },
            Output::PersistHour(HourEnergy {
                hour,
                kwh: Kwh::ZERO,
                quality: Quality::Measured,
            }),
            Output::PersistSetpointWrite {
                device: bathroom(),
                value: Celsius::new(1.0),
                at: ts(NOW),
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
            Output::PersistShedAllowed {
                device: bathroom(),
                allowed: true,
            },
            Output::PersistEvent(Event {
                at: ts(NOW),
                mode: Mode::Off,
                kind: EventKind::OverrideExpired { device: bathroom() },
            }),
        ];
        for o in &outputs {
            assert!(t.encode(o).is_empty(), "{o:?}");
        }
    }

    #[test]
    fn a_charger_has_the_same_device_topics() {
        use energybrain_core::charger::{ChargerStatus, ChargerTarget};
        use energybrain_core::units::Ampere;
        let mut t = translator();
        assert_eq!(
            t.decode("energybrain/device/car/shed_allowed/set", b"0", ts(NOW)),
            Decoded::Inputs(vec![Input::SetShedAllowed {
                device: DeviceId::new("car").unwrap(),
                allowed: false
            }])
        );
        assert!(matches!(
            t.decode("energybrain/device/car/shed_allowed/set", b"maybe", ts(NOW)),
            Decoded::Invalid { .. }
        ));
        let mut st = status(Mode::Active, GuardStatus::Shedding, false);
        st.devices.push(fixtures::charger(
            "car",
            ChargerStatus {
                freshness: Freshness::Fresh,
                available: true,
                reading: None,
                limit: Some(ChargerTarget::Limit(Ampere::new(8.0))),
                shed_allowed: true,
                override_until: None,
            },
        ));
        st.devices.push(fixtures::monitor("heat_pump", Some(0.9)));
        let published = t.encode(&Output::PublishStatus(Box::new(st)));
        assert!(
            !published.iter().any(|p| p.topic.contains("heat_pump")),
            "a monitor is never shed"
        );
        let car: Vec<_> = topics_of(&published)
            .into_iter()
            .filter(|(topic, _)| topic.contains("/car/"))
            .collect();
        assert_eq!(
            car,
            [
                ("energybrain/device/car/shed", "1"),
                ("energybrain/device/car/shed_allowed", "1")
            ]
        );
    }
}
