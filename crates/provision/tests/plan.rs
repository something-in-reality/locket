//! The plan: a pure function of what is declared and what each account holds.

use std::collections::BTreeMap;

use provision::{
    Change, Declaration, Failure, Held, Kind, Listed, Listing, Note, Plan, Provider, Resource,
    Source, Subject, cloudflare, github, google_workspace, resend,
};
use serde_json::{Value as Json, json};

/// Returns the fields `value` holds.
fn fields(value: Json) -> BTreeMap<String, Json> {
    serde_json::from_value(value).expect("fields")
}

/// Returns `plan`'s line of each resource: `<resource> <word> <detail>`, as `apply` prints it.
fn lines(plan: &Plan) -> Vec<String> {
    plan.entries()
        .iter()
        .map(|entry| format!("{} {} {}", entry.resource, entry.word(), entry.detail()))
        .collect()
}

/// Returns each question `plan` asks.
fn questions(plan: &Plan) -> Vec<String> {
    plan.questions()
        .map(|question| question.to_string())
        .collect()
}

/// Returns the declaration of the Workspace domain `012.dev` with `files`.
fn workspace(files: &[(&str, &str)]) -> Declaration {
    Declaration::new([Source {
        provider: "google-workspace",
        account: "012.dev",
        default: "admin = \"someone@012.dev\"",
        files: files.iter().copied().collect(),
    }])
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

/// Returns the Workspace alias `address` of the user `someone` of `012.dev`.
fn alias(address: &str) -> Resource {
    Resource {
        account: String::from("012.dev"),
        kind: Kind::GoogleWorkspace(google_workspace::Kind::Alias {
            user: String::from("someone"),
            address: address.to_owned(),
        }),
    }
}

/// Returns the Workspace user `name` of `012.dev`, held as `id`, suspended or not.
fn held_user(id: &str, name: &str, suspended: bool) -> Listed {
    Listed {
        kind: user(name).kind,
        id: id.to_owned(),
        fields: fields(json!({
            "givenName": "Some", "familyName": "One", "orgUnitPath": "/",
            "suspended": suspended,
        })),
    }
}

/// Returns what `012.dev` holds: each of `users`, held as declared, and the aliases `aliases`
/// of `someone`.
fn users(users: &[&str], aliases: &[&str]) -> Held {
    let users = users
        .iter()
        .enumerate()
        .map(|(index, name)| held_user(&index.to_string(), name, false));
    let aliases = aliases.iter().map(|address| Listed {
        kind: alias(address).kind,
        id: (*address).to_owned(),
        fields: BTreeMap::new(),
    });
    let accounts = BTreeMap::from([(
        String::from("012.dev"),
        Ok(users.chain(aliases).collect::<Vec<_>>().into()),
    )]);
    Held::from([(Provider::GoogleWorkspace, Ok(accounts))])
}

// A declared user Google holds is compared with its declaration and never created over; each of
// its aliases is a resource, matched in any case: a declared alias held is unchanged, one not
// held is new and asks nothing, and one held and not declared is undeclared, asked by name. An
// undeclared user is listed with what it holds and asked of by name, the question saying it is
// suspended and its mailbox kept.
#[test]
fn a_workspace_user_and_its_aliases_are_compared_and_removed_only_when_asked_by_name() {
    let held = users(&["someone", "other"], &["hello@012.dev", "old@012.dev"]);
    let declaration = workspace(&[(
        "someone",
        "[user]\ngivenName = \"Some\"\naliases = [\"Hello@012.dev\", \"hi@012.dev\"]",
    )]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            format!("{} unchanged ", user("someone")),
            format!("{} unchanged ", alias("hello@012.dev")),
            format!("{} new ", alias("hi@012.dev")),
            format!("{} undeclared ", alias("old@012.dev")),
            format!(
                "{} undeclared familyName: One, givenName: Some, orgUnitPath: /, suspended: \
                 false",
                user("other")
            ),
        ]
    );
    let asked: Vec<(String, String)> = plan
        .questions()
        .map(|question| (question.to_string(), question.detail()))
        .collect();
    assert_eq!(
        asked,
        [
            (
                format!("delete {}", alias("old@012.dev")),
                String::from("deletes the alias; mail to it is refused")
            ),
            (
                format!("suspend {}", user("other")),
                String::from("suspends the user; its mailbox and files are kept")
            ),
        ]
    );

    let renamed = workspace(&[("someone", "[user]\ngivenName = \"Someone\"")]);
    let plan = Plan::new(renamed.resources(), &held);
    assert!(matches!(plan.entries()[0].change, Change::Update { .. }));
    assert_eq!(
        lines(&plan)[0],
        format!("{} changes givenName: Some -> Someone", user("someone"))
    );

    let new = workspace(&[("fresh", "[user]\ngivenName = \"Fresh\"")]);
    let plan = Plan::new(new.resources(), &users(&[], &[]));
    assert_eq!(
        lines(&plan),
        [format!(
            "{} new givenName: Fresh, suspended: false",
            user("fresh")
        )]
    );
    assert!(questions(&plan).is_empty());
}

