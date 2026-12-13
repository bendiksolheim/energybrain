//! Pure translation between MQTT messages and engine inputs/outputs.
//!
//! Inbound: HAN frames on the meter topic, the mapped properties of every kind (a topic may
//! carry several), chargers' availability topics, and our own Easy MQTT control topics
//! (`<prefix>/…/set`). Outbound: floor setpoints, heat pump commands and charger limits to
//! their properties' `set` topics, and retained
//! status topics for HomeKit: every sheddable device has `<prefix>/device/<id>/shed` and
//! `<prefix>/device/<id>/shed_allowed` (+ `/set`), whatever its kind (a charger is "shed"
//! while limited). Retained topics are only re-published when their payload changes, and all
//! of them again after a reconnect.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use energybrain_config::{Availability, ChargerRead, Read, Reading, Set, TopicConfig};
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

/// What an inbound message meant. Both empty: not for us, or deliberately ignored (like the
/// Pulse's own JSON status).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Decoded {
    /// Inputs for the engine.
    pub inputs: Vec<Input>,
    /// What was for us but malformed, each worth a warning. A topic that carries several
    /// properties can give some inputs and some of these.
    pub invalid: Vec<String>,
}

impl Decoded {
    /// Nothing for us.
    pub fn ignored() -> Self {
        Self::default()
    }

    /// Only inputs.
    pub fn inputs(inputs: Vec<Input>) -> Self {
        Self {
            inputs,
            invalid: Vec::new(),
        }
    }

    /// Only one problem.
    pub fn invalid(reason: impl Into<String>) -> Self {
        Self {
            inputs: Vec::new(),
            invalid: vec![reason.into()],
        }
    }
}

/// Translates between MQTT and the engine. Holds only the retained-topic cache.
#[derive(Debug, Clone)]
pub struct Translator {
    meter: String,
    prefix: String,
    tz: TimeZone,
    device_topics: HashMap<String, Vec<Read>>,
    setpoint_topics: HashMap<DeviceId, Set>,
    commands: HashMap<DeviceId, Set>,
    charger_topics: HashMap<String, Vec<(DeviceId, ChargerRead)>>,
    availability_topics: HashMap<String, Vec<(DeviceId, Availability)>>,
    limits: HashMap<DeviceId, Set>,
    sheddable: Vec<DeviceId>,
    retained: BTreeMap<String, String>,
}

impl Translator {
    /// A translator for the configured topics. `tz` resolves the meter's local clock.
    pub fn new(topics: &TopicConfig, tz: TimeZone) -> Self {
        let mut device_topics: HashMap<String, Vec<Read>> = HashMap::new();
        for r in &topics.reads {
            device_topics
                .entry(r.get.topic.clone())
                .or_default()
                .push(r.clone());
        }
        let mut charger_topics: HashMap<String, Vec<(DeviceId, ChargerRead)>> = HashMap::new();
        let mut availability_topics: HashMap<String, Vec<(DeviceId, Availability)>> =
            HashMap::new();
        for c in &topics.chargers {
            charger_topics
                .entry(c.reading.topic.clone())
                .or_default()
                .push((c.device.clone(), c.reading.clone()));
        }
        let availability = topics
            .chargers
            .iter()
            .filter_map(|c| c.availability.as_ref().map(|a| (&c.device, a)));
        for (device, a) in availability {
            availability_topics
                .entry(a.topic.clone())
                .or_default()
                .push((device.clone(), a.clone()));
        }
        Self {
            meter: topics.meter.clone(),
            prefix: topics.prefix.clone(),
            tz,
            device_topics,
            setpoint_topics: topics.setpoints.iter().cloned().collect(),
            commands: topics.commands.iter().cloned().collect(),
            charger_topics,
            availability_topics,
            limits: topics
                .chargers
                .iter()
                .map(|c| (c.device.clone(), c.limit.clone()))
                .collect(),
            sheddable: topics.sheddable.clone(),
            retained: BTreeMap::new(),
        }
    }

