//! Mapped properties ([`energybrain_config::mapping`]): a number read from a payload, a heat
//! pump's remote, and the payload of a write.

use energybrain_config::mapping::VALUE;
use energybrain_config::{Condition, Get, JsonPath, Read, Scalar, Set};
use energybrain_core::heat_pump::HeatPumpState;
use energybrain_core::units::Celsius;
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

/// What a heat pump's remote set, read through `remote`'s mapping; `None` when the payload
/// fails its `match` (another remote, or another message).
pub(crate) fn remote(remote: &Read, payload: &[u8]) -> Result<Option<HeatPumpState>, String> {
    let json = json(payload)?;
    if !holds(&remote.get.matches, &json) {
        return Ok(None);
    }
    if !holds(&remote.heating, &json) {
        return Ok(Some(HeatPumpState::NotHeating));
    }
    let setpoint = read(&remote.get, payload)?;
    Ok(setpoint.map(|t| HeatPumpState::Heating(Celsius::new(t))))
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
    use energybrain_config::{JsonPath, Unit};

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
            .find(|r| r.reading == energybrain_config::Reading::HeatPumpRemote)
            .unwrap();
        let (_, command) = c.topics.commands.into_iter().next().unwrap();
        (remote, command)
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
                Ok(Some(HeatPumpState::Heating(Celsius::new(t))))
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
                Ok(Some(HeatPumpState::NotHeating)),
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
}