// A user is not suspended unless declared: one suspended and declared is a change asked by name,
// and one suspended and not declared is not asked of again.
#[test]
fn a_suspended_workspace_user_is_asked_only_when_declared() {
    let listing = Listing::from(vec![
        held_user("0", "someone", false),
        held_user("1", "other", false),
        held_user("2", "gone", true),
        held_user("3", "away", true),
    ]);
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(listing))]);
    let held = Held::from([(Provider::GoogleWorkspace, Ok(accounts))]);
    let declaration = workspace(&[("someone", "[user]"), ("away", "[user]")]);
    let plan = Plan::new(declaration.resources(), &held);
    let asked: Vec<(String, String)> = plan
        .questions()
        .map(|question| (question.to_string(), question.detail()))
        .collect();
    assert_eq!(
        asked,
        [
            (
                format!("change {}", user("away")),
                String::from("suspended: true -> false")
            ),
            (
                format!("suspend {}", user("other")),
                String::from("suspends the user; its mailbox and files are kept")
            ),
        ]
    );
}

/// Returns the Workspace group `team` of `012.dev`.
fn team() -> Resource {
    Resource {
        account: String::from("012.dev"),
        kind: Kind::GoogleWorkspace(google_workspace::Kind::Group {
            name: String::from("team"),
        }),
    }
}

/// Returns the member `address` of the group `team` of `012.dev`.
fn member(address: &str) -> Resource {
    Resource {
        account: String::from("012.dev"),
        kind: Kind::GoogleWorkspace(google_workspace::Kind::Member {
            group: String::from("team"),
            address: address.to_owned(),
        }),
    }
}

// A member's role is the list of the declaration that names it, and is compared: a role that
// rises, to manager or owner, is asked by name, created or changed; a role lowered, or a member
// created with the lowest role, is an ordinary change; a member held and not declared is
// undeclared.
#[test]
fn a_workspace_members_rising_role_is_asked() {
    let declaration = workspace(&[(
        "team",
        "[group]\nowners = [\"a@012.dev\"]\nmanagers = [\"d@012.dev\", \"e@012.dev\"]\n\
         members = [\"b@012.dev\", \"f@012.dev\"]",
    )]);
    let listed = |kind: Resource, id: &str, fields: Json| Listed {
        kind: kind.kind,
        id: id.to_owned(),
        fields: self::fields(fields),
    };
    let held = Listing::from(vec![
        listed(team(), "g1", json!({ "name": "", "description": "" })),
        listed(
            member("a@012.dev"),
            "a@012.dev",
            json!({ "role": "MEMBER" }),
        ),
        listed(
            member("b@012.dev"),
            "b@012.dev",
            json!({ "role": "MEMBER" }),
        ),
        listed(member("c@012.dev"), "c@012.dev", json!({ "role": "OWNER" })),
        listed(member("d@012.dev"), "d@012.dev", json!({ "role": "OWNER" })),
    ]);
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(held))]);
    let plan = Plan::new(
        declaration.resources(),
        &Held::from([(Provider::GoogleWorkspace, Ok(accounts))]),
    );
    assert_eq!(
        lines(&plan),
        [
            format!("{} unchanged ", team()),
            format!("{} changes role: MEMBER -> OWNER", member("a@012.dev")),
            format!("{} unchanged ", member("b@012.dev")),
            format!("{} changes role: OWNER -> MANAGER", member("d@012.dev")),
            format!("{} new role: MANAGER", member("e@012.dev")),
            format!("{} new role: MEMBER", member("f@012.dev")),
            format!("{} undeclared role: OWNER", member("c@012.dev")),
        ]
    );
    let asked: Vec<(String, String)> = plan
        .questions()
        .map(|question| (question.to_string(), question.detail()))
        .collect();
    assert_eq!(
        asked,
        [
            (
                format!("change {}", member("a@012.dev")),
                String::from("role: MEMBER -> OWNER")
            ),
            (
                format!("create {}", member("e@012.dev")),
                String::from("role: none -> MANAGER")
            ),
            (
                format!("delete {}", member("c@012.dev")),
                String::from("removes the member from the group")
            ),
        ]
    );
    let refused = Declaration::new([Source {
        provider: "google-workspace",
        account: "012.dev",
        default: "admin = \"someone@012.dev\"",
        files: BTreeMap::from([(
            "team",
            "[group.settings]\narchiveOnly = \"true\"\nwhoCanPostMessage = \"ALL_MEMBERS_CAN_POST\"",
        )]),
    }])
    .expect_err("settings Google never accepts together");
    let grammar = std::error::Error::source(&refused).expect("the grammar's error");
    assert!(grammar.to_string().contains("NONE_CAN_POST"), "{grammar}");
}

