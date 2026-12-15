//! Mapped properties ([`energybrain_config::mapping`]): a number read from a payload, a
//! write-only heater's remote, a charger's reading, and the payload of a write.

use energybrain_config::mapping::{UNTIL, VALUE};
use energybrain_config::{ChargerRead, Condition, Field, Get, JsonPath, Read, Scalar, Set};
use energybrain_core::charger::{ChargerReading, ChargerWrite};
use energybrain_core::heater::HeatingState;
use energybrain_core::units::{Ampere, Celsius, Kw, Kwh};
use jiff::Timestamp;
use serde_json::Value;

fn json(payload: &[u8]) -> Result<Value, String> {
    serde_json::from_slice(payload).map_err(|e| format!("not JSON: {e}"))
}

fn at<'a>(json: &'a Value, path: &JsonPath) -> Option<&'a Value> {
    path.keys().iter().try_fold(json, |v, k| v.get(k))
}

/// Whether every condition holds: text is equal only to a JSON string, a whole number only to
/// a JSON integer, and a missing path holds nothing.
fn holds(conditions: &[Condition], json: &Value) -> bool {
    conditions.iter().all(|c| {
        let found = at(json, &c.path);
        match &c.value {
            Scalar::Text(t) => found.and_then(Value::as_str) == Some(t.as_str()),
            Scalar::Integer(n) => found.and_then(Value::as_i64) == Some(*n),
        }
    })
}

/// The number a payload carries for `get`, in core's unit (kW, kWh, °C); `None` when the
/// payload fails `get`'s `match`.
pub(crate) fn read(get: &Get, payload: &[u8]) -> Result<Option<f64>, String> {
    let value = match &get.json {
        None => {
            let text = String::from_utf8_lossy(payload);
            let text = text.trim();
            text.parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("not a number: {text:?}"))?
        }
        Some(path) => {
            let json = json(payload)?;
            if !holds(&get.matches, &json) {
                return Ok(None);
            }
            let found = at(&json, path).ok_or_else(|| format!("nothing at \"{path}\""))?;
            found
                .as_f64()
                .ok_or_else(|| format!("not a number at \"{path}\": {found}"))?
        }
    };
    Ok(Some(value * get.unit.to_core()))
}

/// What a write-only heater's remote set, read through `remote`'s mapping; `None` when the payload
/// fails its `match` (another remote, or another message).
pub(crate) fn remote(remote: &Read, payload: &[u8]) -> Result<Option<HeatingState>, String> {
    let json = json(payload)?;
    if !holds(&remote.get.matches, &json) {
        return Ok(None);
    }
    if !holds(&remote.heating, &json) {
        return Ok(Some(HeatingState::NotHeating));
    }
    let setpoint = read(&remote.get, payload)?;
    Ok(setpoint.map(|t| HeatingState::Heating(Celsius::new(t))))
}

