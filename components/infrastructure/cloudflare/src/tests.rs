//! The plan of a zone, over the canonical locket and any zone.

use locket::schema::test::{HOSTNAME, declaration};
use proptest::collection::{btree_map, btree_set};
use proptest::prelude::*;

use super::*;

const MARK: &str = "locket mark";

/// Returns the set of the addresses `values` of `www.example.org`.
fn set(values: BTreeSet<String>) -> Set {
    Set {
        name: "www.example.org".to_owned(),
        kind: Kind::A,
        values,
    }
}

/// Performs `write` on `records`, each value by its id, as Cloudflare does.
fn perform(records: &mut BTreeMap<String, String>, write: &Write) {
    let content = || {
        let body = write.body.as_ref().expect("a body");
        assert_eq!(body["comment"], MARK);
        body["content"].as_str().expect("the content").to_owned()
    };
    match (&write.method, write.path.as_slice()) {
        (&Method::POST, [_]) => drop(records.insert(format!("new {}", content()), content())),
        (&Method::PATCH, [_, id]) => drop(records.insert(id.clone(), content())),
        (&Method::DELETE, [_, id]) => drop(records.remove(id)),
        write => panic!("{write:?}"),
    }
}

fn value() -> impl Strategy<Value = String> {
    (1u8..6).prop_map(|last| format!("192.0.2.{last}"))
}

proptest! {
    #[test]
    fn the_writes_of_a_set_leave_the_values_that_are_wanted_and_a_second_plan_has_none(
        wanted in btree_set(value(), 0..5),
        found in btree_set(value(), 0..5),
    ) {
        let mut records_: BTreeMap<String, String> =
            found.iter().map(|value| (format!("id {value}"), value.clone())).collect();
        let state = |records: &BTreeMap<String, String>| State::Records {
            values: records.values().cloned().collect(),
            ids: records.keys().cloned().collect(),
        };
        let writes = records(&set(wanted.clone()), Some(&state(&records_)), MARK);
        // No more writes than the larger difference: an address is changed in place.
        let (missing, extra) = (wanted.difference(&found), found.difference(&wanted));
        prop_assert_eq!(writes.len(), missing.count().max(extra.count()));
        for write in &writes {
            perform(&mut records_, write);
        }
        let left: BTreeSet<String> = records_.values().cloned().collect();
        prop_assert_eq!(&left, &wanted);
        prop_assert!(records(&set(wanted), Some(&state(&records_)), MARK).is_empty());
    }

    #[test]
    fn a_field_that_the_file_leaves_out_is_neither_changed_nor_sent(
        found in btree_map("[a-d]", 0u8..3, 0..4),
        wanted in btree_map("[a-d]", 0u8..3, 0..4),
    ) {
        let fields = |fields: &BTreeMap<String, u8>| -> Map<String, Value> {
            fields.iter().map(|(field, value)| (field.clone(), json!(value))).collect()
        };
        let zone = Zone {
            settings: Settings { bot_management: fields(&wanted), ..Settings::default() },
            ..Zone::default()
        };
        let things: Things<State> =
            [(BOTS.to_owned(), Found::ours(State::Fields(fields(&found))))].into();
        let plan = Cloudflare::plan(&zone, &things);
        let mut differing = wanted.clone();
        differing.retain(|field, value| found.get(field) != Some(value));
        let sent = plan.first().map(|change| {
            let steps = change.steps.as_ref().expect("steps");
            steps[0].body.clone().expect("a body")
        });
        let expected = (!differing.is_empty()).then(|| Value::Object(fields(&differing)));
        prop_assert_eq!(sent, expected);
    }
}

