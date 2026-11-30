//! The plan: a pure function of what is declared and what each account holds.

use std::collections::BTreeMap;

use provision::{
    Change, Declaration, Failure, Held, Kind, Listed, Plan, Provider, Resource, Source, github,
    google_workspace, resend,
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

/// Returns what `012.dev` holds: each of `users`, held as declared, and the aliases `aliases`
/// of `someone`.
fn users(users: &[&str], aliases: &[&str]) -> Held {
    let users = users.iter().enumerate().map(|(index, name)| Listed {
        kind: user(name).kind,
        id: index.to_string(),
        fields: fields(json!({ "givenName": "Some", "familyName": "One", "orgUnitPath": "/" })),
    });
    let aliases = aliases.iter().map(|address| Listed {
        kind: alias(address).kind,
        id: (*address).to_owned(),
        fields: BTreeMap::new(),
    });
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(users.chain(aliases).collect()))]);
    Held::from([(Provider::GoogleWorkspace, Ok(accounts))])
}

// A declared user Google holds is compared with its declaration and never created over; each of
// its aliases is a resource, matched in any case: a declared alias held is unchanged, one not
// held is new and asks nothing, and one held and not declared is undeclared, asked by name. An
// undeclared user is listed with what it holds and asked of by name, the question saying its
// mailbox is deleted with it.
#[test]
fn a_workspace_user_and_its_aliases_are_compared_and_deleted_only_when_asked_by_name() {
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
                "{} undeclared familyName: One, givenName: Some, orgUnitPath: /",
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
                format!("delete {}", user("other")),
                String::from(
                    "deletes the user with its mailbox and files; the admin console restores it \
                     within 20 days"
                )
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
        [format!("{} new givenName: Fresh", user("fresh"))]
    );
    assert!(questions(&plan).is_empty());
}

/// Returns what the GitHub owner `012-dev` holds: `listed`.
fn owner(listed: Vec<Listed>) -> Held {
    let accounts = BTreeMap::from([(String::from("012-dev"), Ok(listed))]);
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
        [
            "github/012-dev/deploy_key/belmont/deploy failed 2 objects share this name, held as 41, \
          42; each is left alone"
        ]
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
            "github/012-dev/deploy_key/belmont/deploy failed 2 objects share this name, held as \
             41, 42; each is left alone"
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
        let accounts = BTreeMap::from([(String::from("012.dev"), Ok(vec![listed]))]);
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
        "expected the secret services/cloudflare/token.secret, found none",
    ));
    let refused = Failure::Refused(String::from("404: Not Found"));
    let github = BTreeMap::from([
        (String::from("012-dev"), Err(refused.clone())),
        (String::from("someone"), Ok(Vec::new())),
    ]);
    let held = Held::from([
        (Provider::Cloudflare, Err(missing.clone())),
        (Provider::Github, Ok(github)),
    ]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        plan.unread(),
        [
            (String::from("cloudflare"), missing),
            (String::from("github/012-dev"), refused),
        ]
    );
    assert_eq!(
        lines(&plan),
        ["github/someone/repository/notes new visibility: private"]
    );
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
        ]),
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
            "expected a provider of `cloudflare`, `github`, `resend` or `google-workspace` under \
             services/, found `google`",
        ),
        (
            Source {
                default: "regions = \"x\"",
                ..resend.clone()
            },
            "parsing services/resend/012.dev/default.toml",
        ),
        (
            Source {
                files: BTreeMap::from([("other", "region = \"x\"")]),
                ..resend.clone()
            },
            "expected default.toml alone",
        ),
        (
            Source {
                account: "Belmont_012",
                ..resend
            },
            "expected an account's name",
        ),
    ];
    for (source, expected) in cases {
        let refused = Declaration::new([source]).expect_err(expected);
        assert!(refused.to_string().contains(expected), "{refused}");
    }
}