/// Returns what the GitHub owner `012-dev` holds: `listed`.
fn owner(listed: Vec<Listed>) -> Held {
    let accounts = BTreeMap::from([(String::from("012-dev"), Ok(listed.into()))]);
    Held::from([(Provider::Github, Ok(accounts))])
}

/// Returns a GitHub object of `kind` held as `id` with `fields`.
fn github(kind: github::Kind, id: &str, fields: Json) -> Listed {
    Listed {
        kind: Kind::Github(kind),
        id: id.to_owned(),
        fields: self::fields(fields),
    }
}

// A repository's visibility, whose change detaches its forks or discloses it, is asked by name,
// its line showing it as held and declared beside every other field that differs; a repository
// named in another case is the one held.
#[test]
fn a_visibility_change_is_asked_by_name() {
    let declaration = Declaration::new([Source {
        provider: "github",
        account: "012-dev",
        default: "[repository]\nvisibility = \"private\"",
        files: BTreeMap::from([("Website", "description = \"012.dev\"")]),
    }])
    .expect("the declaration");
    let website = github::Kind::Repository {
        name: "website".into(),
    };
    let held = owner(vec![github(
        website,
        "21",
        json!({ "visibility": "public", "description": "old" }),
    )]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "github/012-dev/repository/Website changes description: old -> 012.dev, visibility: \
             public -> private"
        ]
    );
    let asked: Vec<(String, String)> = plan
        .questions()
        .map(|question| (question.to_string(), question.detail()))
        .collect();
    assert_eq!(
        asked,
        [(
            String::from("change github/012-dev/repository/Website"),
            String::from("visibility: public -> private")
        )]
    );
}

// Two held objects of one name, as two deploy keys of one title, are never one resource: the
// name fails, naming both, and asks nothing, declared or not.
#[test]
fn two_objects_of_one_name_are_a_failure_and_ask_nothing() {
    let key = |id: &str| {
        github(
            github::Kind::DeployKey {
                repository: "belmont".into(),
                title: "deploy".into(),
            },
            id,
            json!({ "key": "ssh-ed25519 AAAA", "read_only": true }),
        )
    };
    let undeclared = Declaration::new([Source {
        provider: "github",
        account: "012-dev",
        default: "",
        files: BTreeMap::new(),
    }])
    .expect("the declaration");
    let plan = Plan::new(undeclared.resources(), &owner(vec![key("41"), key("42")]));
    assert_eq!(
        lines(&plan),
        ["github/012-dev/deploy_key/belmont/deploy failed duplicate name: held as 41, 42"]
    );
    assert!(questions(&plan).is_empty());
    let declared = Declaration::new([Source {
        provider: "github",
        account: "012-dev",
        default: "",
        files: BTreeMap::from([(
            "belmont",
            "[deploy-keys.deploy]\nkey = \"ssh-ed25519 BBBB\"\nread_only = true",
        )]),
    }])
    .expect("the declaration");
    let held = owner(vec![
        key("41"),
        key("42"),
        github(
            github::Kind::Repository {
                name: "belmont".into(),
            },
            "7",
            json!({}),
        ),
    ]);
    let plan = Plan::new(declared.resources(), &held);
    assert!(
        lines(&plan).contains(&String::from(
            "github/012-dev/deploy_key/belmont/deploy failed duplicate name: held as 41, 42"
        )),
        "{:?}",
        lines(&plan)
    );
    assert!(questions(&plan).is_empty());
}