#[test]
fn a_name_that_changes_from_an_alias_to_an_address_loses_the_alias_first() {
    let wanted = set(["192.0.2.1".to_owned()].into());
    let zone = Zone {
        records: [(thing("www.example.org", "A"), wanted)].into(),
        ..Zone::default()
    };
    let alias = State::Records {
        values: vec!["example.org".to_owned()],
        ids: vec!["r1".to_owned()],
    };
    let found = [(thing("www.example.org", "CNAME"), Found::ours(alias))].into();
    let plan = Cloudflare::plan(&zone, &found);
    let things: Vec<&str> = plan.iter().map(|change| change.thing.as_str()).collect();
    assert_eq!(
        things,
        ["record www.example.org CNAME", "record www.example.org A"]
    );
}

#[test]
fn an_address_at_a_name_that_has_someone_elses_alias_is_refused_in_the_plan() {
    let zone = Zone {
        records: [(
            thing("www.example.org", "A"),
            set(["192.0.2.1".to_owned()].into()),
        )]
        .into(),
        ..Zone::default()
    };
    let alias = State::Records {
        values: vec!["example.org".to_owned()],
        ids: vec!["r1".to_owned()],
    };
    let refused = |found: Found<State>| {
        let found = [(thing("www.example.org", "CNAME"), found)].into();
        let plan = Cloudflare::plan(&zone, &found);
        let change = plan
            .iter()
            .find(|change| change.thing == "record www.example.org A");
        change.expect("the address").steps.is_err()
    };
    assert!(refused(Found::theirs(alias.clone())));
    assert!(!refused(Found::ours(alias)));
}

#[test]
fn a_text_that_someone_else_wrote_is_neither_deleted_nor_written_again() {
    let text = |value: &str| Set {
        kind: Kind::Txt,
        ..set([value.to_owned()].into())
    };
    let name = thing("www.example.org", "TXT");
    let state = State::Records {
        values: vec!["verified".to_owned()],
        ids: vec!["r1".to_owned()],
    };
    let found = [(dns::other(&name), Found::theirs(state))].into();
    let steps = |value: &str| -> Vec<Method> {
        let zone = Zone {
            records: [(name.clone(), text(value))].into(),
            ..Zone::default()
        };
        let plan = Cloudflare::plan(&zone, &found);
        let ours = plan.into_iter().filter(|change| change.thing == name);
        let steps = ours.flat_map(|change| change.steps.expect("steps"));
        steps.map(|step| step.method).collect()
    };
    assert!(steps("verified").is_empty());
    assert_eq!(steps("v=spf1 -all"), [Method::POST]);
}

#[test]
fn a_record_is_made_in_the_zone_with_the_longest_name_that_its_own_ends_with() {
    let mut declaration = declaration();
    let empty = || "{}".to_owned();
    let accounts = [("example.org", empty()), ("mail.example.org", empty())];
    let accounts = accounts
        .map(|(name, settings)| (name.to_owned(), settings))
        .into();
    declaration.accounts = [(Cloudflare::NAME, accounts)].into();
    let served = ["example.org", "in.mail.example.org"]
        .map(str::to_owned)
        .into();
    let addresses = ["192.0.2.1".parse().expect("an address")].into();
    let zones = zones(&declaration, &served, &addresses, MARK).expect("the zones");
    let names = |zone: &str| {
        zones[zone]
            .records
            .values()
            .map(|set| set.name.as_str())
            .collect()
    };
    let (outer, inner): (Vec<&str>, Vec<&str>) = (names("example.org"), names("mail.example.org"));
    assert!(
        outer.contains(&"example.org") && !outer.contains(&"in.mail.example.org"),
        "{outer:?}"
    );
    assert_eq!(inner, ["in.mail.example.org"]);
}

#[test]
fn a_name_in_no_zone_is_refused() {
    let mut declaration = declaration();
    declaration.accounts.clear();
    let served = [HOSTNAME.to_string()].into();
    let addresses = ["192.0.2.1".parse().expect("an address")].into();
    let refused = zones(&declaration, &served, &addresses, MARK);
    assert!(matches!(refused, Err(Error::Reject(why)) if why.contains(HOSTNAME.as_str())));
}
