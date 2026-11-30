//! The decision, replayed: a declaration, a recorded `provision` topic, and a table of what the
//! providers hold, through `Declaration::declared` and `Plan::new`, for every row of the decision.

use std::collections::{BTreeMap, BTreeSet};

use identity::{Format as _, Name};
use log::{Offset, Record};
use provision::{
    Action, Change, Declaration, Failure, Held, Kind, Listed, Outcome, Plan, Provider, Provision,
    Provisions, Resource, Source, State, cloudflare, google, google_workspace,
};

/// The cluster `012`'s id.
fn cluster() -> identity::Id<identity::Cluster> {
    "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        .parse()
        .expect("an id")
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// The mark every resource the cluster creates bears.
fn mark() -> String {
    let id = cluster();
    format!(
        "belmont {}",
        data_encoding::BASE32_NOPAD
            .encode(id.as_bytes())
            .to_lowercase()
    )
}

const AUTHOR: &str = "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98";

/// The declaration of `cloud` in `zone`, with a public name, and its two accounts.
fn declaration(zone: &str) -> Declaration {
    let instance = toml::from_str(&format!(
        "google = {{ machine-type = \"e2-micro\", zone = \"{zone}\", boot-disk-size = 30, \
         hostname = \"cloud.012.dev\" }}"
    ))
    .expect("an instance");
    Declaration::new(
        &name("012"),
        cluster(),
        [
            Source {
                provider: "google",
                account: "012",
                default: "project = \"belmont-012\"",
                files: BTreeMap::new(),
            },
            Source {
                provider: "cloudflare",
                account: "012.dev",
                default: "",
                files: BTreeMap::new(),
            },
        ],
        BTreeMap::from([(name("cloud"), instance)]),
    )
    .expect("the declaration")
}

fn google(kind: google::Kind) -> Resource {
    Resource {
        account: String::from("012"),
        kind: Kind::Google(kind),
    }
}

fn instance() -> Resource {
    google(google::Kind::Instance {
        name: "belmont-012-cloud".into(),
    })
}

fn address() -> Resource {
    google(google::Kind::Address {
        region: "us-west1".into(),
        name: "belmont-012-cloud".into(),
    })
}

fn firewall() -> Resource {
    google(google::Kind::Firewall {
        name: "belmont-012-cloud".into(),
    })
}

fn record() -> Resource {
    Resource {
        account: String::from("012.dev"),
        kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
            r#type: "A".into(),
            name: "cloud.012.dev".into(),
            content: None,
        }),
    }
}

/// What the providers hold of `cloud` as created in `zone`, each with the cluster's id.
fn held(zone: &str, machine_type: &str) -> Vec<(Resource, Listed)> {
    let listed = |resource: &Resource, id: &str, fields: &[(&str, &str)]| Listed {
        kind: resource.kind.clone(),
        id: id.into(),
        fields: fields
            .iter()
            .map(|(field, value)| ((*field).to_owned(), serde_json::Value::from(*value)))
            .collect(),
        marked: true,
    };
    let mut record_listed = listed(&record(), "14", &[("content", "203.0.113.7")]);
    record_listed.kind = Kind::Cloudflare(cloudflare::Kind::DnsRecord {
        r#type: "A".into(),
        name: "cloud.012.dev".into(),
        content: Some("203.0.113.7".into()),
    });
    vec![
        (
            address(),
            listed(&address(), "11", &[("address", "203.0.113.7")]),
        ),
        (
            instance(),
            listed(
                &instance(),
                "12",
                &[
                    ("machine-type", machine_type),
                    ("zone", zone),
                    ("boot-disk-size", "30"),
                    ("status", "RUNNING"),
                    ("address", "203.0.113.7"),
                ],
            ),
        ),
        (
            firewall(),
            listed(
                &firewall(),
                "13",
                &[("ingress", "all; the host's firewall decides")],
            ),
        ),
        (record(), record_listed),
    ]
}

