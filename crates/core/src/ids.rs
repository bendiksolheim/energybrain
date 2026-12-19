//! Identifiers.

use std::fmt;
use std::sync::Arc;

/// Why an id was rejected.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IdError {
    /// The id is empty.
    #[error("must not be empty")]
    Empty,
    /// The id contains a character outside `[a-z0-9_-]`.
    #[error("{id:?} may only contain a-z, 0-9, '_' and '-'")]
    InvalidChar {
        /// The rejected id.
        id: String,
    },
}

/// A device id (heaters, chargers, monitors share one namespace). Lower-case ASCII letters, digits, `_` and `-` only, because it
/// is embedded in MQTT topics (`energybrain/device/<id>/...`). Cheap to clone.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct DeviceId(Arc<str>);

/// Checks an id: lower-case ASCII letters, digits, `_` and `-`, not empty.
fn checked(id: &str) -> Result<Arc<str>, IdError> {
    if id.is_empty() {
        return Err(IdError::Empty);
    }
    let valid = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
    if !id.chars().all(valid) {
        return Err(IdError::InvalidChar { id: id.to_owned() });
    }
    Ok(Arc::from(id))
}

impl DeviceId {
    /// Validates and wraps an id.
    pub fn new(id: &str) -> Result<Self, IdError> {
        checked(id).map(Self)
    }

    /// The id as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl serde::Serialize for DeviceId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.0)
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A fairness group: heaters that share the shedding by shed debt. Same characters as a
/// [`DeviceId`], in a namespace of its own.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(Arc<str>);

impl GroupId {
    /// Validates and wraps a group name.
    pub fn new(id: &str) -> Result<Self, IdError> {
        checked(id).map(Self)
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_topic_safe_ids() {
        let id = DeviceId::new("bad_1-etg").unwrap();
        assert_eq!(id.as_str(), "bad_1-etg");
        assert_eq!(id.to_string(), "bad_1-etg");
        assert_eq!(serde_json::to_string(&id).unwrap(), r#""bad_1-etg""#);
    }

    #[test]
    fn rejects_empty_and_unsafe_ids() {
        assert_eq!(DeviceId::new(""), Err(IdError::Empty));
        assert_eq!(IdError::Empty.to_string(), "must not be empty");
        for bad in ["Bathroom", "a/b", "a+b", "a#", "bath room", "bå"] {
            let err = DeviceId::new(bad).unwrap_err();
            assert_eq!(err, IdError::InvalidChar { id: bad.to_owned() });
        }
        assert_eq!(
            DeviceId::new("a/b").unwrap_err().to_string(),
            r#""a/b" may only contain a-z, 0-9, '_' and '-'"#
        );
    }

    #[test]
    fn group_names_follow_the_same_rules() {
        assert_eq!(GroupId::new("floors").unwrap().as_str(), "floors");
        assert_eq!(GroupId::new(""), Err(IdError::Empty));
        assert_eq!(
            GroupId::new("Floors"),
            Err(IdError::InvalidChar {
                id: "Floors".to_owned()
            })
        );
    }
}
