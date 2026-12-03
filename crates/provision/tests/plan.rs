//! The plan: a pure function of what is declared and what each account holds.

use std::collections::BTreeMap;

use provision::forge::{self, Forge};
use provision::{
    Change, Declared, Failure, Held, Keys, Kind, Listed, Listing, Note, Plan, Provider, Resource,
    Source, Subject, cloudflare, google_cloud, resend,
};
use serde_json::{Value as Json, json};

/// Returns the fields `value` holds.
fn fields(value: Json) -> BTreeMap<String, Json> {
    serde_json::from_value(value).expect("fields")
}

/// The locket the tests' records are stated by.
fn locket() -> google_cloud::Locket {
    google_cloud::Locket {
        name: String::from("dev"),
        id: String::from("8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"),
        chain: std::collections::BTreeSet::new(),
    }
}

/// The comment that marks a record as stated by [`locket`].
fn mark() -> String {
    format!("locket {}", locket().id)
}

/// Returns `diff`'s line of each resource: `<resource> <word> <detail>`, as `deploy` prints it,
/// the mark of [`locket`] as `<mark>`.
fn lines(plan: &Plan) -> Vec<String> {
    plan.entries()
        .iter()
        .map(|entry| format!("{} {} {}", entry.resource, entry.word(), entry.detail()))
        .map(|line| line.replace(&mark(), "<mark>"))
        .collect()
}

/// Returns what the GitHub owner `012-dev` holds: `listed`.
fn owner(listed: Vec<Listed>) -> Held {
    let accounts = BTreeMap::from([(String::from("012-dev"), Ok(listed.into()))]);
    Held::from([(Provider::Forge(Forge::Github), Ok(accounts))])
}

/// Returns a GitHub object of `kind` held as `id` with `fields`.
fn github(kind: forge::Kind, id: &str, fields: Json) -> Listed {
    Listed {
        kind: Kind::Forge(kind),
        id: id.to_owned(),
        fields: self::fields(fields),
    }
}

// A repository's visibility, whose change detaches its forks or discloses it, shows as held and
// declared beside every other field that differs; a repository named in another case is the one
// held.
#[test]
fn a_visibility_change_is_shown_with_every_field() {
    let declaration = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "[repository]\nvisibility = \"private\"\n[repositories.Website]\ndescription = \"012.dev\"",
    }])
    .expect("the declaration");
    let website = forge::Kind::Repository {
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
}

// Two held objects of one name, as two deploy keys of one title, are never one resource: the
// name fails, naming both, and neither is changed, declared or not.
#[test]
fn two_objects_of_one_name_are_a_failure() {
    let key = |id: &str| {
        github(
            forge::Kind::DeployKey {
                repository: "locket".into(),
                title: "deploy".into(),
            },
            id,
            json!({ "key": "ssh-ed25519 AAAA", "read_only": true }),
        )
    };
    let undeclared = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "",
    }])
    .expect("the declaration");
    let plan = Plan::new(undeclared.resources(), &owner(vec![key("41"), key("42")]));
    assert_eq!(
        lines(&plan),
        ["github/012-dev/deploy_key/locket/deploy failed duplicate name: held as 41, 42"]
    );
    let declared = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "[repositories.locket]\n[repositories.locket.deploy-keys.deploy]\nkey = \"ssh-ed25519 BBBB\"\nread_only = true",
    }])
    .expect("the declaration");
    let held = owner(vec![
        key("41"),
        key("42"),
        github(
            forge::Kind::Repository {
                name: "locket".into(),
            },
            "7",
            json!({}),
        ),
    ]);
    let plan = Plan::new(declared.resources(), &held);
    assert!(
        lines(&plan).contains(&String::from(
            "github/012-dev/deploy_key/locket/deploy failed duplicate name: held as 41, 42"
        )),
        "{:?}",
        lines(&plan)
    );
}

// A change of a field only a new object takes is a replacement; any other differing field is an
// update.
#[test]
fn a_field_only_a_new_object_takes_is_a_replacement() {
    let declared = BTreeMap::from([(
        Resource {
            account: String::from("012.dev"),
            kind: Kind::Resend(resend::Kind::Domain),
        },
        fields(json!({ "region": "ap-northeast-1", "status": "verified" })),
    )]);
    let held = |region: &str| {
        let listed = Listed {
            kind: Kind::Resend(resend::Kind::Domain),
            id: String::from("d-1"),
            fields: fields(json!({ "region": region, "status": "pending" })),
        };
        let accounts = BTreeMap::from([(String::from("012.dev"), Ok(vec![listed].into()))]);
        Held::from([(Provider::Resend, Ok(accounts))])
    };
    let moved = Plan::new(&declared, &held("us-east-1"));
    assert!(matches!(moved.entries()[0].change, Change::Replace { .. }));
    let pending = Plan::new(&declared, &held("ap-northeast-1"));
    assert_eq!(
        lines(&pending),
        ["resend/012.dev/domain changes status: pending -> verified; verify"]
    );
}