// A change of a field only a new object takes is a replacement, asked of by name; any other
// differing field is an update, asked of by nobody.
#[test]
fn a_field_only_a_new_object_takes_asks_to_replace() {
    let declaration = Declaration::new([Source {
        provider: "resend",
        account: "012.dev",
        default: "region = \"ap-northeast-1\"",
        files: BTreeMap::new(),
    }])
    .expect("the declaration");
    let held = |region: &str| {
        let listed = Listed {
            kind: Kind::Resend(resend::Kind::Domain),
            id: String::from("d-1"),
            fields: fields(json!({ "region": region, "status": "pending" })),
        };
        let accounts = BTreeMap::from([(String::from("012.dev"), Ok(vec![listed].into()))]);
        Held::from([(Provider::Resend, Ok(accounts))])
    };
    let moved = Plan::new(declaration.resources(), &held("us-east-1"));
    assert!(matches!(moved.entries()[0].change, Change::Replace { .. }));
    assert_eq!(questions(&moved), ["replace resend/012.dev/domain"]);
    let pending = Plan::new(declaration.resources(), &held("ap-northeast-1"));
    assert_eq!(
        lines(&pending),
        ["resend/012.dev/domain changes status: pending -> verified; asks Resend to verify it"]
    );
    assert!(questions(&pending).is_empty());
}

// A provider whose token failed is unread once, whatever its count of accounts, and an account
// that failed its read is unread as itself; neither plans a resource, and an account read beside
// them is planned.
#[test]
fn an_unread_provider_or_account_is_named_once_and_plans_nothing() {
    let declaration = Declaration::new([
        Source {
            provider: "cloudflare",
            account: "012.dev",
            default: "",
            files: BTreeMap::from([(
                "web",
                "[[records]]\ntype = \"A\"\nname = \"012.dev\"\ncontent = \"192.0.2.1\"",
            )]),
        },
        Source {
            provider: "cloudflare",
            account: "cover.dev",
            default: "",
            files: BTreeMap::new(),
        },
        Source {
            provider: "github",
            account: "012-dev",
            default: "",
            files: BTreeMap::from([("website", "")]),
        },
        Source {
            provider: "github",
            account: "someone",
            default: "",
            files: BTreeMap::from([("notes", "")]),
        },
    ])
    .expect("the declaration");
    let missing = Failure::Refused(String::from(
        "secret `services/cloudflare/token.secret` not found",
    ));
    let refused = Failure::Refused(String::from("404: Not Found"));
    let github = BTreeMap::from([
        (String::from("012-dev"), Err(refused.clone())),
        (String::from("someone"), Ok(Listing::default())),
    ]);
    let held = Held::from([
        (Provider::Cloudflare, Err(missing.clone())),
        (Provider::Github, Ok(github)),
    ]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        plan.unread(),
        [
            (Subject::Provider(Provider::Cloudflare), missing),
            (
                Subject::Account(Provider::Github, String::from("012-dev")),
                refused
            ),
        ]
    );
    assert_eq!(lines(&plan), ["github/someone/repository/notes new "]);
}

// Creations and changes run in the kinds' order, and removals after them in reverse.
#[test]
fn removals_follow_every_creation_in_reverse() {
    let declaration = Declaration::new([Source {
        provider: "github",
        account: "012-dev",
        default: "",
        files: BTreeMap::from([("website", "")]),
    }])
    .expect("the declaration");
    let listed = |kind: github::Kind, id: &str| Listed {
        kind: Kind::Github(kind),
        id: id.to_owned(),
        fields: BTreeMap::new(),
    };
    let accounts = BTreeMap::from([(
        String::from("012-dev"),
        Ok(vec![
            listed(
                github::Kind::DeployKey {
                    repository: "old".into(),
                    title: "deploy".into(),
                },
                "41",
            ),
            listed(github::Kind::Repository { name: "old".into() }, "23"),
            listed(
                github::Kind::Membership {
                    user: "someone".into(),
                },
                "012-dev/someone",
            ),
        ]
        .into()),
    )]);
    let plan = Plan::new(
        declaration.resources(),
        &Held::from([(Provider::Github, Ok(accounts))]),
    );
    let order: Vec<String> = plan
        .entries()
        .iter()
        .map(|entry| format!("{} {}", entry.resource, entry.word()))
        .collect();
    assert_eq!(
        order,
        [
            "github/012-dev/repository/website new",
            "github/012-dev/deploy_key/old/deploy undeclared",
            "github/012-dev/repository/old undeclared",
            "github/012-dev/membership/someone undeclared",
        ]
    );
    assert_eq!(
        questions(&plan),
        [
            "delete github/012-dev/deploy_key/old/deploy",
            "archive github/012-dev/repository/old",
            "delete github/012-dev/membership/someone",
        ]
    );
}

