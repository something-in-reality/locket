//! An account held to its file: each thing the file states is a [`Resource`], its kind, its name
//! and its state in JSON, which a provider's [`Kind`](crate::Kind) of the file's things plans.
//!
//! A held state is compared as the file states it ([`as_stated`], [`read`]): an object by the
//! fields the file states, a field the vendor's answer lacks as stated, and a number by its value.

use locket::schema::provider::Resource;
use locket::schema::{Error, Result};
use serde_json::Value;

/// Returns the thing of `kind` and `name` whose state is `value`.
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
/// [`Error::Reject`] where its state is no JSON.
pub fn state(resource: &Resource) -> Result<Value> {
    serde_json::from_str(&resource.state).map_err(|_| {
        Error::Reject(format!(
            "state of {} `{}` is not valid JSON",
            resource.kind, resource.name
        ))
    })
}

/// Returns `held` as `stated` reads it: of an object, each field `stated` states, as `held` holds
/// it, or as stated where `held` lacks it; of an array of as many elements, each element so; a
/// number of the stated one's value, as stated; any other value as held.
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

/// Returns the thing `held` as the thing `stated` of its name reads it ([`as_stated`]), its
/// state written as JSON is: compact, its fields in order. A thing whose state is no JSON is as
/// held.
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