    /// Topic filters to subscribe to.
    pub fn subscriptions(&self) -> Vec<String> {
        let mut subs = vec![self.meter.clone()];
        let devices: BTreeSet<&String> = self
            .device_topics
            .keys()
            .chain(self.charger_topics.keys())
            .chain(self.availability_topics.keys())
            .collect();
        subs.extend(devices.into_iter().cloned());
        let p = &self.prefix;
        subs.push(format!("{p}/mode/set"));
        subs.push(format!("{p}/active/set"));
        subs.push(format!("{p}/device/+/shed_allowed/set"));
        subs
    }

    /// Interprets one inbound message received at `now`.
    pub fn decode(&self, topic: &str, payload: &[u8], now: Timestamp) -> Decoded {
        if topic == self.meter {
            return self
                .decode_meter(payload, now)
                .unwrap_or_else(Decoded::invalid);
        }
        let reads = self.device_topics.get(topic);
        let chargers = self.charger_topics.get(topic);
        let availability = self.availability_topics.get(topic);
        if reads.is_some() || chargers.is_some() || availability.is_some() {
            let mut decoded = Decoded::ignored();
            for r in reads.into_iter().flatten() {
                match input(r, payload, now) {
                    Ok(i) => decoded.inputs.extend(i),
                    Err(reason) => decoded.invalid.push(format!(
                        "{}.{}: {reason}",
                        r.device,
                        r.reading.property()
                    )),
                }
            }
            for (device, read) in chargers.into_iter().flatten() {
                match crate::mapping::charger(read, payload, now) {
                    Ok(reading) => decoded.inputs.extend(reading.map(|reading| Input::Charger {
                        device: device.clone(),
                        reading,
                    })),
                    Err(reason) => decoded.invalid.push(format!("{device}.{reason}")),
                }
            }
            let text = String::from_utf8_lossy(payload);
            for (device, a) in availability.into_iter().flatten() {
                let online = if text == a.online.as_str() {
                    true
                } else if text == a.offline.as_str() {
                    false
                } else {
                    decoded.invalid.push(format!(
                        "{device}.availability: expected {:?} or {:?}, got {text:?}",
                        a.online, a.offline
                    ));
                    continue;
                };
                decoded.inputs.push(Input::ChargerAvailability {
                    device: device.clone(),
                    online,
                });
            }
            return decoded;
        }
        let text = String::from_utf8_lossy(payload);
        let text = text.trim();
        let Some(rest) = topic
            .strip_prefix(self.prefix.as_str())
            .and_then(|r| r.strip_prefix('/'))
            .and_then(|r| r.strip_suffix("/set"))
        else {
            return Decoded::ignored();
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
            _ => return Decoded::ignored(),
        };
        control.map_or_else(Decoded::invalid, |input| Decoded::inputs(vec![input]))
    }