// A declaration refuses an unknown provider, a misspelt key, a file a provider does not take,
// and an account's name other than DNS labels.
#[test]
fn a_declaration_refuses_what_its_grammar_forbids() {
    let resend = Source {
        provider: "resend",
        account: "012.dev",
        default: "region = \"us-east-1\"",
        files: BTreeMap::new(),
    };
    let cases = [
        (
            Source {
                provider: "google",
                ..resend.clone()
            },
            "unknown provider `google` under `services/`: expected `cloudflare`, `github`, \
             `resend`, `google-workspace` or `google-cloud`",
        ),
        (
            Source {
                default: "regions = \"x\"",
                ..resend.clone()
            },
            "failed to parse `services/resend/012.dev/default.toml`",
        ),
        (
            Source {
                files: BTreeMap::from([("other", "region = \"x\"")]),
                ..resend.clone()
            },
            "unsupported file `services/resend/012.dev/other.toml`",
        ),
        (
            Source {
                account: "Belmont_012",
                ..resend
            },
            "invalid account `Belmont_012` of resend",
        ),
    ];
    for (source, expected) in cases {
        let refused = Declaration::new([source]).expect_err(expected);
        assert!(refused.to_string().contains(expected), "{refused}");
    }
}

/// Returns what the zone `012.dev` holds: `listed`, its answers holding `unseen` unread.
fn zone(listed: Vec<Listed>, unseen: &[&str]) -> Held {
    let listing = Listing {
        listed,
        unseen: unseen.iter().map(|path| (*path).to_owned()).collect(),
        ..Listing::default()
    };
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(listing))]);
    Held::from([(Provider::Cloudflare, Ok(accounts))])
}

/// Returns a record of `012.dev` held as `id`, of `type`, `name` and `content`, with `fields`.
fn record(id: &str, r#type: &str, name: &str, content: &str, fields: Json) -> Listed {
    let mut held = self::fields(fields);
    held.insert(String::from("content"), json!(content));
    Listed {
        kind: Kind::Cloudflare(cloudflare::Kind::DnsRecord {
            r#type: r#type.into(),
            name: name.into(),
            content: Some(content.to_owned()),
        }),
        id: id.to_owned(),
        fields: held,
    }
}

// A record's defaults are declared where its file leaves them out: one proxied outside belmont
// is a change, asked as it discloses the origin; one held at the defaults is unchanged.
#[test]
fn a_kinds_defaults_are_compared_as_declared() {
    let declaration = Declaration::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        default: "",
        files: BTreeMap::from([(
            "web",
            "[[records]]\ntype = \"A\"\nname = \"012.dev\"\ncontent = \"192.0.2.1\"\n\
             [[records]]\ntype = \"A\"\nname = \"www.012.dev\"\ncontent = \"192.0.2.1\"",
        )]),
    }])
    .expect("the declaration");
    let held = zone(
        vec![
            record(
                "1",
                "A",
                "012.dev",
                "192.0.2.1",
                json!({ "ttl": 1, "proxied": true }),
            ),
            record(
                "2",
                "A",
                "www.012.dev",
                "192.0.2.1",
                json!({ "ttl": 1, "proxied": false }),
            ),
        ],
        &[],
    );
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/dns_record/A/012.dev changes proxied: true -> false",
            "cloudflare/012.dev/dns_record/A/www.012.dev unchanged ",
        ]
    );
    assert_eq!(
        questions(&plan),
        ["change cloudflare/012.dev/dns_record/A/012.dev"]
    );
}

