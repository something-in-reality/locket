//! An account kept in the state its settings configure. Each thing they configure is a
//! [`Resource`] with a kind, a name and a JSON state, and a provider's [`Kind`](crate::Kind) for
//! those things plans them.
//!
//! An existing state is compared in the form the settings use ([`as_stated`], [`read`]): an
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
    /// Why the state does not parse, or `None` if the thing has no state.
    #[source]
    pub source: Option<serde_json::Error>,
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
        state: Some(value.to_string()),
    }
}

/// Returns the state of `resource`.
///
/// # Errors
///
/// [`InvalidState`] if it has no state, or its state is not valid JSON.
pub fn state(resource: &Resource) -> Result<Value, InvalidState> {
    let invalid = |source| InvalidState {
        kind: resource.kind.clone(),
        name: resource.name.clone(),
        source,
    };
    let state = resource.state.as_deref().ok_or_else(|| invalid(None))?;
    serde_json::from_str(state).map_err(|error| invalid(Some(error)))
}

/// Returns `held` in the form used by `stated`.
///
/// For an object, the result has each field of `stated`, with its value from `held`, or from
/// `stated` if `held` lacks the field. For arrays of equal length, each element is converted the
/// same way. A number equal in value to the number in `stated` is returned as in `stated`. Any
/// other value is returned as in `held`.
pub fn as_stated(held: &Value, stated: &Value) -> Value {
    match (held, stated) {
        (Value::Object(held), Value::Object(stated)) => Value::Object(
            stated
                .iter()
                .map(|(field, stated)| {
                    let value = held
                        .get(field)
                        .map_or_else(|| stated.clone(), |held| as_stated(held, stated));
                    (field.clone(), value)
                })
                .collect(),
        ),
        (Value::Array(held), Value::Array(stated)) if held.len() == stated.len() => Value::Array(
            held.iter()
                .zip(stated)
                .map(|(held, stated)| as_stated(held, stated))
                .collect(),
        ),
        (Value::Number(number), Value::Number(stated_number))
            if number.as_f64() == stated_number.as_f64() =>
        {
            stated.clone()
        }
        _ => held.clone(),
    }
}

/// Returns the existing thing `held` in the form used by `stated`, the configured thing of the
/// same name ([`as_stated`]), with its state serialized as compact JSON with fields in order. If
/// either state is not valid JSON, returns `held` unchanged.
pub fn read(held: &Resource, stated: &Resource) -> Resource {
    match (state(held), state(stated)) {
        (Ok(held_state), Ok(stated_state)) => resource(
            &held.kind,
            &held.name,
            &as_stated(&held_state, &stated_state),
        ),
        _ => held.clone(),
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use serde_json::json;

    use super::{InvalidState, as_stated, read, resource, state};

    #[test]
    fn an_object_is_read_by_the_fields_the_settings_configure() {
        let held = json!({ "ssl": "full", "ipv6": "on", "tls": "1.2" });
        let stated = json!({ "ssl": "strict", "ipv6": "on" });
        assert_eq!(
            as_stated(&held, &stated),
            json!({ "ssl": "full", "ipv6": "on" })
        );
    }

    #[test]
    fn a_field_missing_from_the_vendor_reads_as_configured() {
        let held = json!({ "ssl": "full" });
        let stated = json!({ "ssl": "full", "ipv6": "on" });
        assert_eq!(as_stated(&held, &stated), stated);
    }

    #[test]
    fn a_number_reads_by_its_value() {
        let stated = json!({ "ttl": 300 });
        assert_eq!(as_stated(&json!({ "ttl": 300.0 }), &stated), stated);
        assert_eq!(
            as_stated(&json!({ "ttl": 60 }), &stated),
            json!({ "ttl": 60 })
        );
    }

    #[test]
    fn arrays_of_equal_length_are_read_element_by_element() {
        let held = json!([{ "port": 22, "open": true }, { "port": 80, "open": false }]);
        let stated = json!([{ "port": 22 }, { "port": 443 }]);
        assert_eq!(
            as_stated(&held, &stated),
            json!([{ "port": 22 }, { "port": 80 }])
        );
    }

    #[test]
    fn a_thing_is_read_in_the_form_of_the_configured_thing() {
        let held = resource(
            "setting",
            "ssl",
            &json!({ "value": "full", "editable": true }),
        );
        let stated = resource("setting", "ssl", &json!({ "value": "strict" }));
        let read = read(&held, &stated);
        assert_eq!(
            read,
            resource("setting", "ssl", &json!({ "value": "full" }))
        );
    }

    #[test]
    fn a_state_that_is_not_json_is_invalid() {
        let mut thing = resource("setting", "ssl", &json!("full"));
        thing.state = Some("{".to_owned());
        assert_matches!(
            state(&thing),
            Err(InvalidState {
                source: Some(_),
                ..
            })
        );
        thing.state = None;
        assert_matches!(state(&thing), Err(InvalidState { source: None, .. }));
    }
}