// A provider whose token failed is unread once, whatever its count of accounts, and an account
// that failed its read is unread as itself; neither plans a resource, and an account read beside
// them is planned.
#[test]
fn an_unread_provider_or_account_is_named_once_and_plans_nothing() {
    let declaration = Declared::new([
        Source {
            provider: "cloudflare",
            account: "012.dev",
            text: "",
        },
        Source {
            provider: "cloudflare",
            account: "cover.dev",
            text: "",
        },
        Source {
            provider: "github",
            account: "012-dev",
            text: "[repositories.website]",
        },
        Source {
            provider: "github",
            account: "someone",
            text: "[repositories.notes]",
        },
    ])
    .expect("the declaration");
    let missing = Failure::Refused(String::from(
        "secret `accounts/cloudflare/token.secret` not found",
    ));
    let refused = Failure::Refused(String::from("404: Not Found"));
    let github = BTreeMap::from([
        (String::from("012-dev"), Err(refused.clone())),
        (String::from("someone"), Ok(Listing::default())),
    ]);
    let held = Held::from([
        (Provider::Cloudflare, Err(missing.clone())),
        (Provider::Forge(Forge::Github), Ok(github)),
    ]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        plan.unread(),
        [
            (Subject::Provider(Provider::Cloudflare), missing),
            (
                Subject::Account(Provider::Forge(Forge::Github), String::from("012-dev")),
                refused
            ),
        ]
    );
    assert_eq!(lines(&plan), ["github/someone/repository/notes new "]);
}

// Creations and changes run in the kinds' order, and removals after them in reverse.
#[test]
fn removals_follow_every_creation_in_reverse() {
    let declaration = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "[repositories.website]",
    }])
    .expect("the declaration");
    let listed = |kind: forge::Kind, id: &str| Listed {
        kind: Kind::Forge(kind),
        id: id.to_owned(),
        fields: BTreeMap::new(),
    };
    let accounts = BTreeMap::from([(
        String::from("012-dev"),
        Ok(vec![
            listed(
                forge::Kind::DeployKey {
                    repository: "old".into(),
                    title: "deploy".into(),
                },
                "41",
            ),
            listed(forge::Kind::Repository { name: "old".into() }, "23"),
            listed(
                forge::Kind::Membership {
                    user: "someone".into(),
                },
                "012-dev/someone",
            ),
        ]
        .into()),
    )]);
    let plan = Plan::new(
        declaration.resources(),
        &Held::from([(Provider::Forge(Forge::Github), Ok(accounts))]),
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
            "github/012-dev/deploy_key/old/deploy removed",
            "github/012-dev/repository/old removed",
            "github/012-dev/membership/someone removed",
        ]
    );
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

/// Returns a record of `012.dev` held as `id`, of `type`, `name` and `content`, with `fields`,
/// marked as [`locket`]'s.
fn record(id: &str, r#type: &str, name: &str, content: &str, fields: Json) -> Listed {
    let mut held = self::fields(fields);
    held.insert(String::from("content"), json!(content));
    held.insert(String::from("comment"), json!(mark()));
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

// A record's defaults are declared where its file leaves them out: one proxied outside locket
// is a change, which discloses the origin; one held at the defaults is unchanged.
#[test]
fn a_kinds_defaults_are_compared_as_declared() {
    let declaration = records(json!({
        "012.dev": [{ "type": "A", "content": "192.0.2.1" }],
        "www.012.dev": [{ "type": "A", "content": "192.0.2.1" }],
    }));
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
}

// A creation whose declared fields an undeclared resource of its kind holds may be a rename,
// and is named so; one that declares nothing beyond its kind's defaults, a TXT record keyed by
// its content among the apex's, is no rename. What the zone's answers hold that locket does not
// read is named once for the provider.
#[test]
fn a_possible_rename_and_unread_members_are_noted() {
    let declaration = records(json!({ "012.dev": [
        { "type": "MX", "content": "new.example", "priority": 5 },
        { "type": "TXT", "content": "new" },
    ] }));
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
            "cloudflare cloudflare returns unread fields: result[].comment, result[].tags",
            "cloudflare/012.dev/dns_record/MX/012.dev may rename \
             cloudflare/012.dev/dns_record/MX/mail.012.dev",
        ]
    );
}

// A resource whose own read failed is failed with why, and the rest of its account is planned;
// what the provider says of the account or of one resource is a note of it.
#[test]
fn a_failed_read_of_one_resource_fails_it_alone_and_a_providers_notes_are_shown() {
    let declaration = Declared::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        text: "[settings]\nssl = \"strict\"\nwaf = \"on\"",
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

/// Returns the declaration of the zone `012.dev` holding `records`, as [`locket`] states them.
fn records(records: Json) -> Declared {
    let stated = serde_json::from_value(records).expect("the locket's records");
    Declared::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        text: "",
    }])
    .expect("the zone")
    .with_requirements(&locket(), &stated, &BTreeMap::new(), &Keys::default())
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
// change of it.
#[test]
fn a_records_changed_content_alone_at_its_name_is_a_change() {
    let declaration = records(json!({ "_dmarc.012.dev": [
        { "type": "TXT", "content": "v=DMARC1; p=quarantine; rua=mailto:dmarc@012.dev" },
    ] }));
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
}

