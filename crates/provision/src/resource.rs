//! Resources: the kinds of object an API holds, and the pure plan that brings an API's objects to
//! their declarations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::{Error, Result};

/// One kind of object an API holds.
pub(crate) trait Resource {
    /// The kind's name in a report, such as `dns_record`.
    const NAME: &'static str;
    /// Whether a drifted object is updated in place. A kind fixed at creation sets this false.
    const UPDATE: bool = true;
    /// Whether an owned object no declaration matches is deleted.
    const PRUNE: bool = false;

    /// What identifies an object across its declaration and its observation.
    type Key: Ord + Clone + fmt::Display;
    /// An object as declared, in the body the API takes.
    type Declared: Serialize;
    /// An object as the API returns it.
    type Observed: Serialize;

    /// Returns the key of a declared object.
    fn declared_key(declared: &Self::Declared) -> Self::Key;

    /// Returns the key of an observed object.
    fn observed_key(observed: &Self::Observed) -> Self::Key;

    /// Returns whether the account owns the observed object. The plan leaves out an object
    /// another owner keeps, such as a Worker's read-only DNS record.
    fn owned(_observed: &Self::Observed) -> bool {
        true
    }

    /// Returns the declared fields whose values the observed object differs in; empty when it
    /// holds every declared value.
    fn drift(declared: &Self::Declared, observed: &Self::Observed) -> Result<Vec<String>> {
        Ok(changes(
            &serde_json::to_value(declared)?,
            &serde_json::to_value(observed)?,
        ))
    }
}

/// The API that holds a kind: it lists, creates, updates and deletes its objects. An `Api` holds
/// its context, a client and the ids of the objects it lives under.
pub(crate) trait Api<R: Resource> {
    /// Returns every object of the kind in this API's context.
    async fn list(&self) -> Result<Vec<R::Observed>>;

    /// Creates the declared object.
    async fn create(&self, _declared: &R::Declared) -> Result<()> {
        Err(Error::Unsupported {
            kind: R::NAME,
            operation: "create",
        })
    }

    /// Brings the observed object to its declaration.
    async fn update(&self, _observed: &R::Observed, _declared: &R::Declared) -> Result<()> {
        Err(Error::Unsupported {
            kind: R::NAME,
            operation: "update",
        })
    }

    /// Deletes the observed object.
    async fn delete(&self, _observed: &R::Observed) -> Result<()> {
        Err(Error::Unsupported {
            kind: R::NAME,
            operation: "delete",
        })
    }
}

/// One change a plan holds.
pub(crate) enum Change<'a, R: Resource> {
    /// A declared object the API lacks.
    Create(&'a R::Declared),
    /// A held object whose declared fields differ.
    Update {
        /// The declaration.
        declared: &'a R::Declared,
        /// The object the API holds.
        observed: &'a R::Observed,
        /// The declared fields that differ.
        fields: Vec<String>,
    },
    /// An owned object no declaration matches.
    Delete(&'a R::Observed),
}

impl<R: Resource> Change<'_, R> {
    /// Returns the key of the object the change names.
    pub(crate) fn key(&self) -> R::Key {
        match self {
            Self::Create(declared) | Self::Update { declared, .. } => R::declared_key(declared),
            Self::Delete(observed) => R::observed_key(observed),
        }
    }
}

impl<R: Resource> fmt::Display for Change<'_, R> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let key = self.key();
        match self {
            Self::Create(_) => write!(formatter, "+ {} {key}", R::NAME),
            Self::Update { fields, .. } => {
                write!(formatter, "~ {} {key}: {}", R::NAME, fields.join(", "))
            }
            Self::Delete(_) => write!(formatter, "- {} {key}", R::NAME),
        }
    }
}

/// Returns the changes that bring the observed objects to the declared ones: creations and updates
/// in declared order, then deletions in key order.
pub(crate) fn plan<'a, R: Resource>(
    declared: &'a [R::Declared],
    observed: &'a [R::Observed],
) -> Result<Vec<Change<'a, R>>> {
    let held: BTreeMap<R::Key, &R::Observed> = observed
        .iter()
        .filter(|object| R::owned(object))
        .map(|object| (R::observed_key(object), object))
        .collect();
    let mut keys = BTreeSet::new();
    let mut changes = Vec::new();
    for object in declared {
        let key = R::declared_key(object);
        if !keys.insert(key.clone()) {
            return Err(Error::Duplicate {
                kind: R::NAME,
                key: key.to_string(),
            });
        }
        match held.get(&key) {
            None => changes.push(Change::Create(object)),
            Some(&current) if R::UPDATE => {
                let fields = R::drift(object, current)?;
                if !fields.is_empty() {
                    changes.push(Change::Update {
                        declared: object,
                        observed: current,
                        fields,
                    });
                }
            }
            Some(_) => {}
        }
    }
    if R::PRUNE {
        changes.extend(
            held.into_iter()
                .filter(|(key, _)| !keys.contains(key))
                .map(|(_, object)| Change::Delete(object)),
        );
    }
    Ok(changes)
}

