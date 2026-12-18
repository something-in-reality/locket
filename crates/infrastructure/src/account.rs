//! An account kept in the state its settings configure. Each thing they configure is a
//! [`Resource`] with a kind, a name and a JSON state, and a provider's [`Kind`](crate::Kind) for
//! those things plans them.
//!
//! An existing state is compared in the form the settings use ([`as_stated`], [`read`]): an
//! object by the fields they configure, a field missing from the vendor's response as configured,
//! and a number by its value.

use locket::schema::provider::Resource;
use locket::schema::{Error, Result};
use serde_json::Value;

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
/// [`Error::Reject`] if it has no state, or its state is not valid JSON.
pub fn state(resource: &Resource) -> Result<Value> {
    let state = resource.state.as_deref();
    let parsed = state.and_then(|state| serde_json::from_str(state).ok());
    parsed.ok_or_else(|| {
        Error::Reject(format!(
            "state of {} `{}` is not valid JSON",
            resource.kind, resource.name
        ))
    })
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