// Records of a type and name several of which are declared or held are matched by content: a
// declared content no held record holds is new, and a held one no declaration states is
// removed.
#[test]
fn records_several_at_a_name_are_matched_by_content() {
    let declaration = records(json!({ "012.dev": [
        { "type": "TXT", "content": "v=spf1 -all" },
        { "type": "TXT", "content": "site-verification=new" },
    ] }));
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
            "cloudflare/012.dev/dns_record/TXT/012.dev site-verification=new new comment: <mark>, \
             proxied: false, ttl: 1",
            "cloudflare/012.dev/dns_record/TXT/012.dev v=spf1 -all unchanged ",
            "cloudflare/012.dev/dns_record/TXT/012.dev site-verification=old removed comment: \
             <mark>, content: site-verification=old, proxied: false, ttl: 1",
        ]
    );
    assert!(
        plan.entries()
            .iter()
            .all(|entry| !matches!(entry.change, Change::Update { .. }))
    );
}

// Where a name holds one record of a type, undeclared, and declares one new record of that type,
// the zone declares at most one and holds at most one there: they are one record, and the held
// record's content is changed to the declared one.
#[test]
fn a_record_declared_where_one_undeclared_is_held_changes_it() {
    let declaration = records(json!({ "012.dev": [{ "type": "TXT", "content": "v=spf1 -all" }] }));
    let held = zone(vec![txt("t1", "012.dev", "site-verification=abc")], &[]);
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan),
        [
            "cloudflare/012.dev/dns_record/TXT/012.dev changes content: site-verification=abc -> \
          v=spf1 -all"
        ]
    );
}

// A CNAME, the one record at its name, is a change of its target where held with another, and
// unchanged where held with its own in another case.
#[test]
fn a_cname_is_one_record_at_its_name() {
    let declaration = records(json!({
        "send.012.dev": [{ "type": "CNAME", "content": "a.example.net" }],
        "www.012.dev": [{ "type": "CNAME", "content": "012.dev" }],
    }));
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
// declared unarchived, it is first a change of `archived` alone, and its other fields
// compare on the next plan. A repository held unarchived compares every field.
#[test]
fn an_archived_repository_compares_archived_alone() {
    let declaration = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "[repository]\nhas_wiki = false\n[repositories.docs]\narchived = true\ndescription = \"Docs\"\n[repositories.map]\n[repositories.revived]\narchived = false\ndescription = \"new\"\n[repositories.live]",
    }])
    .expect("the declaration");
    let repository = |name: &str, archived: bool, description: &str| {
        github(
            forge::Kind::Repository { name: name.into() },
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
    assert!(plan.notes().is_empty(), "{:?}", plan.notes());
}

// A membership's role is compared, raised to `admin`, an owner of the organization, or lowered
// to `member`, and created with either.
#[test]
fn a_github_membership_role_is_compared() {
    let declaration = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "[members.raised]\nrole = \"admin\"\n[members.lowered]\nrole = \"member\"\n\
                  [members.owner]\nrole = \"admin\"\n[members.joined]\nrole = \"member\"",
    }])
    .expect("the declaration");
    let membership = |user: &str, role: &str| {
        github(
            forge::Kind::Membership { user: user.into() },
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
}

// A declared field the provider's answer does not hold is never equal: it is not compared, and
// the plan notes it on its resource. The fields the answer holds compare as ever.
#[test]
fn a_declared_field_the_answer_lacks_is_noted_and_not_compared() {
    let declaration = Declared::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        text: "bot-management = { fight_mode = true, ai_training = \"block\" }",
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
            String::from("ai_training is not returned")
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

// A setting the zone does not hold cannot be created: its step fails.
#[test]
fn a_setting_the_zone_lacks_fails() {
    let declaration = Declared::new([Source {
        provider: "cloudflare",
        account: "012.dev",
        text: "settings = { no_such_setting = \"on\" }",
    }])
    .expect("the declaration");
    let accounts = BTreeMap::from([(String::from("012.dev"), Ok(Listing::default()))]);
    let held = Held::from([(Provider::Cloudflare, Ok(accounts))]);
    let plan = Plan::new(declaration.resources(), &held);
    let entries = plan.entries();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].word(), "failed");
}

// A held resource of a kind the provider creates on request is removed where no declaration
// names it, and one of a kind that exists with its parent is not planned.
#[test]
fn only_a_kind_created_on_request_is_removed() {
    let listed = |kind: forge::Kind| github(kind, "1", json!({}));
    let held = owner(vec![
        listed(forge::Kind::Organization),
        listed(forge::Kind::Membership {
            user: "someone".into(),
        }),
    ]);
    let declaration = Declared::new([Source {
        provider: "github",
        account: "012-dev",
        text: "",
    }])
    .expect("the declaration");
    let plan = Plan::new(declaration.resources(), &held);
    assert_eq!(
        lines(&plan)
            .iter()
            .filter(|line| !line.contains(" unchanged"))
            .collect::<Vec<_>>(),
        ["github/012-dev/membership/someone removed "]
    );
}
