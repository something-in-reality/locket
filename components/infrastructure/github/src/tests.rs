//! The plan of an owner.

use proptest::prelude::*;
use proptest::sample::select;

use super::*;

/// Returns the fields of the object `fields`.
fn fields(fields: &Value) -> Fields {
    fields.as_object().cloned().expect("an object")
}

/// Returns the owner `acme` that the file `settings` configures.
fn owner(settings: Value) -> Owner {
    Owner::new(
        "acme",
        serde_json::from_value(settings).expect("the settings"),
    )
}

/// Performs `step` on the repository `has`, as GitHub does: one that is archived takes no change but
/// that it no longer is.
fn perform(has: &mut Option<Fields>, step: &Step) {
    match step {
        Step::Create(_) => {
            assert_eq!(*has, None, "it exists");
            *has = Some(fields(&json!({
                "description": "", "visibility": "private", "has_wiki": true, "archived": false,
            })));
        }
        Step::Write(write) => {
            assert_eq!(write.method, Method::PATCH);
            let has = has.as_mut().expect("it exists");
            let body = fields(write.body.as_ref().expect("a body"));
            let archived = has[ARCHIVED] == json!(true);
            assert!(
                !archived || body == fields(&json!({ "archived": false })),
                "{body:?}"
            );
            has.extend(body);
        }
    }
}

fn any_repository() -> impl Strategy<Value = Fields> {
    let description = select(vec!["", "old", "new"]);
    let visibility = select(vec!["public", "private"]);
    (description, visibility, any::<bool>(), any::<bool>()).prop_map(
        |(description, visibility, wiki, archived)| {
            fields(&json!({
                "description": description, "visibility": visibility, "has_wiki": wiki,
                "archived": archived,
            }))
        },
    )
}

proptest! {
    #[test]
    fn the_steps_of_a_repository_leave_what_is_wanted_and_a_second_plan_has_none(
        mut has in prop::option::of(any_repository()),
        wanted in any_repository(),
    ) {
        let path = ["repos", "acme", "site"];
        let stays = |fields: &Fields| fields[ARCHIVED] == json!(true);
        let kept = has.as_ref().filter(|has| stays(has) && stays(&wanted)).cloned();
        for step in repository(&path, has.as_ref(), &wanted) {
            perform(&mut has, &step);
        }
        prop_assert_eq!(has.as_ref(), Some(&kept.unwrap_or_else(|| wanted.clone())));
        prop_assert!(repository(&path, has.as_ref(), &wanted).is_empty());
    }
}

#[test]
fn a_repositorys_own_fields_are_over_the_shared_ones() {
    let owner = owner(json!({
        "repository": { "visibility": "private", "has_wiki": false },
        "repositories": { "site": { "visibility": "public" } },
    }));
    let expected = json!({ "visibility": "public", "has_wiki": false, "archived": false });
    assert_eq!(
        owner.repositories.expect("repositories")["site"],
        fields(&expected)
    );
}

#[test]
fn a_table_that_the_file_leaves_out_is_left_alone() {
    let role = Found::ours(fields(&json!({ "role": "member" })));
    let found = [("member bob", role.clone()), ("repository old", role)];
    let found: Things<Fields> = found.map(|(thing, found)| (thing.to_owned(), found)).into();
    assert!(Github::plan(&owner(json!({})), &found).is_empty());
    assert!(Github::plan(&Owner::default(), &found).is_empty());
    let plan = Github::plan(&owner(json!({ "members": {} })), &found);
    let things: Vec<&str> = plan.iter().map(|change| change.thing.as_str()).collect();
    assert_eq!(things, ["member bob"]);
}

#[test]
fn a_text_that_is_not_set_reads_as_empty_and_a_field_that_is_missing_is_left_out() {
    let read = read(&json!({ "blog": null, "id": 7 }), ["blog", "name"]);
    assert_eq!(read, fields(&json!({ "blog": "" })));
}