/// Returns the table of what each account holds of `listed`.
fn table(listed: &[(Resource, Listed)]) -> Held {
    let mut held = Held::from([
        ((Provider::Google, String::from("012")), Ok(Vec::new())),
        (
            (Provider::Cloudflare, String::from("012.dev")),
            Ok(Vec::new()),
        ),
    ]);
    for (resource, listed) in listed {
        let key = (resource.kind.provider(), resource.account.clone());
        held.get_mut(&key)
            .expect("an account")
            .as_mut()
            .expect("read")
            .push(listed.clone());
    }
    held
}

/// Returns the fold of `records`, appended at offsets from 1 by [`AUTHOR`].
fn fold(records: &[(Resource, Action, Option<Outcome>)]) -> Provisions {
    let mut provisions = Provisions::default();
    for (index, (resource, action, outcome)) in records.iter().enumerate() {
        provisions.insert(Record {
            offset: Offset::from(index as u64 + 1),
            time: "2026-11-19T03:09:12Z".parse().expect("a time"),
            author: AUTHOR.parse().expect("an endpoint id"),
            payload: Provision {
                resource: resource.clone(),
                action: *action,
                outcome: outcome.clone(),
            },
        });
    }
    provisions
}

/// Returns the fold in which the cluster owns `cloud`'s four resources as [`held`] lists them.
fn owned() -> Provisions {
    let records: Vec<_> = held("us-west1-b", "e2-micro")
        .into_iter()
        .map(|(resource, listed)| (resource, Action::Create, Some(Outcome::Done(listed.id))))
        .collect();
    fold(&records)
}

/// Returns the plan of `declaration` against `provisions` and `held`, with `replace`, as each
/// resource's subject, word and detail.
fn plan(
    declaration: &Declaration,
    provisions: &Provisions,
    held: &Held,
    replace: &[&str],
) -> Vec<(String, &'static str, String)> {
    let replace: BTreeSet<Name> = replace.iter().map(|host| name(host)).collect();
    let declared = declaration.declared(&replace).expect("declared");
    Plan::new(&declared, provisions, held)
        .entries()
        .iter()
        .map(|entry| (entry.resource.to_string(), entry.word(), entry.detail()))
        .collect()
}

/// Returns the plan's changes alone, by resource.
fn changes(
    declaration: &Declaration,
    provisions: &Provisions,
    held: &Held,
) -> BTreeMap<Resource, Change> {
    let declared = declaration.declared(&BTreeSet::new()).expect("declared");
    Plan::new(&declared, provisions, held)
        .entries()
        .iter()
        .map(|entry| (entry.resource.clone(), entry.change.clone()))
        .collect()
}

// A new addressed host plans four creations in the pass's order, the record's content assigned
// by the address the pass reserves first.
#[test]
fn a_new_host_plans_its_four_resources_in_order() {
    let declaration = declaration("us-west1-b");
    let planned = plan(&declaration, &Provisions::default(), &table(&[]), &[]);
    assert_eq!(
        planned,
        [
            (address().to_string(), "new", String::new()),
            (
                instance().to_string(),
                "new",
                format!(
                    "address: the address of {}, boot-disk-size: 30, machine-type: e2-micro, \
                     status: RUNNING, zone: us-west1-b",
                    address()
                )
            ),
            (
                firewall().to_string(),
                "new",
                String::from("ingress: all; the host's firewall decides")
            ),
            (
                record().to_string(),
                "new",
                format!("content: the address of {}", address())
            ),
        ]
    );
}

