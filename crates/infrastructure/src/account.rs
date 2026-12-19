//! An account kept in the state its settings configure. Each thing they configure is a
//! [`Resource`] with a kind, a name and a JSON state, and a provider's [`Kind`](crate::Kind) for
//! those things plans them.
//!
//! An existing state is compared in the form the settings use ([`as_configured`], [`read`]): an
//! object by the fields they configure, a field missing from the vendor's response as configured,
//! and a number by its value.

use locket::schema::Transient;
use locket::schema::provider::Resource;
use serde_json::Value;

/// A thing whose state is not JSON.
#[derive(Debug, thiserror::Error)]
#[error("state of {kind} `{name}` is not valid JSON")]
pub struct InvalidState {
    /// The thing's kind.
    pub kind: String,
    /// The thing's name.
    pub name: String,
    /// Why the state does not parse.
    #[source]
    pub source: serde_json::Error,
}

impl Transient for InvalidState {
    /// Returns `false`: the same state is refused again.
    fn is_transient(&self) -> bool {
        false
    }
}

/// Returns the thing with kind `kind`, name `name` and state `value`.
pub fn resource(kind: &str, name: &str, value: &Value) -> Resource {
    Resource {
        kind: kind.to_owned(),
        name: name.to_owned(),
        state: value.to_string(),
    }
}

/// Returns the state of `resource`.
///
/// # Errors
///
/// [`InvalidState`] if its state is not valid JSON.
pub fn state(resource: &Resource) -> Result<Value, InvalidState> {
    serde_json::from_str(&resource.state).map_err(|source| InvalidState {
        kind: resource.kind.clone(),
        name: resource.name.clone(),
        source,
    })
}

/// Returns `existing` in the form used by `configured`.
///
/// For an object, the result has each field of `configured`, with its value from `existing`, or
/// from `configured` if `existing` lacks the field. For arrays of equal length, each element is
/// converted the same way. A number equal in value to the number in `configured` is returned as in
/// `configured`. Any other value is returned as in `existing`.
pub fn as_configured(existing: &Value, configured: &Value) -> Value {
    match (existing, configured) {
        (Value::Object(existing), Value::Object(configured)) => Value::Object(
            configured
                .iter()
                .map(|(field, configured)| {
                    let value = existing.get(field).map_or_else(
                        || configured.clone(),
                        |existing| as_configured(existing, configured),
                    );
                    (field.clone(), value)
                })
                .collect(),
        ),
        (Value::Array(existing), Value::Array(configured))
            if existing.len() == configured.len() =>
        {
            Value::Array(
                existing
                    .iter()
                    .zip(configured)
                    .map(|(existing, configured)| as_configured(existing, configured))
                    .collect(),
            )
        }
        (Value::Number(number), Value::Number(configured_number))
            if number.as_f64() == configured_number.as_f64() =>
        {
            configured.clone()
        }
        _ => existing.clone(),
    }
}

/// Returns the existing thing `existing` in the form used by `configured`, the configured thing
/// of the same name ([`as_configured`]), with its state serialized as compact JSON with fields
/// in order. If either state is not valid JSON, returns `existing` unchanged.
pub fn read(existing: &Resource, configured: &Resource) -> Resource {
    match (state(existing), state(configured)) {
        (Ok(existing_state), Ok(configured_state)) => resource(
            &existing.kind,
            &existing.name,
            &as_configured(&existing_state, &configured_state),
        ),
        _ => existing.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use serde_json::json;

    use super::{InvalidState, as_configured, read, resource, state};

    #[test]
    fn an_object_is_read_by_the_fields_the_settings_configure() {
        let existing = json!({ "ssl": "full", "ipv6": "on", "tls": "1.2" });
        let configured = json!({ "ssl": "strict", "ipv6": "on" });
        assert_eq!(
            as_configured(&existing, &configured),
            json!({ "ssl": "full", "ipv6": "on" })
        );
    }

    #[test]
    fn a_field_missing_from_the_vendor_reads_as_configured() {
        let existing = json!({ "ssl": "full" });
        let configured = json!({ "ssl": "full", "ipv6": "on" });
        assert_eq!(as_configured(&existing, &configured), configured);
    }

    #[test]
    fn a_number_reads_by_its_value() {
        let configured = json!({ "ttl": 300 });
        assert_eq!(
            as_configured(&json!({ "ttl": 300.0 }), &configured),
            configured
        );
        assert_eq!(
            as_configured(&json!({ "ttl": 60 }), &configured),
            json!({ "ttl": 60 })
        );
    }

    #[test]
    fn arrays_of_equal_length_are_read_element_by_element() {
        let existing = json!([{ "port": 22, "open": true }, { "port": 80, "open": false }]);
        let configured = json!([{ "port": 22 }, { "port": 443 }]);
        assert_eq!(
            as_configured(&existing, &configured),
            json!([{ "port": 22 }, { "port": 80 }])
        );
    }

    #[test]
    fn a_thing_is_read_in_the_form_of_the_configured_thing() {
        let existing = resource(
            "setting",
            "ssl",
            &json!({ "value": "full", "editable": true }),
        );
        let configured = resource("setting", "ssl", &json!({ "value": "strict" }));
        let read = read(&existing, &configured);
        assert_eq!(
            read,
            resource("setting", "ssl", &json!({ "value": "full" }))
        );
    }

    #[test]
    fn a_state_that_is_not_json_is_invalid() {
        let mut thing = resource("setting", "ssl", &json!("full"));
        thing.state = "{".to_owned();
        assert_matches!(state(&thing), Err(InvalidState { .. }));
    }
}
