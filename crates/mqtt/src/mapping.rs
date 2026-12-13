//! Mapped properties ([`energybrain_config::mapping`]): a number read from a payload, and the
//! payload of a write.

use energybrain_config::mapping::VALUE;
use energybrain_config::{Get, Set};
use serde_json::Value;

/// The number a payload carries for `get`, in core's unit (kW, kWh, °C).
pub(crate) fn read(get: &Get, payload: &[u8]) -> Result<f64, String> {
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
            let json: Value =
                serde_json::from_slice(payload).map_err(|e| format!("not JSON: {e}"))?;
            let found = path
                .keys()
                .iter()
                .try_fold(&json, |v, k| v.get(k))
                .ok_or_else(|| format!("nothing at \"{path}\""))?;
            found
                .as_f64()
                .ok_or_else(|| format!("not a number at \"{path}\": {found}"))?
        }
    };
    Ok(value * get.unit.to_core())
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
mod tests {
    use energybrain_config::{JsonPath, Unit};

    use super::*;

    fn get(json: Option<&str>, unit: Unit) -> Get {
        Get {
            topic: "t".to_owned(),
            json: json.map(|p| JsonPath::parse(p).unwrap()),
            unit,
        }
    }

    #[test]
    fn plain_numbers_are_scaled_to_core_units() {
        assert_eq!(read(&get(None, Unit::W), b" 1500\n"), Ok(1.5));
        assert_eq!(read(&get(None, Unit::Kw), b"1.5"), Ok(1.5));
        assert_eq!(read(&get(None, Unit::Wh), b"2500"), Ok(2.5));
        assert_eq!(read(&get(None, Unit::Kwh), b"9558.2"), Ok(9558.2));
        assert_eq!(read(&get(None, Unit::Celsius), b"21.5"), Ok(21.5));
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
        assert_eq!(read(&power, sensor), Ok(0.85));
        assert_eq!(
            read(&get(Some("ENERGY.Total"), Unit::Kwh), sensor),
            Ok(12.5)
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