// A creation whose declared fields an undeclared resource of its kind holds may be a rename,
// and is named so; one that declares nothing beyond its kind's defaults, a TXT record keyed by
// its content among the apex's, is no rename. What the zone's answers hold that belmont does not
// read is named once for the provider.
#[test]
fn a_possible_rename_and_unread_members_are_noted() {
    let declaration = Declaration::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        default: "",
        files: BTreeMap::from([(
            "mail",
            "[[records]]\ntype = \"MX\"\nname = \"012.dev\"\ncontent = \"new.example\"\n\
             priority = 5\n\
             [[records]]\ntype = \"TXT\"\nname = \"012.dev\"\ncontent = \"new\"",
        )]),
    }])
    .expect("the declaration");
    let held = zone(
        vec![
            record(
                "1",
                "MX",
                "mail.012.dev",
                "new.example",
                json!({ "ttl": 1, "proxied": false, "priority": 5 }),
            ),
            record(
                "2",
                "TXT",
                "012.dev",
                "old",
                json!({ "ttl": 1, "proxied": false }),
            ),
            record(
                "3",
                "TXT",
                "012.dev",
                "older",
                json!({ "ttl": 1, "proxied": false }),
            ),
        ],
        &["result[].comment", "result[].tags"],
    );
    let plan = Plan::new(declaration.resources(), &held);
    let notes: Vec<String> = plan
        .notes()
        .iter()
        .map(|(subject, text)| format!("{subject} {text}"))
        .collect();
    assert_eq!(
        notes,
        [
            "cloudflare cloudflare returns fields belmont does not read: result[].comment, \
             result[].tags",
            "cloudflare/012.dev/dns_record/MX/012.dev may be a rename of \
             cloudflare/012.dev/dns_record/MX/mail.012.dev, which holds its fields",
        ]
    );
}

// A resource whose own read failed is failed with why, and the rest of its account is planned;
// what the provider says of the account or of one resource is a note of it.
#[test]
fn a_failed_read_of_one_resource_fails_it_alone_and_a_providers_notes_are_shown() {
    let declaration = Declaration::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        default: "[settings]\nssl = \"strict\"\nwaf = \"on\"",
        files: BTreeMap::new(),
    }])
    .expect("the declaration");
    let setting = |id: &str| Kind::Cloudflare(cloudflare::Kind::Setting { id: id.into() });
    let listing = Listing {
        listed: vec![Listed {
            kind: setting("ssl"),
            id: String::from("012.dev/ssl"),
            fields: fields(json!({ "value": "full" })),
        }],
        failed: vec![(
            setting("waf"),
            Failure::Refused(String::from("403: 9109: no access")),
        )],
        notes: [
            Note {
                kind: None,
                text: String::from("the zone is paused"),
            },
            Note {
                kind: Some(setting("ssl")),
                text: String::from("its certificate is pending"),
            },
        ]
        .into(),
        ..Listing::default()
    };
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(listing))]);
    let held = Held::from([(Provider::Cloudflare, Ok(accounts))]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/setting/ssl changes value: full -> strict",
            "cloudflare/012.dev/setting/waf failed 403: 9109: no access",
        ]
    );
    assert_eq!(
        plan.notes(),
        [
            (
                Subject::Account(Provider::Cloudflare, String::from("012.dev")),
                String::from("the zone is paused")
            ),
            (
                Subject::Resource(Resource {
                    account: String::from("012.dev"),
                    kind: Kind::Cloudflare(cloudflare::Kind::Setting { id: "ssl".into() }),
                }),
                String::from("its certificate is pending")
            ),
        ]
    );
}

/// Returns the declaration of the zone `012.dev` whose one group holds `records`.
fn records(records: &str) -> Declaration {
    Declaration::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        default: "",
        files: BTreeMap::from([("records", records)]),
    }])
    .expect("the declaration")
}

/// Returns a held TXT record of `012.dev` at `name` with `content`, at the kind's defaults.
fn txt(id: &str, name: &str, content: &str) -> Listed {
    record(
        id,
        "TXT",
        name,
        content,
        json!({ "ttl": 1, "proxied": false }),
    )
}