/// A charger's reading from `payload`, received at `now`; `None` when the payload fails the
/// reading's `match`. An error names the property it is about (`state: …`), and drops the
/// whole reading.
pub(crate) fn charger(
    read: &ChargerRead,
    payload: &[u8],
    now: Timestamp,
) -> Result<Option<ChargerReading>, String> {
    let json = json(payload)?;
    if !holds(&read.matches, &json) {
        return Ok(None);
    }
    // A value that is missing or null is none.
    let present = |path: &JsonPath| at(&json, path).filter(|v| !v.is_null());
    let number = |name: &str, f: &Field| -> Result<Option<f64>, String> {
        present(&f.json)
            .map(|v| {
                v.as_f64()
                    .map(|n| n * f.unit.to_core())
                    .ok_or_else(|| format!("{name}: not a number at \"{}\": {v}", f.json))
            })
            .transpose()
    };
    let optional = |name: &str, f: Option<&Field>| f.map_or(Ok(None), |f| number(name, f));
    let required = |name: &str, path: &JsonPath| {
        present(path).ok_or_else(|| format!("{name}: nothing at \"{path}\""))
    };
    let at_time = match &read.time {
        None => now,
        Some(path) => {
            let v = required("time", path)?;
            let t: Timestamp = v
                .as_str()
                .and_then(|t| t.parse().ok())
                .ok_or_else(|| format!("time: not an RFC 3339 time at \"{path}\": {v}"))?;
            // A clock ahead of ours must not keep the charger fresh.
            t.min(now)
        }
    };
    let state = required("state", &read.state)?;
    let key = match state {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.is_i64() || n.is_u64() => n.to_string(),
        other => return Err(format!("state: not a string or whole number: {other}")),
    };
    let state = *read
        .states
        .get(&key)
        .ok_or_else(|| format!("state: {key:?} is not in its map"))?;
    let power = number("power", &read.power)?
        .ok_or_else(|| format!("power: nothing at \"{}\"", read.power.json))?;
    let reachable = match &read.reachable {
        None => true,
        Some(path) => {
            let v = required("reachable", path)?;
            v.as_bool()
                .ok_or_else(|| format!("reachable: not a boolean at \"{path}\": {v}"))?
        }
    };
    Ok(Some(ChargerReading {
        at: at_time,
        state,
        power: Kw::new(power),
        session_energy: optional("session_energy", read.session_energy.as_ref())?.map(Kwh::new),
        limit: number("limit", &read.limit)?.map(Ampere::new),
        ceiling: optional("ceiling", read.ceiling.as_ref())?.map(Ampere::new),
        offered: optional("offered", read.offered.as_ref())?.map(Ampere::new),
        reachable,
    }))
}

/// The payload of a charger limit through `set`: whole amps for [`VALUE`], and the RFC 3339
/// UTC end time for [`UNTIL`].
pub(crate) fn limit(set: &Set, w: &ChargerWrite) -> String {
    let amps = w.current.value().round().to_string();
    let until = w.until.to_string();
    let template = set.template.as_deref().unwrap_or(VALUE);
    template.replace(VALUE, &amps).replace(UNTIL, &until)
}