// Owned and held as declared is unchanged; a machine type is an update that restarts; a zone
// replaces; `--replace` replaces whatever the fields.
#[test]
fn owned_resources_compare_their_declared_fields() {
    let held = table(&held("us-west1-b", "e2-micro"));
    let unchanged = changes(&declaration("us-west1-b"), &owned(), &held);
    assert!(
        unchanged
            .values()
            .all(|change| *change == Change::Unchanged),
        "{unchanged:?}"
    );

    let held_small = table(&held_with(&[("machine-type", "e2-small")]));
    let planned = plan(&declaration("us-west1-b"), &owned(), &held_small, &[]);
    assert!(planned.contains(&(
        instance().to_string(),
        "changes",
        String::from("machine-type: e2-small -> e2-micro; stops the instance, sets its machine type, and starts it")
    )));

    let planned = plan(&declaration("us-west1-c"), &owned(), &held, &[]);
    assert!(
        planned.contains(&(
            instance().to_string(),
            "changes",
            String::from(
                "zone: us-west1-b -> us-west1-c; deletes the instance and its disk, then creates it"
            )
        )),
        "{planned:?}"
    );

    let replaced = plan(&declaration("us-west1-b"), &owned(), &held, &["cloud"]);
    assert!(replaced.contains(&(
        instance().to_string(),
        "changes",
        String::from("--replace: deletes the instance and its disk, then creates it")
    )));
    let refused = declaration("us-west1-b")
        .declared(&BTreeSet::from([name("dev")]))
        .expect_err("dev has no instance");
    assert!(
        refused.to_string().contains("declares no instance"),
        "{refused}"
    );
}

/// What [`held`] lists, with the instance's `fields` set.
fn held_with(fields: &[(&str, &str)]) -> Vec<(Resource, Listed)> {
    let mut listed = held("us-west1-b", "e2-micro");
    for (field, value) in fields {
        listed[1]
            .1
            .fields
            .insert((*field).to_owned(), serde_json::Value::from(*value));
    }
    listed
}

// An owned resource is matched by its id: a record whose content was edited at the provider is
// a change of content, back to the address; an owned id the provider no longer holds is created
// again, saying so.
#[test]
fn owned_resources_are_matched_by_their_id() {
    let mut listed = held("us-west1-b", "e2-micro");
    listed[3]
        .1
        .fields
        .insert("content".into(), "198.51.100.1".into());
    let planned = plan(&declaration("us-west1-b"), &owned(), &table(&listed), &[]);
    assert!(
        planned.contains(&(
            record().to_string(),
            "changes",
            String::from("content: 198.51.100.1 -> 203.0.113.7")
        )),
        "{planned:?}"
    );

    let without_firewall: Vec<_> = held("us-west1-b", "e2-micro")
        .into_iter()
        .filter(|(resource, _)| *resource != firewall())
        .collect();
    let changed = changes(
        &declaration("us-west1-b"),
        &owned(),
        &table(&without_firewall),
    );
    assert_eq!(
        changed[&firewall()],
        Change::Create {
            gone: Some("13".into())
        }
    );
}

// A pending create is confirmed when the provider holds the resource with the cluster's id, is
// pending when it holds nothing, and is adopted when it holds one without the id.
#[test]
fn a_pending_create_is_confirmed_by_the_clusters_id_or_stops() {
    let pending = fold(&[(firewall(), Action::Create, None)]);
    let all = held("us-west1-b", "e2-micro");
    let changed = changes(&declaration("us-west1-b"), &pending, &table(&all));
    assert_eq!(
        changed[&firewall()],
        Change::Confirm {
            id: "13".into(),
            offset: Offset::from(1)
        }
    );
    let changed = changes(&declaration("us-west1-b"), &pending, &table(&[]));
    assert!(
        matches!(changed[&firewall()], Change::Pending { offset, .. } if offset == Offset::from(1))
    );
    let mut unmarked = all.clone();
    unmarked[2].1.marked = false;
    let changed = changes(&declaration("us-west1-b"), &pending, &table(&unmarked));
    assert_eq!(
        changed[&firewall()],
        Change::Adopt {
            id: "13".into(),
            differences: Vec::new()
        }
    );
}