// A record alone at its type and name, declared and held, is one record: a changed content is a
// change of it, and asks nothing.
#[test]
fn a_records_changed_content_alone_at_its_name_is_a_change() {
    let declaration = records(
        "[[records]]\ntype = \"TXT\"\nname = \"_dmarc.012.dev\"\n\
         content = \"v=DMARC1; p=quarantine; rua=mailto:dmarc@012.dev\"",
    );
    let held = zone(
        vec![txt(
            "d1",
            "_dmarc.012.dev",
            "v=DMARC1; p=none; rua=mailto:dmarc@012.dev",
        )],
        &[],
    );
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev changes content: v=DMARC1; p=none; \
             rua=mailto:dmarc@012.dev -> v=DMARC1; p=quarantine; rua=mailto:dmarc@012.dev"
        ]
    );
    let Change::Update { held, .. } = &plan.entries()[0].change else {
        panic!("an update");
    };
    assert_eq!(held.id, "d1");
    assert!(questions(&plan).is_empty());
}

// Records of a type and name several of which are declared or held are matched by content: a
// declared content no held record holds is new, and a held one no declaration states is
// undeclared and asked.
#[test]
fn records_several_at_a_name_are_matched_by_content() {
    let declaration = records(
        "[[records]]\ntype = \"TXT\"\nname = \"012.dev\"\ncontent = \"v=spf1 -all\"\n\
         [[records]]\ntype = \"TXT\"\nname = \"012.dev\"\ncontent = \"site-verification=new\"",
    );
    let held = zone(
        vec![
            txt("t1", "012.dev", "v=spf1 -all"),
            txt("t2", "012.dev", "site-verification=old"),
        ],
        &[],
    );
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/dns_record/TXT/012.dev site-verification=new new proxied: false, \
             ttl: 1",
            "cloudflare/012.dev/dns_record/TXT/012.dev v=spf1 -all unchanged ",
            "cloudflare/012.dev/dns_record/TXT/012.dev site-verification=old undeclared content: \
             site-verification=old, proxied: false, ttl: 1",
        ]
    );
    assert_eq!(
        questions(&plan),
        ["delete cloudflare/012.dev/dns_record/TXT/012.dev site-verification=old"]
    );
    assert!(
        plan.entries()
            .iter()
            .all(|entry| !matches!(entry.change, Change::Update { .. }))
    );
}

// Where a name holds one record of a type, undeclared, and declares one new record of that type,
// the zone declares at most one and holds at most one there: they are one record, and the held
// record's content is changed to the declared one, unasked.
#[test]
fn a_record_declared_where_one_undeclared_is_held_changes_it() {
    let declaration =
        records("[[records]]\ntype = \"TXT\"\nname = \"012.dev\"\ncontent = \"v=spf1 -all\"");
    let held = zone(vec![txt("t1", "012.dev", "site-verification=abc")], &[]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/dns_record/TXT/012.dev changes content: site-verification=abc -> \
          v=spf1 -all"
        ]
    );
    assert!(questions(&plan).is_empty());
}

// A CNAME, the one record at its name, is a change of its target where held with another, and
// unchanged where held with its own in another case.
#[test]
fn a_cname_is_one_record_at_its_name() {
    let declaration = records(
        "[[records]]\ntype = \"CNAME\"\nname = \"send.012.dev\"\ncontent = \"a.example.net\"\n\
         [[records]]\ntype = \"CNAME\"\nname = \"www.012.dev\"\ncontent = \"012.dev\"",
    );
    let cname = |id: &str, name: &str, content: &str| {
        record(
            id,
            "CNAME",
            name,
            content,
            json!({ "ttl": 1, "proxied": false }),
        )
    };
    let held = zone(
        vec![
            cname("c1", "send.012.dev", "b.example.net"),
            cname("c2", "www.012.dev", "012.DEV."),
        ],
        &[],
    );
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/dns_record/CNAME/send.012.dev changes content: b.example.net -> \
             a.example.net",
            "cloudflare/012.dev/dns_record/CNAME/www.012.dev unchanged ",
        ]
    );
}

