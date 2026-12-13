//! The `tasmota_ir` driver: a heat pump behind an IR blaster running Tasmota's IR firmware.
//!
//! - **Commands** are one `IRhvac` JSON object on the command topic. IR always carries the
//!   unit's whole state, so each command sets power on, heat, the setpoint in °C and the
//!   beep, plus the configured `extra` fields.
//! - **The remote** shows up on the received topic as `{"IrReceived": {…, "IRHVAC": {…}}}`
//!   when the blaster happens to see it. Only the configured vendor's AC protocol counts;
//!   other remotes, and the rest of Tasmota's messages, are ignored.

use energybrain_config::{HeatPumpIr, IrValue};
use energybrain_core::heat_pump::HeatPumpState;
use energybrain_core::units::Celsius;
use serde_json::{Map, Value};

use crate::translate::Publish;

/// What a message on the received topic says the remote set, if it is the unit's remote.
pub(crate) fn decode(ir: &HeatPumpIr, payload: &[u8]) -> Result<Option<HeatPumpState>, String> {
    let json: Value = serde_json::from_slice(payload).map_err(|e| format!("not JSON: {e}"))?;
    let hvac = &json["IrReceived"]["IRHVAC"];
    if hvac["Vendor"].as_str() != Some(ir.vendor.as_str()) {
        return Ok(None);
    }
    let field = |name: &str| hvac[name].as_str().unwrap_or_default();
    if field("Power") != "On" || field("Mode") != "Heat" {
        return Ok(Some(HeatPumpState::NotHeating));
    }
    if field("Celsius") == "Off" {
        return Err("a temperature in °F".to_owned());
    }
    let temp = hvac["Temp"]
        .as_f64()
        .filter(|t| t.is_finite())
        .ok_or_else(|| format!("no temperature: {}", hvac["Temp"]))?;
    Ok(Some(HeatPumpState::Heating(Celsius::new(temp))))
}

/// A setpoint as Tasmota writes it: a whole number when it is one (`24`, not `24.0`).
fn temp(setpoint: Celsius) -> Value {
    let t = setpoint.value();
    // Setpoints are small, so a whole one converts exactly.
    #[allow(clippy::cast_possible_truncation)]
    let whole = t as i64;
    if t.fract() == 0.0 {
        Value::from(whole)
    } else {
        Value::from(t)
    }
}

