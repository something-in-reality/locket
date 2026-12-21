//! An account kept in the state its settings configure. Each thing they configure is a [`Thing`]
//! of the provider's own kind, with a name and a JSON state, and a provider's
//! [`Kind`](crate::Kind) for those things plans them.
//!
//! An existing state is compared in the form the settings use ([`as_configured`],
//! [`Thing::as_configured`]): an object by the fields they configure, a field missing from the
//! vendor's response as configured, and a number by its value. A change sends the fields that
//! differ ([`changed`]).

use std::fmt;

use locket::schema::provider::Resource;
use serde_json::{Map, Value};

/// A thing an account's settings configure: its kind, its name in the account, and its state,
/// the JSON of the fields the settings configure, with the vendor's names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Thing<K> {
    /// The thing's kind, whose display is its kind in a plan.
    pub kind: K,
    /// The thing's name.
    pub name: String,
    /// The thing's state.
    pub state: Value,
}

impl<K: fmt::Display + Clone> Thing<K> {
    /// Returns the thing as a plan shows it: its kind, its name, and its state as compact JSON.
    pub fn resource(&self) -> Resource {
        Resource {
            kind: self.kind.to_string(),
            name: self.name.clone(),
            state: self.state.to_string(),
        }
    }

    /// Returns the thing, as it exists, in the form used by `configured`, the configured thing of
    /// the same name ([`as_configured`]).
    #[must_use]
    pub fn as_configured(&self, configured: &Thing<K>) -> Thing<K> {
        Thing {
            kind: self.kind.clone(),
            name: self.name.clone(),
            state: as_configured(&self.state, &configured.state),
        }
    }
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

/// Returns the fields of `to` that differ from those of `from`: each field of `to` that `from`
/// lacks or has with another value. Returns no fields if `to` is not an object.
pub fn changed(from: &Value, to: &Value) -> Map<String, Value> {
    let Value::Object(to) = to else {
        return Map::new();
    };
    to.iter()
        .filter(|(field, value)| from.get(*field) != Some(*value))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fmt;

    use serde_json::json;

    use super::{Thing, as_configured, changed};

    /// The kind of the tests' things.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct Setting;

    impl fmt::Display for Setting {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("setting")
        }
    }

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
        let thing = |state| Thing {
            kind: Setting,
            name: "ssl".to_owned(),
            state,
        };
        let existing = thing(json!({ "value": "full", "editable": true }));
        let configured = thing(json!({ "value": "strict" }));
        let read = existing.as_configured(&configured);
        assert_eq!(read, thing(json!({ "value": "full" })));
        assert_eq!(read.resource().kind, "setting");
    }

    #[test]
    fn a_change_sends_only_the_fields_that_differ() {
        let from = json!({ "blog": "012.dev", "description": "old" });
        let to = json!({ "blog": "012.dev", "description": "new", "name": "Acme" });
        let fields = json!({ "description": "new", "name": "Acme" });
        assert_eq!(serde_json::Value::Object(changed(&from, &to)), fields);
    }
}