// An archived repository is frozen: GitHub holds it read-only, so only `archived` is compared,
// its other fields shown as no change. Declared archived, or silent on it, it is unchanged;
// declared unarchived, it is first a change of `archived` alone, unasked, and its other fields
// compare on the next plan. A repository held unarchived compares every field.
#[test]
fn an_archived_repository_compares_archived_alone() {
    let declaration = Declaration::new([Source {
        provider: "github",
        account: "012-dev",
        default: "[repository]\nhas_wiki = false",
        files: BTreeMap::from([
            ("docs", "archived = true\ndescription = \"Docs\""),
            ("map", ""),
            ("revived", "archived = false\ndescription = \"new\""),
            ("live", ""),
        ]),
    }])
    .expect("the declaration");
    let repository = |name: &str, archived: bool, description: &str| {
        github(
            github::Kind::Repository { name: name.into() },
            name,
            json!({ "archived": archived, "has_wiki": true, "description": description }),
        )
    };
    let held = owner(vec![
        repository("docs", true, "old"),
        repository("map", true, ""),
        repository("revived", true, "old"),
        repository("live", false, ""),
    ]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "github/012-dev/repository/docs unchanged ",
            "github/012-dev/repository/live changes has_wiki: true -> false",
            "github/012-dev/repository/map unchanged ",
            "github/012-dev/repository/revived changes archived: true -> false",
        ]
    );
    assert!(questions(&plan).is_empty());
    assert!(plan.notes().is_empty(), "{:?}", plan.notes());
}

// A membership that rises to `admin`, an owner of the organization, is asked by name, created
// or changed; one lowered to `member`, or created as `member`, is an ordinary change.
#[test]
fn a_github_membership_rising_to_admin_is_asked() {
    let declaration = Declaration::new([Source {
        provider: "github",
        account: "012-dev",
        default: "[members.raised]\nrole = \"admin\"\n[members.lowered]\nrole = \"member\"\n\
                  [members.owner]\nrole = \"admin\"\n[members.joined]\nrole = \"member\"",
        files: BTreeMap::new(),
    }])
    .expect("the declaration");
    let membership = |user: &str, role: &str| {
        github(
            github::Kind::Membership { user: user.into() },
            user,
            json!({ "role": role }),
        )
    };
    let held = owner(vec![
        membership("raised", "member"),
        membership("lowered", "admin"),
    ]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "github/012-dev/membership/joined new role: member",
            "github/012-dev/membership/lowered changes role: admin -> member",
            "github/012-dev/membership/owner new role: admin",
            "github/012-dev/membership/raised changes role: member -> admin",
        ]
    );
    let asked: Vec<(String, String)> = plan
        .questions()
        .map(|question| (question.to_string(), question.detail()))
        .collect();
    assert_eq!(
        asked,
        [
            (
                String::from("create github/012-dev/membership/owner"),
                String::from("role: none -> admin")
            ),
            (
                String::from("change github/012-dev/membership/raised"),
                String::from("role: member -> admin")
            ),
        ]
    );
}

// A declared field the provider's answer does not hold is never equal: it is not compared, and
// the plan notes it on its resource. The fields the answer holds compare as ever.
#[test]
fn a_declared_field_the_answer_lacks_is_noted_and_not_compared() {
    let declaration = Declaration::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        default: "bot-management = { fight_mode = true, ai_training = \"block\" }",
        files: BTreeMap::new(),
    }])
    .expect("the declaration");
    let bot = Listed {
        kind: Kind::Cloudflare(cloudflare::Kind::BotManagement),
        id: String::from("zone-1"),
        fields: fields(json!({ "fight_mode": false })),
    };
    let plan = Plan::new(declaration.resources(), &zone(vec![bot.clone()], &[]));
    assert_eq!(
        lines(&plan),
        ["cloudflare/012.dev/bot_management changes fight_mode: false -> true"]
    );
    assert_eq!(
        plan.notes(),
        [(
            Subject::Resource(Resource {
                account: String::from("012.dev"),
                kind: Kind::Cloudflare(cloudflare::Kind::BotManagement),
            }),
            String::from("ai_training is not returned, so it is not compared")
        )]
    );
    let Change::Update { differences, .. } = &plan.entries()[0].change else {
        panic!("an update: {:?}", plan.entries());
    };
    assert_eq!(differences.len(), 1);

    let agreeing = Listed {
        fields: fields(json!({ "fight_mode": true })),
        ..bot
    };
    let plan = Plan::new(declaration.resources(), &zone(vec![agreeing], &[]));
    assert_eq!(
        lines(&plan),
        ["cloudflare/012.dev/bot_management unchanged "]
    );
    assert_eq!(plan.notes().len(), 1);
}