/// Returns whether every field of `declared` equals that field of `observed`, recursively. Arrays
/// match in length and element by element; fields only the API holds are ignored.
pub(crate) fn subset(declared: &Value, observed: &Value) -> bool {
    match (declared, observed) {
        (Value::Object(declared), Value::Object(observed)) => declared
            .iter()
            .all(|(key, value)| subset(value, observed.get(key).unwrap_or(&Value::Null))),
        (Value::Array(declared), Value::Array(observed)) => {
            declared.len() == observed.len()
                && declared
                    .iter()
                    .zip(observed)
                    .all(|(declared, observed)| subset(declared, observed))
        }
        (declared, observed) => declared == observed,
    }
}

/// Returns the top-level fields of `declared` whose values `observed` lacks. A declared value
/// other than an object differs as a whole, named `value`.
pub(crate) fn changes(declared: &Value, observed: &Value) -> Vec<String> {
    if let Value::Object(fields) = declared {
        fields
            .iter()
            .filter(|(key, value)| {
                !subset(value, observed.get(key.as_str()).unwrap_or(&Value::Null))
            })
            .map(|(key, _)| key.clone())
            .collect()
    } else if subset(declared, observed) {
        Vec::new()
    } else {
        vec![String::from("value")]
    }
}

#[cfg(test)]
mod tests {
    use serde::Serialize;
    use serde_json::json;

    use super::{Change, Resource, changes, plan, subset};
    use crate::Error;

    #[derive(Serialize)]
    struct Thing {
        name: &'static str,
        value: u32,
    }

    #[derive(Serialize)]
    struct Held {
        id: u32,
        name: &'static str,
        value: u32,
    }

    struct Things;

    impl Resource for Things {
        const NAME: &'static str = "thing";
        const PRUNE: bool = true;
        type Key = &'static str;
        type Declared = Thing;
        type Observed = Held;

        fn declared_key(declared: &Thing) -> &'static str {
            declared.name
        }

        fn observed_key(observed: &Held) -> &'static str {
            observed.name
        }
    }

    /// A kind fixed at creation, which an undeclared object leaves in place.
    struct Fixed;

    impl Resource for Fixed {
        const NAME: &'static str = "fixed";
        const UPDATE: bool = false;
        type Key = &'static str;
        type Declared = Thing;
        type Observed = Held;

        fn declared_key(declared: &Thing) -> &'static str {
            declared.name
        }

        fn observed_key(observed: &Held) -> &'static str {
            observed.name
        }
    }

    fn thing(name: &'static str, value: u32) -> Thing {
        Thing { name, value }
    }

    fn held(id: u32, name: &'static str, value: u32) -> Held {
        Held { id, name, value }
    }

    fn lines<R: Resource>(changes: &[Change<'_, R>]) -> Vec<String> {
        changes.iter().map(ToString::to_string).collect()
    }

    #[test]
    fn a_declaration_is_a_subset_of_an_object_with_more_fields() {
        assert!(subset(
            &json!({"a": 1, "b": {"c": [1, {"d": 2}]}}),
            &json!({"a": 1, "b": {"c": [1, {"d": 2, "e": 3}]}, "f": 4}),
        ));
    }

    #[test]
    fn a_differing_value_a_missing_field_and_a_longer_array_break_the_subset() {
        assert!(!subset(&json!({"a": 1}), &json!({"a": 2})));
        assert!(!subset(&json!({"a": 1}), &json!({})));
        assert!(!subset(&json!([1]), &json!([1, 2])));
        assert!(!subset(
            &json!({"a": [{"b": 1}]}),
            &json!({"a": [{"b": 2}]})
        ));
    }

    #[test]
    fn changes_name_the_differing_top_level_fields() {
        assert_eq!(
            changes(
                &json!({"a": 1, "b": 2, "c": {"d": 3}}),
                &json!({"a": 1, "b": 3, "c": {"d": 3, "e": 4}})
            ),
            ["b"]
        );
        assert_eq!(changes(&json!(1), &json!(2)), ["value"]);
        assert!(changes(&json!(1), &json!(1)).is_empty());
    }

    #[test]
    fn a_plan_creates_the_missing_updates_the_drifted_and_prunes_the_undeclared() {
        let declared = [thing("a", 1), thing("b", 2), thing("c", 3)];
        let observed = [held(1, "a", 1), held(2, "b", 0), held(4, "d", 4)];
        let plan = plan::<Things>(&declared, &observed).unwrap();
        assert_eq!(lines(&plan), ["~ thing b: value", "+ thing c", "- thing d"]);
        assert!(matches!(
            plan[0],
            Change::Update { observed, .. } if observed.id == 2
        ));
    }

    #[test]
    fn a_satisfied_declaration_plans_nothing() {
        let declared = [thing("a", 1)];
        let observed = [held(1, "a", 1)];
        assert!(plan::<Things>(&declared, &observed).unwrap().is_empty());
    }

    #[test]
    fn a_kind_fixed_at_creation_neither_updates_nor_prunes() {
        let declared = [thing("a", 1), thing("c", 3)];
        let observed = [held(1, "a", 0), held(4, "d", 4)];
        let plan = plan::<Fixed>(&declared, &observed).unwrap();
        assert_eq!(lines(&plan), ["+ fixed c"]);
    }

    #[test]
    fn a_key_declared_twice_is_refused() {
        let declared = [thing("a", 1), thing("a", 2)];
        assert!(matches!(
            plan::<Things>(&declared, &[]),
            Err(Error::Duplicate { kind: "thing", key }) if key == "a"
        ));
    }
}