/// The command that sets the unit heating at `setpoint`.
pub(crate) fn encode(ir: &HeatPumpIr, setpoint: Celsius) -> Publish {
    let value = |v: &IrValue| match v {
        IrValue::Text(s) => Value::from(s.as_str()),
        IrValue::Integer(n) => Value::from(*n),
    };
    let on_off = |b: bool| Value::from(if b { "On" } else { "Off" });
    let mut cmd: Map<String, Value> = ir
        .extra
        .iter()
        .map(|(k, v)| (k.clone(), value(v)))
        .collect();
    cmd.insert("Vendor".to_owned(), Value::from(ir.vendor.as_str()));
    if let Some(model) = &ir.model {
        cmd.insert("Model".to_owned(), value(model));
    }
    cmd.insert("Power".to_owned(), on_off(true));
    cmd.insert("Mode".to_owned(), Value::from("Heat"));
    cmd.insert("Celsius".to_owned(), on_off(true));
    cmd.insert("Temp".to_owned(), temp(setpoint));
    cmd.insert("Beep".to_owned(), on_off(ir.beep));
    Publish {
        topic: ir.command.clone(),
        payload: Value::Object(cmd).to_string(),
        retain: false,
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use energybrain_core::ids::DeviceId;

    use super::*;

    pub(crate) fn ir() -> HeatPumpIr {
        HeatPumpIr {
            device: DeviceId::new("heat_pump").unwrap(),
            command: "cmnd/varmepumpe/IRhvac".to_owned(),
            received: "tele/varmepumpe/RESULT".to_owned(),
            vendor: "MITSUBISHI_AC".to_owned(),
            model: None,
            beep: false,
            extra: [
                ("FanSpeed".to_owned(), IrValue::Text("High".to_owned())),
                ("SwingV".to_owned(), IrValue::Text("Auto".to_owned())),
            ]
            .into(),
        }
    }

    fn fixture(name: &str) -> Vec<u8> {
        let path = format!(
            "{}/../../tests/fixtures/tasmota/{name}.json",
            env!("CARGO_MANIFEST_DIR")
        );
        std::fs::read(path).unwrap()
    }

    fn hvac(fields: &str) -> Vec<u8> {
        format!(r#"{{"IrReceived":{{"Protocol":"MITSUBISHI_AC","IRHVAC":{{"Vendor":"MITSUBISHI_AC",{fields}}}}}}}"#)
            .into_bytes()
    }

    #[test]
    fn the_remote_setting_heat() {
        for (name, t) in [("mitsubishi_heat_23", 23.0), ("mitsubishi_heat_24", 24.0)] {
            assert_eq!(
                decode(&ir(), &fixture(name)),
                Ok(Some(HeatPumpState::Heating(Celsius::new(t))))
            );
        }
    }

    #[test]
    fn off_or_another_mode_is_not_heating() {
        for fields in [
            r#""Power":"Off","Mode":"Heat","Temp":23"#,
            r#""Power":"On","Mode":"Cool","Temp":23"#,
            r#""Mode":"Heat""#,
        ] {
            assert_eq!(
                decode(&ir(), &hvac(fields)),
                Ok(Some(HeatPumpState::NotHeating)),
                "{fields}"
            );
        }
    }

    #[test]
    fn other_remotes_and_messages_are_not_the_units() {
        let nec = br#"{"IrReceived":{"Protocol":"NEC","Bits":32,"Data":"0x20DF10EF"}}"#;
        assert_eq!(decode(&ir(), nec), Ok(None));
        assert_eq!(decode(&ir(), br#"{"IRSend":"Done"}"#), Ok(None));
        let daikin = br#"{"IrReceived":{"IRHVAC":{"Vendor":"DAIKIN","Power":"On"}}}"#;
        assert_eq!(decode(&ir(), daikin), Ok(None));
    }

    #[test]
    fn malformed_messages_are_errors() {
        assert!(
            decode(&ir(), b"Done")
                .unwrap_err()
                .starts_with("not JSON: ")
        );
        assert_eq!(
            decode(&ir(), &hvac(r#""Power":"On","Mode":"Heat","Temp":"warm""#)),
            Err("no temperature: \"warm\"".to_owned())
        );
        assert_eq!(
            decode(
                &ir(),
                &hvac(r#""Power":"On","Mode":"Heat","Celsius":"Off","Temp":75"#)
            ),
            Err("a temperature in °F".to_owned())
        );
    }

    #[test]
    fn a_command_carries_the_whole_state() {
        let p = encode(&ir(), Celsius::new(20.0));
        assert_eq!(p.topic, "cmnd/varmepumpe/IRhvac");
        assert!(!p.retain);
        assert_eq!(
            p.payload,
            r#"{"Beep":"Off","Celsius":"On","FanSpeed":"High","Mode":"Heat","Power":"On","SwingV":"Auto","Temp":20,"Vendor":"MITSUBISHI_AC"}"#
        );
        let beeping = HeatPumpIr {
            model: Some(IrValue::Integer(-1)),
            beep: true,
            extra: std::collections::BTreeMap::new(),
            ..ir()
        };
        let p = encode(&beeping, Celsius::new(24.5));
        assert_eq!(
            p.payload,
            r#"{"Beep":"On","Celsius":"On","Mode":"Heat","Model":-1,"Power":"On","Temp":24.5,"Vendor":"MITSUBISHI_AC"}"#
        );
    }
}