/// The payload that writes `value` through `set`.
pub(crate) fn write(set: &Set, value: f64) -> String {
    let number = value.to_string();
    match &set.template {
        None => number,
        Some(t) => t.replace(VALUE, &number),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_config::{ChargerTopics, JsonPath, Unit};

    use super::*;

    fn get(json: Option<&str>, unit: Unit) -> Get {
        Get {
            topic: "t".to_owned(),
            json: json.map(|p| JsonPath::parse(p).unwrap()),
            unit,
            matches: Vec::new(),
        }
    }

    fn condition(path: &str, value: Scalar) -> Condition {
        Condition {
            path: JsonPath::parse(path).unwrap(),
            value,
        }
    }

    #[test]
    fn plain_numbers_are_scaled_to_core_units() {
        assert_eq!(read(&get(None, Unit::W), b" 1500\n"), Ok(Some(1.5)));
        assert_eq!(read(&get(None, Unit::Kw), b"1.5"), Ok(Some(1.5)));
        assert_eq!(read(&get(None, Unit::Wh), b"2500"), Ok(Some(2.5)));
        assert_eq!(read(&get(None, Unit::Kwh), b"9558.2"), Ok(Some(9558.2)));
        assert_eq!(read(&get(None, Unit::Celsius), b"21.5"), Ok(Some(21.5)));
        assert_eq!(
            read(&get(None, Unit::W), b"NaN"),
            Err("not a number: \"NaN\"".to_owned())
        );
        assert_eq!(
            read(&get(None, Unit::W), br#"{"power":1}"#),
            Err("not a number: \"{\\\"power\\\":1}\"".to_owned())
        );
    }

    #[test]
    fn json_paths_lead_to_a_number() {
        let sensor =
            br#"{"Time":"2026-12-13T10:00:00","ENERGY":{"Total":12.5,"Power":850,"Unit":"W"}}"#;
        let power = get(Some("ENERGY.Power"), Unit::W);
        assert_eq!(read(&power, sensor), Ok(Some(0.85)));
        assert_eq!(
            read(&get(Some("ENERGY.Total"), Unit::Kwh), sensor),
            Ok(Some(12.5))
        );
        assert_eq!(
            read(&get(Some("ENERGY.Voltage"), Unit::W), sensor),
            Err("nothing at \"ENERGY.Voltage\"".to_owned())
        );
        assert_eq!(
            read(&get(Some("ENERGY.Total.x"), Unit::W), sensor),
            Err("nothing at \"ENERGY.Total.x\"".to_owned())
        );
        // A number written as a string is not a number.
        assert_eq!(
            read(&get(Some("ENERGY.Unit"), Unit::W), sensor),
            Err("not a number at \"ENERGY.Unit\": \"W\"".to_owned())
        );
        assert_eq!(
            read(&power, b"850"),
            Err("nothing at \"ENERGY.Power\"".to_owned())
        );
        assert!(read(&power, b"{").unwrap_err().starts_with("not JSON: "));
    }

    #[test]
    fn a_payload_that_fails_match_is_not_read() {
        let text = |s: &str| Scalar::Text(s.to_owned());
        let power = Get {
            matches: vec![
                condition("device", text("sauna")),
                condition("channel", Scalar::Integer(1)),
            ],
            ..get(Some("power"), Unit::W)
        };
        assert_eq!(
            read(&power, br#"{"device":"sauna","channel":1,"power":500}"#),
            Ok(Some(0.5))
        );
        for other in [
            br#"{"device":"oven","channel":1,"power":500}"#.as_slice(),
            br#"{"device":"sauna","channel":2,"power":500}"#,
            // Text is not a number, nor a number text, and a missing path holds nothing.
            br#"{"device":"sauna","channel":"1","power":500}"#,
            br#"{"device":1,"channel":1,"power":500}"#,
            br#"{"channel":1,"power":500}"#,
            br#"{"device":"sauna","channel":1.5}"#,
        ] {
            assert_eq!(read(&power, other), Ok(None));
        }
        // A matching message must still have the number.
        assert_eq!(
            read(&power, br#"{"device":"sauna","channel":1}"#),
            Err("nothing at \"power\"".to_owned())
        );
    }

    /// This house's heat pump remote, from the example configuration.
    pub(crate) fn example_heat_pump() -> (Read, Set) {
        let c =
            energybrain_config::parse(include_str!("../../../docs/config.example.toml"), &|_| None)
                .unwrap();
        let remote = c
            .topics
            .reads
            .into_iter()
            .find(|r| r.reading == energybrain_config::Reading::HeaterRemote)
            .unwrap();
        let (_, command) = c
            .topics
            .setpoints
            .into_iter()
            .find(|(id, _)| id == &remote.device)
            .unwrap();
        (remote, command)
    }

    /// This house's charger, from the example configuration's commented-out block.
    pub(crate) fn example_charger() -> ChargerTopics {
        let text = include_str!("../../../docs/config.example.toml");
        let block =
            &text[text.find("# [[device]]").unwrap()..text.find("# The \"monitor\" kind").unwrap()];
        let live: Vec<&str> = block
            .lines()
            .map(|l| {
                let key = l.strip_prefix("# ").unwrap_or(l);
                if key.starts_with('[') || key.contains(" = ") {
                    key
                } else {
                    l
                }
            })
            .collect();
        let c =
            energybrain_config::parse(&format!("{text}\n{}", live.join("\n")), &|_| None).unwrap();
        c.topics.chargers.into_iter().next().unwrap()
    }

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!(
            "{}/../../tests/fixtures/tasmota/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read(path).unwrap()
    }

    fn hvac(fields: &str) -> Vec<u8> {
        format!(r#"{{"IrReceived":{{"Protocol":"MITSUBISHI_AC","IRHVAC":{{"Vendor":"MITSUBISHI_AC","Celsius":"On",{fields}}}}}}}"#)
            .into_bytes()
    }

    #[test]
    fn the_remote_setting_heat() {
        let (r, _) = example_heat_pump();
        for (name, t) in [("mitsubishi_heat_23", 23.0), ("mitsubishi_heat_24", 24.0)] {
            assert_eq!(
                remote(&r, &fixture(name)),
                Ok(Some(HeatingState::Heating(Celsius::new(t))))
            );
        }
    }

    #[test]
    fn off_or_another_mode_is_not_heating() {
        let (r, _) = example_heat_pump();
        for fields in [
            r#""Power":"Off","Mode":"Heat","Temp":23"#,
            r#""Power":"On","Mode":"Cool","Temp":23"#,
            r#""Mode":"Heat""#,
        ] {
            assert_eq!(
                remote(&r, &hvac(fields)),
                Ok(Some(HeatingState::NotHeating)),
                "{fields}"
            );
        }
    }

    #[test]
    fn other_remotes_messages_and_fahrenheit_are_not_the_units() {
        let (r, _) = example_heat_pump();
        let nec = br#"{"IrReceived":{"Protocol":"NEC","Bits":32,"Data":"0x20DF10EF"}}"#;
        assert_eq!(remote(&r, nec), Ok(None));
        assert_eq!(remote(&r, br#"{"IRSend":"Done"}"#), Ok(None));
        let daikin =
            br#"{"IrReceived":{"IRHVAC":{"Vendor":"DAIKIN","Celsius":"On","Power":"On"}}}"#;
        assert_eq!(remote(&r, daikin), Ok(None));
        let fahrenheit = br#"{"IrReceived":{"IRHVAC":{"Vendor":"MITSUBISHI_AC","Celsius":"Off","Power":"On","Mode":"Heat","Temp":75}}}"#;
        assert_eq!(remote(&r, fahrenheit), Ok(None));
    }

    #[test]
    fn malformed_remote_messages_are_errors() {
        let (r, _) = example_heat_pump();
        assert!(remote(&r, b"Done").unwrap_err().starts_with("not JSON: "));
        assert_eq!(
            remote(&r, &hvac(r#""Power":"On","Mode":"Heat","Temp":"warm""#)),
            Err("not a number at \"IrReceived.IRHVAC.Temp\": \"warm\"".to_owned())
        );
        assert_eq!(
            remote(&r, &hvac(r#""Power":"On","Mode":"Heat""#)),
            Err("nothing at \"IrReceived.IRHVAC.Temp\"".to_owned())
        );
    }

    #[test]
    fn the_example_command_carries_the_whole_state() {
        let (_, command) = example_heat_pump();
        assert_eq!(command.topic, "cmnd/varmepumpe/IRhvac");
        let sent = |t: f64| serde_json::from_str::<Value>(&write(&command, t)).unwrap();
        assert_eq!(
            sent(20.0),
            serde_json::json!({
                "Vendor": "MITSUBISHI_AC",
                "Power": "On",
                "Mode": "Heat",
                "Celsius": "On",
                "Temp": 20,
                "Beep": "On",
                "FanSpeed": "High",
                "SwingV": "Auto",
                "SwingH": "Auto",
            })
        );
        assert_eq!(sent(24.5)["Temp"], serde_json::json!(24.5));
    }

    #[test]
    fn writes_are_plain_numbers_or_a_filled_template() {
        let plain = Set {
            topic: "t".to_owned(),
            template: None,
        };
        assert_eq!(write(&plain, 21.0), "21");
        assert_eq!(write(&plain, 20.5), "20.5");
        let json = Set {
            template: Some(r#"{"current_heating_setpoint": {value}}"#.to_owned()),
            ..plain
        };
        assert_eq!(write(&json, 17.5), r#"{"current_heating_setpoint": 17.5}"#);
    }

    #[test]
    fn a_charger_reading_is_taken_whole() {
        use energybrain_core::charger::ChargerState;
        use energybrain_core::units::{Ampere, Kw, Kwh};
        let read = example_charger().reading;
        let now: Timestamp = "2026-11-15T17:20:00Z".parse().unwrap();
        let full = br#"{"observed_at":"2026-11-15T17:19:30Z","op_mode":"3","power":2.3,
            "dynamic_current":10,"session_energy":4.5,"max_current":16,"offered_current":10,
            "cloud_connected":false}"#;
        assert_eq!(
            charger(&read, full, now),
            Ok(Some(ChargerReading {
                at: "2026-11-15T17:19:30Z".parse().unwrap(),
                state: ChargerState::Charging,
                power: Kw::new(2.3),
                session_energy: Some(Kwh::new(4.5)),
                limit: Some(Ampere::new(10.0)),
                ceiling: Some(Ampere::new(16.0)),
                offered: Some(Ampere::new(10.0)),
                reachable: false,
            }))
        );
        // Missing or null optional values are none; a time ahead of ours is capped.
        let r = charger(
            &read,
            br#"{"observed_at":"2026-11-15T18:00:00Z","op_mode":1,"power":0,
                "dynamic_current":null,"cloud_connected":true}"#,
            now,
        )
        .unwrap()
        .unwrap();
        assert_eq!(r.at, now);
        assert_eq!(r.state, ChargerState::NoCar);
        assert_eq!(
            (r.limit, r.ceiling, r.offered, r.session_energy),
            (None, None, None, None)
        );
        // Without a time path or a reachable path: the receive time, and reachable.
        let plain = ChargerRead {
            time: None,
            reachable: None,
            ..read.clone()
        };
        let r = charger(&plain, br#"{"op_mode":0,"power":0}"#, now)
            .unwrap()
            .unwrap();
        assert_eq!(
            (r.at, r.state, r.reachable),
            (now, ChargerState::Offline, true)
        );
        // A payload that fails `match` is someone else's.
        let matching = ChargerRead {
            matches: vec![condition("device", Scalar::Text("car".to_owned()))],
            ..plain.clone()
        };
        assert_eq!(charger(&matching, br#"{"device":"van"}"#, now), Ok(None));

        let err = |payload: &[u8]| charger(&read, payload, now).unwrap_err();
        let ok = r#""observed_at":"2026-11-15T17:19:30Z","cloud_connected":true"#;
        let with = |rest: &str| format!("{{{ok},{rest}}}");
        assert!(err(b"{").starts_with("not JSON: "));
        for (payload, expected) in [
            (with(r#""power":1"#), r#"state: nothing at "op_mode""#),
            (with(r#""op_mode":true,"power":1"#), "state: not a string or whole number: true"),
            (with(r#""op_mode":3.5,"power":1"#), "state: not a string or whole number: 3.5"),
            (with(r#""op_mode":"x","power":1"#), r#"state: "x" is not in its map"#),
            (with(r#""op_mode":3"#), r#"power: nothing at "power""#),
            (with(r#""op_mode":3,"power":"1""#), r#"power: not a number at "power": "1""#),
            (
                with(r#""op_mode":3,"power":1,"max_current":"16""#),
                r#"ceiling: not a number at "max_current": "16""#,
            ),
            (
                r#"{"op_mode":3,"power":1,"cloud_connected":true}"#.to_owned(),
                r#"time: nothing at "observed_at""#,
            ),
            (
                r#"{"observed_at":"soon","op_mode":3,"power":1}"#.to_owned(),
                r#"time: not an RFC 3339 time at "observed_at": "soon""#,
            ),
            (
                r#"{"observed_at":"2026-11-15T17:19:30Z","op_mode":3,"power":1,"cloud_connected":1}"#
                    .to_owned(),
                r#"reachable: not a boolean at "cloud_connected": 1"#,
            ),
        ] {
            assert_eq!(err(payload.as_bytes()), expected);
        }
    }

    #[test]
    fn a_charger_limit_is_whole_amps_until_a_time() {
        let set = example_charger().limit;
        let w = |amps: f64| ChargerWrite {
            current: energybrain_core::units::Ampere::new(amps),
            until: "2026-11-15T17:30:00Z".parse().unwrap(),
        };
        assert_eq!(
            limit(&set, &w(8.6)),
            r#"{"current":9,"until":"2026-11-15T17:30:00Z"}"#
        );
        assert_eq!(
            limit(
                &Set {
                    template: None,
                    ..set
                },
                &w(0.0)
            ),
            "0"
        );
    }
}
