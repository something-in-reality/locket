//! What is found and what is wanted, compared as JSON by the fields that are wanted.

use serde_json::{Map, Value};

/// Returns `found` in the form of `wanted`: of an object, the fields that `wanted` has; of arrays of
/// one length, each element in the form of its counterpart; and a number equal to the one wanted as
/// that is written. A field that `found` lacks is left out.
pub fn like(found: &Value, wanted: &Value) -> Value {
    match (found, wanted) {
        (Value::Object(found), Value::Object(wanted)) => {
            let fields = wanted.iter().filter_map(|(field, wanted)| {
                Some((field.clone(), like(found.get(field)?, wanted)))
            });
            Value::Object(fields.collect())
        }
        (Value::Array(found), Value::Array(wanted)) if found.len() == wanted.len() => {
            let elements = found.iter().zip(wanted);
            Value::Array(
                elements
                    .map(|(found, wanted)| like(found, wanted))
                    .collect(),
            )
        }
        (Value::Number(found), Value::Number(number)) if found.as_f64() == number.as_f64() => {
            wanted.clone()
        }
        _ => found.clone(),
    }
}

/// Returns the fields of `wanted` that `found` lacks or has with another value ([`like`]): none where
/// the two agree, or `wanted` is not an object.
pub fn changed(found: &Value, wanted: &Value) -> Map<String, Value> {
    let Value::Object(wanted) = wanted else {
        return Map::new();
    };
    let differs = |field: &String, wanted: &Value| {
        let found = found.get(field);
        found.is_none_or(|found| like(found, wanted) != *wanted)
    };
    let fields = wanted
        .iter()
        .filter(|(field, wanted)| differs(field, wanted));
    fields
        .map(|(field, wanted)| (field.clone(), wanted.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{changed, like};

    #[test]
    fn what_is_found_is_read_by_the_fields_that_are_wanted() {
        let found = json!({ "id": 7, "ttl": 300.0, "ports": [{ "port": 22, "open": true }] });
        let wanted = json!({ "ttl": 300, "ports": [{ "port": 22 }], "name": "www" });
        let read = json!({ "ttl": 300, "ports": [{ "port": 22 }] });
        assert_eq!(like(&found, &wanted), read);
        assert_eq!(
            serde_json::Value::Object(changed(&found, &wanted)),
            json!({ "name": "www" })
        );
    }

    #[test]
    fn arrays_of_other_lengths_differ_whole() {
        let (found, wanted) = (json!({ "ports": [22, 80] }), json!({ "ports": [22] }));
        assert_eq!(like(&found, &wanted), found);
        assert_eq!(serde_json::Value::Object(changed(&found, &wanted)), wanted);
        assert!(changed(&found, &found).is_empty());
    }
}