// Declared and owned by nobody, a resource held with the cluster's id is imported, and one held
// without it is adopted, with the declared fields it differs in.
#[test]
fn an_unowned_resource_at_a_declared_name_is_imported_or_adopted() {
    let all = held("us-west1-b", "e2-micro");
    let changed = changes(
        &declaration("us-west1-b"),
        &Provisions::default(),
        &table(&all),
    );
    assert_eq!(changed[&instance()], Change::Import { id: "12".into() });
    assert_eq!(
        changed[&record()],
        Change::Import { id: "14".into() },
        "the record's content is the held address's"
    );
    let mut unmarked = all;
    unmarked[3].1.marked = false;
    let changed = changes(
        &declaration("us-west1-b"),
        &Provisions::default(),
        &table(&unmarked),
    );
    assert_eq!(
        changed[&record()],
        Change::Adopt {
            id: "14".into(),
            differences: Vec::new()
        }
    );
    unmarked[1].1.marked = false;
    unmarked[1]
        .1
        .fields
        .insert("machine-type".into(), "e2-small".into());
    let planned = plan(
        &declaration("us-west1-b"),
        &Provisions::default(),
        &table(&unmarked),
        &[],
    );
    assert!(
        planned.contains(&(
            instance().to_string(),
            "adopt",
            String::from("12 is held without the cluster's id; machine-type: e2-small -> e2-micro")
        )),
        "{planned:?}"
    );
}

// A host's removal plans its record, firewall, instance and address removed, deletions in
// reverse order; one already gone is forgotten; one the cluster's id marks and the log does not
// name is offered; one unmarked is planned unmanaged, with what it holds, and left alone.
#[test]
fn removals_run_in_reverse_and_an_unmarked_resource_is_unmanaged() {
    let empty = Declaration::new(
        &name("012"),
        cluster(),
        [
            Source {
                provider: "google",
                account: "012",
                default: "project = \"belmont-012\"",
                files: BTreeMap::new(),
            },
            Source {
                provider: "cloudflare",
                account: "012.dev",
                default: "",
                files: BTreeMap::new(),
            },
        ],
        BTreeMap::new(),
    )
    .expect("the declaration");
    let mut listed = held("us-west1-b", "e2-micro");
    listed.retain(|(resource, _)| *resource != firewall());
    let mut stranger = listed[0].clone();
    stranger.0 = google(google::Kind::Address {
        region: "us-west1".into(),
        name: "someone-else".into(),
    });
    stranger.1.kind = stranger.0.kind.clone();
    stranger.1.id = "21".into();
    stranger.1.marked = false;
    let mut orphan = stranger.clone();
    orphan.0 = google(google::Kind::Address {
        region: "us-west1".into(),
        name: "belmont-012-old".into(),
    });
    orphan.1.kind = orphan.0.kind.clone();
    orphan.1.id = "22".into();
    orphan.1.marked = true;
    listed.extend([stranger.clone(), orphan.clone()]);
    let planned = plan(&empty, &owned(), &table(&listed), &[]);
    assert_eq!(
        planned,
        [
            (
                stranger.0.to_string(),
                "unmanaged",
                String::from("address: 203.0.113.7")
            ),
            (record().to_string(), "removed", String::from("deletes it")),
            (
                firewall().to_string(),
                "removed",
                String::from("already gone")
            ),
            (
                instance().to_string(),
                "removed",
                String::from("deletes the instance and its disk")
            ),
            (
                address().to_string(),
                "removed",
                String::from("releases the address")
            ),
            (
                orphan.0.to_string(),
                "removed",
                String::from("bears the cluster's id; the log names no owner")
            ),
        ]
    );
    let declared = empty.declared(&BTreeSet::new()).expect("declared");
    let removed = Plan::new(&declared, &owned(), &table(&listed));
    assert_eq!(
        questions(&removed),
        [
            format!("delete {}", record()),
            format!("delete {}", instance()),
            format!("delete {}", address()),
            format!("delete {}", orphan.0),
        ]
    );
}

/// Returns each question `plan` asks, as it names it.
fn questions(plan: &Plan) -> Vec<String> {
    plan.questions()
        .map(|question| question.to_string())
        .collect()
}