    fn decode_meter(&self, payload: &[u8], now: Timestamp) -> Result<Decoded, String> {
        let reading = match energybrain_han::parse(payload) {
            Ok(r) => r,
            Err(HanError::NotHdlc) => return Ok(Decoded::ignored()),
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
        Ok(Decoded::inputs(inputs))
    }

    /// What to publish for an engine output.
    pub fn encode(&mut self, output: &Output) -> Vec<Publish> {
        match output {
            Output::WriteSetpoint { device, value, .. } => {
                write(self.setpoint_topics.get(device), *value)
            }
            Output::WriteHeatPump {
                device, setpoint, ..
            } => write(self.commands.get(device), *setpoint),
            // A charger on the Easee driver has no limit topic: the app sends its writes.
            Output::WriteCharger { device, write, .. } => self
                .limits
                .get(device)
                .map(|set| Publish {
                    topic: set.topic.clone(),
                    payload: crate::mapping::limit(set, write),
                    retain: false,
                })
                .into_iter()
                .collect(),
            Output::PublishStatus(status) => self.status(status),
            Output::WouldWriteSetpoint { .. }
            | Output::WouldWriteHeatPump { .. }
            | Output::PersistHeatPumpBase { .. }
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

/// A write of `value` through `set`, if the device has one: never retained.
fn write(set: Option<&Set>, value: Celsius) -> Vec<Publish> {
    set.map(|set| Publish {
        topic: set.topic.clone(),
        payload: crate::mapping::write(set, value.value()),
        retain: false,
    })
    .into_iter()
    .collect()
}

/// The input a mapped reading gives from `payload`; `None` when the payload fails its `match`.
fn input(r: &Read, payload: &[u8], at: Timestamp) -> Result<Option<Input>, String> {
    let device = r.device.clone();
    let number = || crate::mapping::read(&r.get, payload);
    Ok(match r.reading {
        Reading::FloorSetpoint => number()?.map(|v| Input::ThermostatSetpoint {
            device,
            at,
            value: Celsius::new(v),
        }),
        Reading::FloorPower => number()?.map(|v| Input::FloorPower {
            device,
            at,
            power: Kw::new(v),
        }),
        Reading::FloorEnergy => number()?.map(|v| Input::FloorEnergy {
            device,
            at,
            total: Kwh::new(v),
        }),
        Reading::MonitorPower => number()?.map(|v| Input::MonitorPower {
            device,
            at,
            power: Kw::new(v),
        }),
        Reading::MonitorEnergy => number()?.map(|v| Input::MonitorEnergy {
            device,
            at,
            total: Kwh::new(v),
        }),
        Reading::HeatPumpRemote => crate::mapping::remote(r, payload)?
            .map(|state| Input::HeatPumpRemote { device, at, state }),
    })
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
    use energybrain_config::{Get, JsonPath, Unit};
    use energybrain_core::energy::{Freshness, HourEnergy, Quality};
    use energybrain_core::io::{Event, EventKind, FloorStatus, fixtures};
    use energybrain_core::peaks::{HourLimit, LimitBasis};
    use energybrain_core::tariff::{Tier, TierIndex};
    use energybrain_core::time::HourStart;
    use energybrain_core::units::Kr;

    use super::*;

    fn read(id: &str, reading: Reading, topic: &str, json: Option<&str>, unit: Unit) -> Read {
        Read {
            device: DeviceId::new(id).unwrap(),
            reading,
            get: Get {
                topic: topic.to_owned(),
                json: json.map(|p| JsonPath::parse(p).unwrap()),
                unit,
                matches: Vec::new(),
            },
            heating: Vec::new(),
        }
    }

    /// Z-Wave floors (bathroom, hallway), a Zigbee-style floor that speaks JSON (`guest_1`), and
    /// monitors: one with a topic per property, one (sauna) with both in one JSON message.
    fn reads() -> Vec<Read> {
        let zwave = |id: &str, dev: &str| {
            [
                read(
                    id,
                    Reading::FloorSetpoint,
                    &format!("zwave/{dev}/67/1/setpoint/1"),
                    None,
                    Unit::Celsius,
                ),
                read(
                    id,
                    Reading::FloorPower,
                    &format!("zwave/{dev}/50/1/value/66049"),
                    None,
                    Unit::W,
                ),
                read(
                    id,
                    Reading::FloorEnergy,
                    &format!("zwave/{dev}/50/1/value/65537"),
                    None,
                    Unit::Kwh,
                ),
            ]
        };
        let mut reads = Vec::new();
        reads.extend(zwave("bathroom", "Bathroom/Floor_bathroom"));
        reads.extend(zwave("hallway", "Hallway/Floor_hallway"));
        reads.extend([
            read(
                "guest_1",
                Reading::FloorSetpoint,
                "zigbee2mqtt/guest_1",
                Some("current_heating_setpoint"),
                Unit::Celsius,
            ),
            read(
                "heat_pump",
                Reading::MonitorPower,
                "shellies/heat_pump/power",
                None,
                Unit::W,
            ),
            read(
                "heat_pump",
                Reading::MonitorEnergy,
                "shellies/heat_pump/energy",
                None,
                Unit::Kwh,
            ),
            read(
                "sauna",
                Reading::MonitorPower,
                "tele/sauna/SENSOR",
                Some("ENERGY.Power"),
                Unit::W,
            ),
            read(
                "sauna",
                Reading::MonitorEnergy,
                "tele/sauna/SENSOR",
                Some("ENERGY.Total"),
                Unit::Kwh,
            ),
        ]);
        reads
    }

    pub(crate) fn topics() -> TopicConfig {
        let set = |id: &str, topic: &str, template: Option<&str>| {
            (
                DeviceId::new(id).unwrap(),
                Set {
                    topic: topic.to_owned(),
                    template: template.map(str::to_owned),
                },
            )
        };
        TopicConfig {
            meter: "tibber".to_owned(),
            prefix: "energybrain".to_owned(),
            reads: {
                let mut reads = reads();
                reads.push(crate::mapping::tests::example_heat_pump().0);
                reads
            },
            setpoints: vec![
                set(
                    "bathroom",
                    "zwave/Bathroom/Floor_bathroom/67/1/setpoint/1/set",
                    None,
                ),
                set(
                    "hallway",
                    "zwave/Hallway/Floor_hallway/67/1/setpoint/1/set",
                    None,
                ),
                set(
                    "guest_1",
                    "zigbee2mqtt/guest_1/set",
                    Some(r#"{"current_heating_setpoint":{value}}"#),
                ),
            ],
            commands: vec![(
                DeviceId::new("heat_pump").unwrap(),
                crate::mapping::tests::example_heat_pump().1,
            )],
            chargers: vec![crate::mapping::tests::example_charger()],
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
            Decoded::inputs(vec![Input::MeterPower {
                at: ts(NOW),
                power: Kw::new(6.371),
            }])
        );
        assert_eq!(
            decode("tibber", &fixture("kaifa_ma304h3e_list3")),
            Decoded::inputs(vec![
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
        assert_eq!(decode("tibber", br#"{"status":{}}"#), Decoded::ignored());
        let mut corrupt = fixture("kaifa_ma304h3e_list1");
        corrupt[20] ^= 0xff;
        assert_eq!(
            decode("tibber", &corrupt),
            Decoded::invalid("frame checksum mismatch")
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
        assert!(t.decode("m", &f, ts(NOW)).invalid[0].starts_with("bad date-time"));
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
            Decoded::inputs(vec![Input::ThermostatSetpoint {
                device: bathroom(),
                at: ts(NOW),
                value: Celsius::new(26.5),
            }])
        );
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/50/1/value/66049", b" 1500\n"),
            Decoded::inputs(vec![Input::FloorPower {
                device: bathroom(),
                at: ts(NOW),
                power: Kw::new(1.5),
            }])
        );
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/50/1/value/65537", b"9558.2"),
            Decoded::inputs(vec![Input::FloorEnergy {
                device: bathroom(),
                at: ts(NOW),
                total: Kwh::new(9558.2),
            }])
        );
        assert_eq!(
            decode("zwave/Bathroom/Floor_bathroom/67/1/setpoint/1", b"NaN"),
            Decoded::invalid("bathroom.setpoint: not a number: \"NaN\"")
        );
        assert_eq!(
            decode("zwave/Living/Ceiling_light/50/0/value/66050", b"1"),
            Decoded::ignored()
        );
    }

    #[test]
    fn monitor_values_are_plain_watts_and_kwh() {
        let heat_pump = || DeviceId::new("heat_pump").unwrap();
        assert_eq!(
            decode("shellies/heat_pump/power", b"850"),
            Decoded::inputs(vec![Input::MonitorPower {
                device: heat_pump(),
                at: ts(NOW),
                power: Kw::new(0.85),
            }])
        );
        assert_eq!(
            decode("shellies/heat_pump/energy", b"1234.5"),
            Decoded::inputs(vec![Input::MonitorEnergy {
                device: heat_pump(),
                at: ts(NOW),
                total: Kwh::new(1234.5),
            }])
        );
        // Monitors have no HomeKit switch.
        assert_eq!(
            decode("energybrain/device/heat_pump/shed_allowed/set", b"1"),
            Decoded::invalid("unknown device \"heat_pump\"")
        );
    }

    #[test]
    fn one_json_topic_can_carry_several_properties() {
        let sauna = || DeviceId::new("sauna").unwrap();
        let subs = translator().subscriptions();
        assert_eq!(
            subs.iter().filter(|s| *s == "tele/sauna/SENSOR").count(),
            1,
            "subscribed once"
        );
        let sensor = |energy: &str| {
            format!(r#"{{"Time":"2026-12-13T10:00:00","ENERGY":{{{energy}"Power":2400}}}}"#)
        };
        let power = Input::MonitorPower {
            device: sauna(),
            at: ts(NOW),
            power: Kw::new(2.4),
        };
        assert_eq!(
            decode("tele/sauna/SENSOR", sensor(r#""Total":12.5,"#).as_bytes()),
            Decoded::inputs(vec![
                power.clone(),
                Input::MonitorEnergy {
                    device: sauna(),
                    at: ts(NOW),
                    total: Kwh::new(12.5),
                },
            ])
        );
        // A property that can't be read doesn't stop the others.
        assert_eq!(
            decode("tele/sauna/SENSOR", sensor("").as_bytes()),
            Decoded {
                inputs: vec![power],
                invalid: vec!["sauna.energy: nothing at \"ENERGY.Total\"".to_owned()],
            }
        );
        let garbage = decode("tele/sauna/SENSOR", b"{");
        assert_eq!(garbage.inputs, []);
        assert_eq!(garbage.invalid.len(), 2);
        assert!(garbage.invalid[0].starts_with("sauna.power: not JSON"));
    }

    #[test]
    fn a_setpoint_can_be_read_from_json() {
        assert_eq!(
            decode(
                "zigbee2mqtt/guest_1",
                br#"{"current_heating_setpoint":21.5,"local_temperature":20.1}"#
            ),
            Decoded::inputs(vec![Input::ThermostatSetpoint {
                device: DeviceId::new("guest_1").unwrap(),
                at: ts(NOW),
                value: Celsius::new(21.5),
            }])
        );
    }

    #[test]
    fn easy_mqtt_controls() {
        let mode = |m| {
            Decoded::inputs(vec![Input::SetMode {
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
            Decoded::inputs(vec![Input::SetShedAllowed {
                device: bathroom(),
                allowed: false,
            }])
        );
        assert_eq!(
            decode("energybrain/device/hallway/shed_allowed/set", b"ON"),
            Decoded::inputs(vec![Input::SetShedAllowed {
                device: DeviceId::new("hallway").unwrap(),
                allowed: true,
            }])
        );
        let invalid = |_topic: &str, reason: &str| Decoded::invalid(reason);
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
            assert_eq!(decode(ignored, b"active"), Decoded::ignored(), "{ignored}");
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
            t.encode(&write(DeviceId::new("guest_1").unwrap(), 17.5)),
            [Publish {
                topic: "zigbee2mqtt/guest_1/set".to_owned(),
                payload: r#"{"current_heating_setpoint":17.5}"#.to_owned(),
                retain: false,
            }]
        );
        assert_eq!(
            t.encode(&write(DeviceId::new("ghost").unwrap(), 18.0)),
            Vec::<Publish>::new()
        );
    }

    #[test]
    fn a_heat_pump_is_commanded_and_its_remote_read_through_its_properties() {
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
        assert!(!sent[0].retain);
        assert!(
            sent[0].payload.contains(r#""Temp":20,"#),
            "{}",
            sent[0].payload
        );
        assert_eq!(t.encode(&write(bathroom())), Vec::<Publish>::new());
        let received = |payload: &str| decode("tele/varmepumpe/RESULT", payload.as_bytes());
        assert_eq!(
            received(
                r#"{"IrReceived":{"IRHVAC":{"Vendor":"MITSUBISHI_AC","Celsius":"On","Power":"On","Mode":"Heat","Temp":23}}}"#
            ),
            Decoded::inputs(vec![Input::HeatPumpRemote {
                device: heat_pump.clone(),
                at: ts(NOW),
                state: energybrain_core::heat_pump::HeatPumpState::Heating(Celsius::new(23.0)),
            }])
        );
        assert_eq!(
            received(
                r#"{"IrReceived":{"IRHVAC":{"Vendor":"MITSUBISHI_AC","Celsius":"On","Power":"Off"}}}"#
            ),
            Decoded::inputs(vec![Input::HeatPumpRemote {
                device: heat_pump,
                at: ts(NOW),
                state: energybrain_core::heat_pump::HeatPumpState::NotHeating,
            }])
        );
        assert_eq!(received(r#"{"IRSend":"Done"}"#), Decoded::ignored());
        assert_eq!(
            received("Done").invalid[0],
            "heat_pump.remote: not JSON: expected value at line 1 column 1"
        );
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
            Decoded::inputs(vec![Input::SetShedAllowed {
                device: DeviceId::new("car").unwrap(),
                allowed: false
            }])
        );
        assert_eq!(
            t.decode("energybrain/device/car/shed_allowed/set", b"maybe", ts(NOW))
                .invalid
                .len(),
            1
        );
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

    #[test]
    fn a_charger_is_read_and_limited_through_its_properties() {
        use energybrain_core::charger::{ChargerReading, ChargerState, ChargerWrite};
        use energybrain_core::units::Ampere;
        let car = || DeviceId::new("car").unwrap();
        let mut t = translator();
        let subs = t.subscriptions();
        assert!(subs.contains(&"easee/car/reading".to_owned()));
        assert!(subs.contains(&"easee/car/availability".to_owned()));

        assert_eq!(
            t.decode(
                "easee/car/reading",
                br#"{"op_mode":3,"power":2.3,"dynamic_current":10,"observed_at":"2026-11-15T17:19:00Z","cloud_connected":true}"#,
                ts(NOW),
            ),
            Decoded::inputs(vec![Input::Charger {
                device: car(),
                reading: ChargerReading {
                    at: ts("2026-11-15T17:19:00Z"),
                    state: ChargerState::Charging,
                    power: Kw::new(2.3),
                    session_energy: None,
                    limit: Some(Ampere::new(10.0)),
                    ceiling: None,
                    offered: None,
                    reachable: true,
                },
            }])
        );
        // A state the map doesn't cover drops the reading, named by device and property.
        assert_eq!(
            t.decode(
                "easee/car/reading",
                br#"{"op_mode":9,"power":0,"observed_at":"2026-11-15T17:19:00Z"}"#,
                ts(NOW)
            ),
            Decoded::invalid(r#"car.state: "9" is not in its map"#)
        );

        let availability = |payload: &[u8]| t.decode("easee/car/availability", payload, ts(NOW));
        assert_eq!(
            availability(b"offline"),
            Decoded::inputs(vec![Input::ChargerAvailability {
                device: car(),
                online: false
            }])
        );
        assert_eq!(
            availability(b"online"),
            Decoded::inputs(vec![Input::ChargerAvailability {
                device: car(),
                online: true
            }])
        );
        assert_eq!(
            availability(b"gone"),
            Decoded::invalid(r#"car.availability: expected "online" or "offline", got "gone""#)
        );

        let write = |device: DeviceId| Output::WriteCharger {
            device,
            write: ChargerWrite {
                current: Ampere::new(9.0),
                until: ts("2026-11-15T17:30:00Z"),
            },
            reason: String::new(),
        };
        assert_eq!(
            t.encode(&write(car())),
            [Publish {
                topic: "easee/car/limit/set".to_owned(),
                payload: r#"{"current":9,"until":"2026-11-15T17:30:00Z"}"#.to_owned(),
                retain: false,
            }]
        );
        // A charger without a limit topic (on the Easee driver) gets nothing here.
        assert_eq!(t.encode(&write(DeviceId::new("van").unwrap())), []);
        assert_eq!(
            t.encode(&Output::WouldWriteCharger {
                device: car(),
                write: ChargerWrite {
                    current: Ampere::new(9.0),
                    until: ts("2026-11-15T17:30:00Z"),
                },
                reason: String::new(),
            }),
            []
        );
    }
}
