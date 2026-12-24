//! The plan of a zone.

use proptest::collection::{btree_map, btree_set};
use proptest::prelude::*;

use super::*;

const MARK: &str = "locket mark";
const NAME: &str = "www.example.org";
const BOTS: &str = "bot-management";

/// Returns a zone where the records of [`NAME`] of type `kind` have `values`.
fn zone(kind: Kind, values: impl IntoIterator<Item = String>) -> Zone {
    let set = Set {
        name: NAME.to_owned(),
        kind,
        values: values.into_iter().collect(),
        mark: MARK.to_owned(),
    };
    [(resource(NAME, kind.as_str()), Wanted::Records(set))].into()
}

/// Returns `records`, each value by its id, as they are found.
fn state(records: &BTreeMap<String, String>) -> State {
    State::Records {
        values: records.values().cloned().collect(),
        ids: records.keys().cloned().collect(),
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
    fn records_change_in_place_to_what_is_wanted(
        wanted in btree_set(value(), 0..5),
        found in btree_set(value(), 0..5),
    ) {
        let mut has: BTreeMap<String, String> =
            found.iter().map(|value| (format!("id {value}"), value.clone())).collect();
        let zone = zone(Kind::A, wanted.clone());
        let writes = |has: &BTreeMap<String, String>| -> Vec<Write> {
            let found = [(resource(NAME, "A"), Found::ours(state(has)))].into();
            let changes = Cloudflare::plan(&zone, &found).into_iter();
            changes.flat_map(|change| change.steps.expect("steps")).collect()
        };
        let planned = writes(&has);
        let (missing, extra) = (wanted.difference(&found), found.difference(&wanted));
        prop_assert_eq!(planned.len(), missing.count().max(extra.count()));
        for write in &planned {
            perform(&mut has, write);
        }
        prop_assert_eq!(has.values().cloned().collect::<BTreeSet<_>>(), wanted);
        prop_assert!(writes(&has).is_empty());
    }

    #[test]
    fn a_field_that_the_file_leaves_out_is_neither_changed_nor_sent(
        found in btree_map("[a-d]", 0u8..3, 0..4),
        wanted in btree_map("[a-d]", 0u8..3, 0..4),
    ) {
        let fields = |fields: &BTreeMap<String, u8>| -> Map<String, Value> {
            fields.iter().map(|(field, value)| (field.clone(), json!(value))).collect()
        };
        let zone = [(BOTS.to_owned(), Wanted::Fields(fields(&wanted)))].into();
        let resources: Resources<State> =
            [(BOTS.to_owned(), Found::ours(State::Fields(fields(&found))))].into();
        let plan = Cloudflare::plan(&zone, &resources);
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
    let alias = state(&[("r1".to_owned(), "example.org".to_owned())].into());
    let found = [(resource(NAME, "CNAME"), Found::ours(alias))].into();
    let plan = Cloudflare::plan(&zone(Kind::A, ["192.0.2.1".to_owned()]), &found);
    let resources: Vec<String> = plan.into_iter().map(|change| change.resource).collect();
    assert_eq!(resources, [resource(NAME, "CNAME"), resource(NAME, "A")]);
}

#[test]
fn a_text_that_someone_else_wrote_is_neither_deleted_nor_written_again() {
    let theirs = state(&[("r1".to_owned(), "verified".to_owned())].into());
    let found = [(dns::other(&resource(NAME, "TXT")), Found::theirs(theirs))].into();
    let steps = |text: &str| -> Vec<Method> {
        let plan = Cloudflare::plan(&zone(Kind::Txt, [text.to_owned()]), &found).into_iter();
        let ours = plan.filter(|change| change.resource == resource(NAME, "TXT"));
        let steps = ours.flat_map(|change| change.steps.expect("steps"));
        steps.map(|step| step.method).collect()
    };
    assert!(steps("verified").is_empty());
    assert_eq!(steps("v=spf1 -all"), [Method::POST]);
}

#[test]
fn a_name_that_points_at_a_host_has_a_record_of_each_type_of_its_addresses() {
    let host = Name::from_static("cloud");
    let addresses =
        ["192.0.2.1", "2001:db8::7"].map(|address| address.parse().expect("an address"));
    let resources = [
        (format!("address {NAME}"), r#""cloud""#.to_owned()),
        (format!("record {NAME} TXT"), r#"["a", "b"]"#.to_owned()),
        ("setting ssl".to_owned(), r#""strict""#.to_owned()),
    ];
    let zone = wanted(&resources.into(), &[(host, addresses.into())].into(), MARK);
    let shown = |(name, wanted): (String, Wanted)| match wanted {
        Wanted::Records(set) => (name, json!(set.values)),
        Wanted::Fields(fields) => (name, Value::Object(fields)),
    };
    let zone: Vec<_> = zone.expect("a zone").into_iter().map(shown).collect();
    let expected = [
        (resource(NAME, "A"), json!(["192.0.2.1"])),
        (resource(NAME, "AAAA"), json!(["2001:db8::7"])),
        (resource(NAME, "TXT"), json!(["a", "b"])),
        ("setting ssl".to_owned(), json!({ "value": "strict" })),
    ];
    assert_eq!(zone, expected);
}
