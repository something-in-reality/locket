//! An account held to its file: each thing the file states is a [`Resource`], its kind, its name
//! and its state in JSON, and a plan is the [`diff`](crate::diff) of what the file states and
//! what the account holds of it.
//!
//! A held state is compared as the file states it ([`as_stated`]): an object by the fields the
//! file states, a field the vendor's answer lacks as stated, and a number by its value.

use locket::schema::provider::account::{Change, Resource};
use locket::schema::{Error, Result};
use serde_json::Value;

/// Returns the thing of `kind` and `name` whose state is `value`.
pub fn resource(kind: &str, name: &str, value: &Value) -> Resource {
    Resource {
        kind: kind.to_owned(),
        name: name.to_owned(),
        value: value.to_string(),
    }
}

/// Returns the state of `resource`.
///
/// # Errors
///
/// [`Error::Reject`] where its value is no JSON.
pub fn state(resource: &Resource) -> Result<Value> {
    serde_json::from_str(&resource.value).map_err(|_| {
        Error::Reject(format!(
            "the state of {} `{}` is no JSON",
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

/// Returns what an account holds of `stated`: each thing of it whose state `held` reads, as the
/// thing states it ([`as_stated`]).
///
/// # Errors
///
/// [`Error::Reject`] where a stated thing's value is no JSON.
pub fn held(
    stated: &[Resource],
    held: impl Fn(&Resource) -> Option<Value>,
) -> Result<Vec<Resource>> {
    let mut things = Vec::new();
    for thing in stated {
        if let Some(value) = held(thing) {
            let value = as_stated(&value, &state(thing)?);
            things.push(resource(&thing.kind, &thing.name, &value));
        }
    }
    Ok(things)
}

/// Returns the changes that make an account holding `held` hold `stated`.
///
/// A thing is its kind and its name: one held of a stated thing's whose state differs is
/// updated, and one held of no stated thing's is deleted. The changes follow the order of
/// `stated`, then of `held`.
pub fn plan(stated: Vec<Resource>, held: Vec<Resource>) -> Vec<Change> {
    crate::diff(
        stated,
        held,
        |resource| (resource.kind.clone(), resource.name.clone()),
        |held, stated| state(held).ok() == state(stated).ok(),
    )
}

#[cfg(test)]
mod tests {
    use locket::schema::provider::account::Update;
    use serde_json::json;

    use super::*;

    // An object is compared by the fields stated; a field the answer lacks is as stated; a number
    // by its value.
    #[test]
    fn a_held_state_is_read_as_the_file_states_it() {
        let held = json!({ "a": 1.0, "b": "x", "c": { "d": true, "e": 2 }, "f": [1, 2] });
        let stated = json!({ "a": 1, "c": { "d": true }, "g": "y", "f": [1, 2] });
        assert_eq!(
            as_stated(&held, &stated),
            json!({ "a": 1, "c": { "d": true }, "g": "y", "f": [1, 2] })
        );
        assert_eq!(as_stated(&json!("on"), &json!("off")), json!("on"));
    }

    // A thing of a stated kind and name is updated where its state differs; one stated alone is
    // made, and one held alone deleted.
    #[test]
    fn a_plan_changes_each_thing_by_its_kind_and_name() {
        let setting = |name: &str, value: Value| resource("setting", name, &value);
        let changes = plan(
            vec![
                setting("ssl", json!("strict")),
                setting("ipv6", json!("on")),
            ],
            vec![
                setting("ssl", json!("off")),
                resource("member", "ipv6", &json!("on")),
            ],
        );
        assert_eq!(
            changes,
            [
                Change::Update(Update {
                    from: setting("ssl", json!("off")),
                    to: setting("ssl", json!("strict")),
                }),
                Change::Create(setting("ipv6", json!("on"))),
                Change::Delete(resource("member", "ipv6", &json!("on"))),
            ]
        );
        let unchanged = vec![setting("ssl", json!({ "a": 1, "b": 2 }))];
        let reordered = vec![resource("setting", "ssl", &json!({ "b": 2, "a": 1 }))];
        assert_eq!(plan(unchanged, reordered), []);
    }
}
