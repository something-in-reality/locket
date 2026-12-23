//! The plan of a zone.

use locket::schema::declaration::Declaration;
use proptest::collection::{btree_map, btree_set};
use proptest::prelude::*;

use super::*;

const MARK: &str = "locket mark";
const NAME: &str = "www.example.org";

/// Returns a zone where the records of [`NAME`] of type `kind` have `values`.
fn zone(kind: Kind, values: impl IntoIterator<Item = String>) -> Zone {
    let set = Set {
        name: NAME.to_owned(),
        kind,
        values: values.into_iter().collect(),
    };
    Zone {
        mark: MARK.to_owned(),
        records: [(thing(NAME, kind.as_str()), set)].into(),
        ..Zone::default()
    }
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
            let found = [(thing(NAME, "A"), Found::ours(state(has)))].into();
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
    let alias = state(&[("r1".to_owned(), "example.org".to_owned())].into());
    let found = [(thing(NAME, "CNAME"), Found::ours(alias))].into();
    let plan = Cloudflare::plan(&zone(Kind::A, ["192.0.2.1".to_owned()]), &found);
    let things: Vec<String> = plan.into_iter().map(|change| change.thing).collect();
    assert_eq!(things, [thing(NAME, "CNAME"), thing(NAME, "A")]);
}

#[test]
fn a_text_that_someone_else_wrote_is_neither_deleted_nor_written_again() {
    let theirs = state(&[("r1".to_owned(), "verified".to_owned())].into());
    let found = [(dns::other(&thing(NAME, "TXT")), Found::theirs(theirs))].into();
    let steps = |text: &str| -> Vec<Method> {
        let plan = Cloudflare::plan(&zone(Kind::Txt, [text.to_owned()]), &found).into_iter();
        let ours = plan.filter(|change| change.thing == thing(NAME, "TXT"));
        let steps = ours.flat_map(|change| change.steps.expect("steps"));
        steps.map(|step| step.method).collect()
    };
    assert!(steps("verified").is_empty());
    assert_eq!(steps("v=spf1 -all"), [Method::POST]);
}

#[test]
fn a_record_is_made_in_the_zone_with_the_longest_name_that_its_own_ends_with() {
    let mut declaration = Declaration::default();
    let accounts = ["example.org", "mail.example.org"];
    let accounts = accounts.map(|name| (name.to_owned(), "{}".to_owned()));
    declaration.accounts = [(Cloudflare::NAME, accounts.into())].into();
    let zones = |name: &str| -> Result<Vec<String>> {
        let addresses = ["192.0.2.1".parse().expect("an address")].into();
        let zones = zones(&declaration, &[name.to_owned()].into(), &addresses, MARK)?;
        let made = |(_, zone): &(String, Zone)| zone.records.contains_key(&thing(name, "A"));
        Ok(zones
            .into_iter()
            .filter(made)
            .map(|(zone, _)| zone)
            .collect())
    };
    let zone = |name: &str| Ok(vec![name.to_owned()]);
    assert_eq!(zones("example.org"), zone("example.org"));
    assert_eq!(zones("in.mail.example.org"), zone("mail.example.org"));
    assert_eq!(zones("voicemail.example.org"), zone("example.org"));
    assert!(matches!(zones("example.net"), Err(Error::Reject(_))));
}
