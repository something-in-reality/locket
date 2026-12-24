//! The plan of an owner.

use proptest::prelude::*;
use proptest::sample::select;

use super::*;

/// Returns the fields of the object `fields`.
fn fields(fields: &Value) -> Fields {
    fields.as_object().cloned().expect("an object")
}

/// Returns `names` as resources that the locket made, each with `fields`.
fn made(names: &[&str], fields: &Fields) -> Resources<Fields> {
    let made = names
        .iter()
        .map(|&name| (name.to_owned(), Found::ours(fields.clone())));
    made.collect()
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
        Step::Send(Method::PATCH, _, Some(body)) => {
            let has = has.as_mut().expect("it exists");
            let archived = has[ARCHIVED] == json!(true);
            assert!(
                !archived || *body == fields(&json!({ "archived": false })),
                "{body:?}"
            );
            has.extend(body.clone());
        }
        step => panic!("{step:?} is no step to a repository that is wanted"),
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
        let stays = |fields: &Fields| fields[ARCHIVED] == json!(true);
        let kept = has.as_ref().filter(|has| stays(has) && stays(&wanted)).cloned();
        for step in repository("site", has.as_ref(), &wanted) {
            perform(&mut has, &step);
        }
        prop_assert_eq!(has.as_ref(), Some(&kept.unwrap_or_else(|| wanted.clone())));
        prop_assert!(repository("site", has.as_ref(), &wanted).is_empty());
    }
}

#[test]
fn what_the_file_no_longer_names_is_deleted_and_a_repository_says_what_it_loses() {
    let found = made(&["member user", "repository old"], &fields(&json!({})));
    let changes = |owner: Owner| {
        let plan = Github::plan(&owner, &found).into_iter();
        let changes = plan.map(|change| (change.resource, change.steps, change.loses.is_some()));
        changes.collect::<Vec<_>>()
    };
    let deleted = |name: &str, loses| {
        let delete = Step::Send(Method::DELETE, name.to_owned(), None);
        (name.to_owned(), Ok(vec![delete]), loses)
    };
    let dismissed = deleted("member user", false);
    let deleted = deleted("repository old", true);
    assert_eq!(changes(Owner::default()), [dismissed.clone(), deleted]);
    let kept = [("repository old".to_owned(), Fields::new())].into();
    assert_eq!(changes(kept), [dismissed]);
}

#[test]
fn a_repository_that_was_renamed_is_not_made_again() {
    let now = |full_name: &str| {
        let found = json!({ "full_name": full_name, "archived": false });
        renamed(&found, "example", "old")
    };
    assert_eq!(now("Example/Old"), None);
    let found = now("example/new").expect("it has another name");
    let resources = [("repository old".to_owned(), Found::unmarked(found))].into();
    let wanted = [("repository old".to_owned(), Fields::new())].into();
    let [change] = <[_; 1]>::try_from(Github::plan(&wanted, &resources)).expect("one change");
    let why = "it was renamed to `example/new` on GitHub: name it so in the files";
    assert_eq!(change.steps, Err(why.to_owned()));
}

#[test]
fn a_name_that_the_file_spells_otherwise_is_no_other_name() {
    let known = ["member user", "repository Site", "repository old"];
    let known = known.map(str::to_owned).into();
    let wanted = [("repository site".to_owned(), Fields::new())].into();
    let expected = ["repository site", "member user", "repository old"];
    assert_eq!(names(&wanted, &known), expected);
}

#[test]
fn a_text_that_is_not_set_reads_as_empty_and_a_field_that_is_missing_is_left_out() {
    let read = read(&json!({ "blog": null, "id": 7 }), ["blog", "name"]);
    assert_eq!(read, fields(&json!({ "blog": "" })));
}