// The plan asks once whether to adopt what it adopts, once of each resource it replaces unless
// `--replace` names its host, and once how to settle its pending creates.
#[test]
fn the_plan_asks_each_question_once() {
    let mut unmarked = held("us-west1-b", "e2-micro");
    for (_, listed) in &mut unmarked {
        listed.marked = false;
    }
    let moved = declaration("us-west1-c")
        .declared(&BTreeSet::new())
        .expect("declared");
    let adopted = Plan::new(&moved, &Provisions::default(), &table(&unmarked));
    assert_eq!(
        questions(&adopted),
        [
            String::from("adopt 4 resources the providers hold without the cluster's id"),
            format!("replace {}", instance()),
        ]
    );

    let held = table(&held("us-west1-b", "e2-micro"));
    assert_eq!(questions(&Plan::new(&moved, &owned(), &held)).len(), 1);
    let named = declaration("us-west1-c")
        .declared(&BTreeSet::from([name("cloud")]))
        .expect("declared");
    assert!(questions(&Plan::new(&named, &owned(), &held)).is_empty());

    let pending = fold(&[(address(), Action::Create, None)]);
    let declared = declaration("us-west1-b")
        .declared(&BTreeSet::new())
        .expect("declared");
    assert_eq!(
        questions(&Plan::new(&declared, &pending, &table(&[]))),
        ["1 creates have no outcome"]
    );
}

/// Returns the declaration of the Workspace domain `012.dev` with `files`.
fn workspace(files: &[(&str, &str)]) -> Declaration {
    Declaration::new(
        &name("012"),
        cluster(),
        [Source {
            provider: "google-workspace",
            account: "012.dev",
            default: "admin = \"someone@012.dev\"",
            files: files.iter().copied().collect(),
        }],
        BTreeMap::new(),
    )
    .expect("the declaration")
}

/// Returns the Workspace user `name` of `012.dev`.
fn user(name: &str) -> Resource {
    Resource {
        account: String::from("012.dev"),
        kind: Kind::GoogleWorkspace(google_workspace::Kind::User {
            name: name.to_owned(),
        }),
    }
}

// A declared user Google holds is adopted, never created over, its aliases compared as a set; an
// owned user no longer declared is deleted only when asked, and its line says the mailbox goes.
#[test]
fn a_workspace_user_is_adopted_and_deleted_only_when_asked() {
    let someone = user("someone");
    let listed = |resource: &Resource, id: &str| Listed {
        kind: resource.kind.clone(),
        id: id.to_owned(),
        fields: serde_json::from_value(serde_json::json!({
            "givenName": "Some", "familyName": "One", "orgUnitPath": "/",
            "aliases": ["hello@012.dev", "hi@012.dev"],
        }))
        .expect("fields"),
        marked: false,
    };
    let held = Held::from([(
        (Provider::GoogleWorkspace, String::from("012.dev")),
        Ok(vec![listed(&someone, "1"), listed(&user("other"), "2")]),
    )]);
    let declaration = workspace(&[(
        "someone",
        "[user]\ngivenName = \"Some\"\naliases = [\"Hi@012.dev\", \"hello@012.dev\"]",
    )]);
    let declared = declaration.declared(&BTreeSet::new()).expect("declared");
    let adopted = Plan::new(&declared, &Provisions::default(), &held);
    assert_eq!(
        questions(&adopted),
        ["adopt 1 resources the providers hold without the cluster's id"]
    );
    let mut lines = plan(&declaration, &Provisions::default(), &held, &[]);
    lines.sort();
    assert_eq!(
        lines,
        [
            (
                String::from("google-workspace/012.dev/user/other"),
                "unmanaged",
                String::from(
                    "aliases: [\"hello@012.dev\",\"hi@012.dev\"], familyName: One, givenName: \
                     Some, orgUnitPath: /"
                ),
            ),
            (
                someone.to_string(),
                "adopt",
                String::from("1 is held without the cluster's id"),
            ),
        ]
    );

    let owned = fold(&[(
        someone.clone(),
        Action::Create,
        Some(Outcome::Done(String::from("1"))),
    )]);
    let removed = workspace(&[]).declared(&BTreeSet::new()).expect("declared");
    let removal = Plan::new(&removed, &owned, &held);
    assert_eq!(questions(&removal), [format!("delete {someone}")]);
    let line = removal
        .entries()
        .iter()
        .find(|entry| entry.resource == someone)
        .expect("the user's line")
        .detail();
    assert!(line.contains("mailbox"), "{line}");
}

