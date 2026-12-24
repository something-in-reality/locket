//! The plan of an owner.

use controller::test::plans_once;
use proptest::prelude::*;
use proptest::sample::select;

use super::*;

/// Returns the fields of the object `fields`.
fn fields(fields: &Value) -> Fields {
    fields.as_object().cloned().expect("an object")
}

/// Performs `step` on the repository `has`.
fn perform(has: &mut Option<Fields>, step: &Step) {
    match step {
        Step::Create(_) => {
            assert_eq!(*has, None, "it exists");
            *has = Some(fields(&json!({
                "description": "", "visibility": "private", "has_wiki": true, "archived": false,
                "marked": false,
            })));
        }
        Step::Change(change) => {
            let has = has.as_mut().expect("it exists");
            assert_eq!(has[ARCHIVED], json!(change.unarchive));
            assert_eq!(has[MARKED], json!(!change.mark));
            has.extend(change.fields.clone());
            has.extend([(MARKED.to_owned(), json!(true))]);
            has.extend(archived(change.archive));
        }
        step => panic!("{step:?} is no step to a repository that is wanted"),
    }
}

fn any_repository() -> impl Strategy<Value = Fields> {
    let description = select(vec!["", "old", "new"]);
    let visibility = select(vec!["public", "private"]);
    let flags = any::<[bool; 3]>();
    (description, visibility, flags).prop_map(|(description, visibility, flags)| {
        let [wiki, archived, marked] = flags;
        fields(&json!({
            "description": description, "visibility": visibility, "has_wiki": wiki,
            "archived": archived, "marked": marked,
        }))
    })
}

proptest! {
    #[test]
    fn the_steps_of_a_repository_leave_what_is_wanted(
        mut has in prop::option::of(any_repository()),
        mut wanted in any_repository(),
    ) {
        wanted.insert(MARKED.to_owned(), json!(true));
        let stays = |fields: &Fields| [ARCHIVED, MARKED].iter().all(|it| fields[*it] == json!(true));
        let kept = has.as_ref().filter(|has| stays(has) && stays(&wanted)).cloned();
        let resource = |fields: Fields| ("repository site".to_owned(), fields);
        let found = has.clone().map(resource).into_iter();
        let found = found.map(|(name, fields)| (name, Found::ours(fields))).collect();
        plans_once::<Github>(&[resource(wanted.clone())].into_iter().collect(), &found);
        for step in repository("site", has.as_ref(), &wanted) {
            perform(&mut has, &step);
        }
        prop_assert_eq!(has.as_ref(), Some(&kept.unwrap_or_else(|| wanted.clone())));
    }
}

#[test]
fn a_repository_that_the_files_no_longer_name_is_deleted_by_name() {
    let found = [("repository old".to_owned(), Found::ours(Fields::new()))].into();
    let [change] = <[_; 1]>::try_from(Github::plan(&Owner::new(), &found)).expect("one change");
    assert_eq!(change.steps, Ok(vec![Step::Delete("old".to_owned())]));
    assert!(change.loses.is_some());
}

#[test]
fn the_members_are_one_list_and_whoever_it_lacks_is_removed_by_name() {
    let found = fields(&json!({ "User": "member", "stranger": "admin" }));
    let wanted = fields(&json!({ "user": "admin", "new": "member" }));
    let found = spelled(found, &wanted);
    let there = [(MEMBERS.to_owned(), Found::ours(found.clone()))].into();
    plans_once::<Github>(&[(MEMBERS.to_owned(), wanted.clone())].into(), &there);
    let change = members(&found, &wanted).expect("a change");
    let steps = [
        Step::Admit("new".to_owned(), json!("member")),
        Step::Admit("user".to_owned(), json!("admin")),
        Step::Remove("stranger".to_owned()),
    ];
    assert_eq!(change.steps, Ok(steps.into()));
    assert_eq!(change.loses.as_deref(), Some("the access of `stranger`"));
}

#[test]
fn a_repository_that_was_renamed_is_not_made_again() {
    let now = |full_name: &str| {
        let found = json!({ "full_name": full_name, "archived": false });
        renamed(&found, "example", "old")
    };
    assert_eq!(now("Example/Old"), None);
    let found = now("example/new").expect("it has another name");
    let new = ("repository new".to_owned(), Found::ours(Fields::new()));
    let resources = [("repository old".to_owned(), Found::ours(found)), new].into();
    let wanted = [("repository old".to_owned(), Fields::new())].into();
    let [change] = <[_; 1]>::try_from(Github::plan(&wanted, &resources)).expect("one change");
    let why = "it was renamed to `example/new` on GitHub: name it so in the files";
    assert_eq!(change.steps, Err(why.to_owned()));
}

#[test]
fn a_text_that_is_not_set_reads_as_empty_and_a_field_that_is_missing_is_left_out() {
    let read = read(&json!({ "blog": null, "id": 7 }), ["blog", "name"]);
    assert_eq!(read, fields(&json!({ "blog": "" })));
}