// An account that cannot be read fails each of its resources; an owned resource of an account
// no longer declared can only be orphaned.
#[test]
fn an_unread_or_undeclared_account_fails_or_orphans() {
    let mut held = table(&[]);
    held.insert(
        (Provider::Cloudflare, String::from("012.dev")),
        Err(Failure::Refused(String::from(
            "403: 10000: Authentication error",
        ))),
    );
    let changed = changes(&declaration("us-west1-b"), &Provisions::default(), &held);
    assert_eq!(
        changed[&record()],
        Change::Failed(Failure::Refused(String::from(
            "403: 10000: Authentication error"
        )))
    );
    held.remove(&(Provider::Cloudflare, String::from("012.dev")));
    let only_google = Declaration::new(
        &name("012"),
        cluster(),
        [Source {
            provider: "google",
            account: "012",
            default: "project = \"belmont-012\"",
            files: BTreeMap::new(),
        }],
        BTreeMap::new(),
    )
    .expect("the declaration");
    let changed = changes(&only_google, &owned(), &held);
    assert_eq!(
        changed[&record()],
        Change::Remove {
            id: None,
            unnamed: false
        }
    );
}

/// A record of the firewall rule's: its action and outcome.
type Appended = (Action, Option<Outcome>);

// The fold: a create pends, owns with an id, owns nothing when refused, pends on an unknown
// outcome; an update refreshes the id; a deletion done or an orphaning ends ownership; a record
// delivered again changes nothing.
#[test]
fn the_fold_owns_only_what_a_provider_returned_an_id_for() {
    let author = AUTHOR.parse().expect("an endpoint id");
    let cases: [(&[Appended], Option<State>); 8] = [
        (
            &[(Action::Create, None)],
            Some(State::Pending {
                offset: Offset::from(1),
                author,
            }),
        ),
        (
            &[
                (Action::Create, None),
                (Action::Create, Some(Outcome::Done("9".into()))),
            ],
            Some(State::Owned("9".into())),
        ),
        (
            &[
                (Action::Create, None),
                (Action::Create, Some(Outcome::Refused("409".into()))),
            ],
            None,
        ),
        (
            &[
                (Action::Create, None),
                (Action::Create, Some(Outcome::Unknown("timeout".into()))),
            ],
            Some(State::Pending {
                offset: Offset::from(1),
                author,
            }),
        ),
        (
            &[
                (Action::Import, Some(Outcome::Done("9".into()))),
                (Action::Update, Some(Outcome::Done("10".into()))),
            ],
            Some(State::Owned("10".into())),
        ),
        (
            &[
                (Action::Import, Some(Outcome::Done("9".into()))),
                (Action::Delete, None),
                (Action::Delete, Some(Outcome::Unknown("timeout".into()))),
            ],
            Some(State::Owned("9".into())),
        ),
        (
            &[
                (Action::Import, Some(Outcome::Done("9".into()))),
                (Action::Delete, Some(Outcome::Done("9".into()))),
            ],
            None,
        ),
        (
            &[
                (Action::Create, Some(Outcome::Done("9".into()))),
                (Action::Create, None),
                (Action::Orphan, None),
            ],
            None,
        ),
    ];
    for (records, expected) in cases {
        let records: Vec<_> = records
            .iter()
            .map(|(action, outcome)| (firewall(), *action, outcome.clone()))
            .collect();
        let provisions = fold(&records);
        assert_eq!(
            provisions.get(&firewall()),
            expected.as_ref(),
            "{records:?}"
        );
        assert_eq!(
            provisions.newest(),
            Some(Offset::from(records.len() as u64))
        );
    }
    let redelivered = fold(&[
        (firewall(), Action::Create, None),
        (firewall(), Action::Create, Some(Outcome::Done("9".into()))),
        (firewall(), Action::Create, None),
    ]);
    assert_eq!(
        redelivered.get(&firewall()),
        Some(&State::Owned("9".into()))
    );
}

// A `Provision` encodes as postcard at version 1, golden, and reads as one line.
#[test]
fn a_provision_encodes_as_its_golden_bytes() {
    let provision = Provision {
        resource: record(),
        action: Action::Create,
        outcome: Some(Outcome::Done("abc".into())),
    };
    assert_eq!(data_encoding::HEXLOWER.encode(&provision.encode()), GOLDEN);
    assert_eq!(
        Provision::decode(
            &data_encoding::HEXLOWER
                .decode(GOLDEN.as_bytes())
                .expect("hex")
        )
        .expect("decodes"),
        provision
    );
    assert_eq!(
        provision.to_string(),
        "cloudflare/012.dev/dns_record/A/cloud.012.dev create abc"
    );
    assert_eq!(<Provision as log::Payload>::TOPIC, "provision");
}

const GOLDEN: &str = "00073031322e646576010001410d636c6f75642e3031322e6465760000010003616263";

// The marks: a record's comment and an address's description are `belmont` and the cluster's id
// in lower-case base32; its 52 characters fit a Compute Engine label.
#[test]
fn the_mark_is_the_clusters_id_in_base32() {
    let mark = mark();
    assert_eq!(mark.len(), "belmont ".len() + 52);
    assert!(
        mark[8..]
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
    );
}

// A declaration refuses an unknown provider, a misspelt key, a file a provider does not take, an
// account's name other than DNS labels, an instance without an account of its provider, and a
// hostname outside every declared zone.
#[test]
fn a_declaration_refuses_what_its_relations_forbid() {
    let google = Source {
        provider: "google",
        account: "012",
        default: "project = \"belmont-012\"",
        files: BTreeMap::new(),
    };
    let instance =
        |text: &str| -> provision::Instance { toml::from_str(text).expect("an instance") };
    let cloud = instance(
        "google = { machine-type = \"e2-micro\", zone = \"us-west1-b\", boot-disk-size = 30 }",
    );
    let named = instance(
        "google = { machine-type = \"e2-micro\", zone = \"us-west1-b\", boot-disk-size = 30, hostname = \"cloud.example.org\" }",
    );
    type Case<'a> = (Vec<Source<'a>>, Option<provision::Instance>, &'a str);
    let cases: [Case<'_>; 6] = [
        (
            vec![Source {
                provider: "aws",
                ..google.clone()
            }],
            None,
            "expected a provider",
        ),
        (
            vec![Source {
                default: "projects = \"x\"",
                ..google.clone()
            }],
            None,
            "parsing providers/google/012/default.toml",
        ),
        (
            vec![Source {
                files: BTreeMap::from([("other", "project = \"x\"")]),
                ..google.clone()
            }],
            None,
            "expected default.toml alone",
        ),
        (
            vec![Source {
                account: "Belmont_012",
                ..google.clone()
            }],
            None,
            "expected an account's name",
        ),
        (
            vec![],
            Some(cloud),
            "expected an account under providers/google/",
        ),
        (vec![google], Some(named), "to end in a zone"),
    ];
    for (sources, instance, expected) in cases {
        let instances = instance
            .into_iter()
            .map(|instance| (name("cloud"), instance))
            .collect();
        let refused =
            Declaration::new(&name("012"), cluster(), sources, instances).expect_err(expected);
        assert!(refused.to_string().contains(expected), "{refused}");
    }
    for text in [
        "google = { machine-type = \"e2-micro\", zone = \"us-west1-b\", boot-disk-size = 30, disk = 1 }",
        "aws = { machine-type = \"t3.micro\" }",
    ] {
        assert!(
            toml::from_str::<provision::Instance>(text).is_err(),
            "{text}"
        );
    }
}
