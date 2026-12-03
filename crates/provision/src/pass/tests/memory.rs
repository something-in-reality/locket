//! The pass's rules that hold of every provider, against accounts held in memory: what each read
//! lists, and what each change answers.

use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;

use serde_json::{Value as Json, json};

use super::{DMARC, DOMAINS, SEND, declaration, mark, pass, words};
use crate::Error;
use crate::declared::Declared;
use crate::forge::{self, Forge};
use crate::http::{Call, Failure};
use crate::pass::{Accounts, Clients};
use crate::plan::{Fields, Listed, Listing, Subject, shown};
use crate::provider::{self, DynProvider};
use crate::resource::{Kind, Provider, Resource};
use crate::{cloudflare, fixtures, resend};

/// An account's client held in memory: what each read lists, in turn, the last for every read
/// after it; what each change answers, in turn; and each change asked of it.
#[derive(Debug, Clone, Default)]
struct Memory(Rc<Held>);

/// What a [`Memory`] holds.
#[derive(Debug, Default)]
struct Held {
    reads: RefCell<VecDeque<Vec<Listed>>>,
    answers: RefCell<VecDeque<Call<Listed>>>,
    changes: RefCell<Vec<String>>,
}

impl Memory {
    /// Returns the account that lists each of `reads` in turn, and answers each change with each
    /// of `answers` in turn.
    fn new<const R: usize, const A: usize>(
        reads: [Vec<Listed>; R],
        answers: [Call<Listed>; A],
    ) -> Memory {
        Memory(Rc::new(Held {
            reads: RefCell::new(reads.into()),
            answers: RefCell::new(answers.into()),
            changes: RefCell::default(),
        }))
    }

    /// Returns each change asked of the account: `<verb> <kind> [<id>]: <fields>`.
    fn changes(&self) -> Vec<String> {
        self.0.changes.borrow().clone()
    }

    /// Holds `change` as asked, and returns the next answer.
    fn answer(&self, change: String) -> Call<Listed> {
        self.0.changes.borrow_mut().push(change);
        let answer = self.0.answers.borrow_mut().pop_front();
        answer.expect("an answer of each change")
    }
}

impl provider::Provider for Memory {
    type Kind = Kind;

    fn kind(kind: &Kind) -> Option<&Kind> {
        Some(kind)
    }

    async fn read(&self, _: &[&Kind]) -> Call<Listing> {
        let mut reads = self.0.reads.borrow_mut();
        let listed = if reads.len() > 1 {
            reads.pop_front()
        } else {
            reads.front().cloned()
        };
        Ok(listed.unwrap_or_default().into())
    }

    async fn create(&self, kind: &Kind, fields: &Fields<Json>) -> Call<Listed> {
        self.answer(format!("create {}: {}", kind.own(), shown(fields)))
    }

    async fn update(&self, kind: &Kind, held: &Listed, fields: &Fields<Json>) -> Call<Listed> {
        let change = format!("update {} {}: {}", kind.own(), held.id, shown(fields));
        self.answer(change)
    }

    async fn delete(&self, kind: &Kind, id: &str) -> Call<()> {
        self.answer(format!("delete {} {id}", kind.own())).map(drop)
    }
}

/// The accounts of `declaration`, each read and changed in the memory `memories` gives it by
/// its provider and name.
fn in_memory(declaration: &Declared, memories: &[(Provider, &str, &Memory)]) -> Accounts<'static> {
    let mut clients: BTreeMap<Provider, Clients<'static>> = BTreeMap::new();
    for (provider, account, memory) in memories {
        if let Ok(clients) = clients.entry(*provider).or_insert(Ok(BTreeMap::new())) {
            let client: Box<dyn DynProvider> = Box::new((*memory).clone());
            clients.insert(String::from(*account), client);
        }
    }
    Accounts {
        clients,
        declaration: declaration.clone(),
    }
}

/// Returns the object of `kind` held as `id` with `fields`.
fn listed(kind: Kind, id: &str, fields: Json) -> Listed {
    Listed {
        kind,
        id: id.into(),
        fields: fixtures::given(fields),
    }
}

/// Returns the zone's record `id`, of `type` at `name` holding `content`, automatic and unproxied.
fn record(id: &str, r#type: &str, name: &str, content: &str) -> Listed {
    let kind = cloudflare::Kind::DnsRecord {
        r#type: r#type.into(),
        name: name.into(),
        content: Some(content.into()),
    };
    let fields = json!({ "content": content, "ttl": 1, "proxied": false, "comment": mark() });
    listed(Kind::Cloudflare(kind), id, fields)
}

/// Returns the zone's setting `id` holding `value`.
fn setting(id: &str, value: &str) -> Listed {
    let kind = Kind::Cloudflare(cloudflare::Kind::Setting { id: id.into() });
    listed(kind, &format!("012.dev/{id}"), json!({ "value": value }))
}

/// Returns the zone's bot management holding `fields`.
fn bot_management(fields: Json) -> Listed {
    listed(
        Kind::Cloudflare(cloudflare::Kind::BotManagement),
        "zone-1",
        fields,
    )
}

/// Returns the Resend domain `id` in `region`, in `status`.
fn domain(id: &str, region: &str, status: &str) -> Listed {
    let fields = json!({ "region": region, "status": status });
    listed(Kind::Resend(resend::Kind::Domain), id, fields)
}

/// Bot management as a zone on Cloudflare's per-category AI controls holds it.
fn per_category() -> Json {
    json!({
        "enable_js": false, "fight_mode": false, "ai_bots_protection": "disabled",
        "content_bots_protection": "disabled", "crawler_protection": "disabled",
        "ai_training": "disallow", "ai_search": "disabled", "ai_user": "only_on_ad_pages",
        "ai_agents": {
            "anthropic_agent": "disabled", "google_agent": "disabled", "instinct": "disabled",
            "muse": "disabled", "openai_agent": "disabled",
        },
        "is_robots_txt_managed": false, "bot_preference_sync_enabled": false,
        "cf_robots_variant": "policy_only", "ai_bots_migration_opt_out": false,
        "using_latest_model": true,
    })
}

// Each account's changes are its own: a change that fails stops its account at its step, and a
// kind whose plan holds a failure makes no change in its account; the other accounts' changes
// are made.
#[tokio::test]
async fn a_failure_stops_its_own_account_alone() {
    let declaration = declaration(&[
        DOMAINS[0],
        DOMAINS[1],
        (
            "cloudflare",
            "012.dev",
            &["settings = { no_such_setting = \"on\" }"],
        ),
    ]);
    let refused = Memory::new(
        [vec![]],
        [Err(Failure::Refused(String::from("403: restricted")))],
    );
    let created = Memory::new([vec![]], [Ok(domain("d-3", "us-east-1", "not_started"))]);
    let zone = Memory::new([vec![]], []);
    let accounts = in_memory(
        &declaration,
        &[
            (Provider::Resend, "012.dev", &refused),
            (Provider::Resend, "mail.012.dev", &created),
            (Provider::Cloudflare, "012.dev", &zone),
        ],
    );
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("stopped") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        [
            "cloudflare/012.dev at cloudflare setting: plan failed",
            "resend/012.dev failed at resend domain"
        ]
    );
    assert_eq!(
        lines,
        [
            "resend/012.dev/domain failed refused: 403: restricted",
            "resend/mail.012.dev/domain created region: us-east-1, status: verified",
        ]
    );
    assert!(zone.changes().is_empty());
}

// A change the provider accepts and does not make fails its resource, naming each field sent
// with the value the provider kept, and stops its account; the changes before it stand.
#[tokio::test]
async fn a_change_the_provider_accepts_and_does_not_make_fails() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        &[r#"
        settings = { ssl = "strict" }
        bot-management = { fight_mode = false, enable_js = false, ai_bots_protection = "block" }
        "#],
    )]);
    let zone = Memory::new(
        [vec![setting("ssl", "full"), bot_management(per_category())]],
        [
            Ok(setting("ssl", "strict")),
            Ok(bot_management(per_category())),
        ],
    );
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    let bot = plan.entries().last().expect("bot management");
    assert_eq!(bot.detail(), "ai_bots_protection: disabled -> block");
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("stopped") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        ["cloudflare/012.dev failed at cloudflare bot_management"]
    );
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/setting/ssl updated value: strict",
            "cloudflare/012.dev/bot_management failed cloudflare accepted the change and kept \
             ai_bots_protection: disabled",
        ]
    );
}

// A resource whose entry changed between the plan and the pass is left alone and named with its
// new entry; the pass reads the account again first, and the change shown is not made.
#[tokio::test]
async fn a_resource_changed_since_the_plan_is_left_alone() {
    let declaration = declaration(&[DOMAINS[1]]);
    let mail = Memory::new(
        [
            vec![domain("d-3", "us-east-1", "pending")],
            vec![domain("d-3", "us-east-1", "failed")],
        ],
        [],
    );
    let accounts = in_memory(&declaration, &[(Provider::Resend, "mail.012.dev", &mail)]);
    let plan = accounts.plan().await;
    assert_eq!(words(&plan), ["resend/mail.012.dev/domain changes"]);
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("left") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        ["resend/mail.012.dev/domain changed since the plan"]
    );
    assert_eq!(
        lines,
        [
            "resend/mail.012.dev/domain left changed since the plan, now changes status: failed \
          -> verified; verify"
        ]
    );
    assert!(mail.changes().is_empty());
}

// A removal the provider answers absent is confirmed by a read of its account: gone, it is done
// and said to be absent already; still held, the removal fails with the provider's answer, as a
// token without permission is answered not found, and stops its account.
#[tokio::test]
async fn a_removal_answered_absent_is_done_only_once_a_read_confirms_it() {
    let declaration = declaration(&[("cloudflare", "012.dev", &[])]);
    let stale = || vec![record("old-1", "TXT", "old.012.dev", "\"stale\"")];
    let absent = || {
        Err(Failure::Absent(String::from(
            "404: 81044: Record does not exist.",
        )))
    };
    let record = "cloudflare/012.dev/dns_record/TXT/old.012.dev";
    let gone = Memory::new([stale(), stale(), vec![]], [absent()]);
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &gone)]);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [format!(
            "{record} absent already; 404: 81044: Record does not exist."
        )]
    );

    let still = Memory::new([stale()], [absent()]);
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &still)]);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("stopped") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        ["cloudflare/012.dev failed at cloudflare dns_record deletion"]
    );
    assert_eq!(
        lines,
        [format!(
            "{record} failed refused: still held after a not-found answer: 404: 81044: Record \
             does not exist."
        )]
    );
}

// A removal whose object is gone when the pass reads the account again is absent already, and
// nothing is asked of the provider.
#[tokio::test]
async fn a_removal_gone_since_the_plan_is_absent_already() {
    let declaration = declaration(&[("cloudflare", "012.dev", &[])]);
    let zone = Memory::new(
        [
            vec![record("old-1", "TXT", "old.012.dev", "\"stale\"")],
            vec![],
        ],
        [],
    );
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        ["cloudflare/012.dev/dns_record/TXT/old.012.dev removed"]
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        ["cloudflare/012.dev/dns_record/TXT/old.012.dev absent already"]
    );
    assert!(zone.changes().is_empty());
}

// Two held records of one type, name and content fail their kind alone: the zone's setting is
// still set, and no record is changed.
#[tokio::test]
async fn two_objects_of_one_name_block_their_kind_alone() {
    let declaration = declaration(&[
        (
            "cloudflare",
            "012.dev",
            &["settings = { ssl = \"strict\" }"],
        ),
        ("locket", "012.dev", &[SEND]),
    ]);
    let zone = Memory::new(
        [vec![
            record("c-1", "CNAME", "send.012.dev", "a.example.net"),
            record("c-2", "CNAME", "send.012.dev", "a.example.net"),
            setting("ssl", "full"),
        ]],
        [Ok(setting("ssl", "strict"))],
    );
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("blocked") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        ["cloudflare/012.dev at cloudflare dns_record: plan failed"]
    );
    assert_eq!(
        lines,
        ["cloudflare/012.dev/setting/ssl updated value: strict"]
    );
    assert_eq!(
        zone.changes(),
        ["update setting/ssl 012.dev/ssl: value: strict"]
    );
}

// An object the provider creates under a name its declaration does not find fails its create,
// as the next plan would create it again.
#[tokio::test]
async fn an_object_created_under_another_name_fails() {
    let declaration = declaration(&[
        ("cloudflare", "012.dev", &[]),
        ("locket", "012.dev", &[SEND]),
    ]);
    let zone = Memory::new(
        [vec![]],
        [Ok(record(
            "c-1",
            "CNAME",
            "mail.012.dev",
            "send.example.net",
        ))],
    );
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    assert!(passed.is_err());
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/dns_record/CNAME/send.012.dev failed cloudflare holds it as \
          cloudflare/012.dev/dns_record/CNAME/mail.012.dev send.example.net, not under its \
          declared name"
        ]
    );
}

/// Returns the zone holding the record `dmarc-1`, `_dmarc.012.dev` with `v=DMARC1; p=none`,
/// which its update answers holding `answered`.
fn dmarc_held(answered: &str) -> Memory {
    let held = record("dmarc-1", "TXT", "_dmarc.012.dev", "v=DMARC1; p=none");
    let updated = record("dmarc-1", "TXT", "_dmarc.012.dev", answered);
    Memory::new([vec![held]], [Ok(updated)])
}

// A record alone at its type and name, declared and held with another content, is changed in
// place: its content is set on the held record's id, and nothing is created or deleted.
#[tokio::test]
async fn a_records_changed_content_is_updated_in_place() {
    let declaration = declaration(&[
        ("cloudflare", "012.dev", &[]),
        ("locket", "012.dev", &[DMARC]),
    ]);
    let zone = dmarc_held("v=DMARC1; p=quarantine");
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        ["cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev changes"]
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev updated content: v=DMARC1; \
             p=quarantine"
        ]
    );
    assert_eq!(
        zone.changes(),
        ["update dns_record/TXT/_dmarc.012.dev dmarc-1: content: v=DMARC1; p=quarantine"]
    );
}

// A content update the provider accepts and keeps the old content of fails its change.
#[tokio::test]
async fn a_content_update_the_provider_keeps_fails() {
    let declaration = declaration(&[
        ("cloudflare", "012.dev", &[]),
        ("locket", "012.dev", &[DMARC]),
    ]);
    let zone = dmarc_held("v=DMARC1; p=none");
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    assert!(passed.is_err());
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev failed cloudflare accepted the \
             change and kept content: v=DMARC1; p=none"
        ]
    );
}

// A declared field the provider's answer lacks is noted and never sent; the fields it holds are
// set.
#[tokio::test]
async fn a_declared_field_the_answer_lacks_is_not_sent() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        &["bot-management = { fight_mode = true, ai_training = \"block\" }"],
    )]);
    let zone = Memory::new(
        [vec![bot_management(json!({ "fight_mode": false }))]],
        [Ok(bot_management(json!({ "fight_mode": true })))],
    );
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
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
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        ["cloudflare/012.dev/bot_management updated fight_mode: true"]
    );
    assert_eq!(
        zone.changes(),
        ["update bot_management zone-1: fight_mode: true"]
    );
}

// After an update, each field not sent holds the value it held before: one the provider changed
// fails the change, naming the field as held before and after, and stops its account.
#[tokio::test]
async fn a_field_not_sent_that_changes_fails_the_update() {
    let declaration = declaration(&[(
        "cloudflare",
        "012.dev",
        &["bot-management = { ai_bots_protection = \"block\" }"],
    )]);
    let mut reset = per_category();
    reset["ai_bots_protection"] = json!("block");
    reset["ai_search"] = json!("block");
    reset.as_object_mut().expect("an object").remove("ai_user");
    let zone = Memory::new(
        [vec![bot_management(per_category())]],
        [Ok(bot_management(reset))],
    );
    let accounts = in_memory(&declaration, &[(Provider::Cloudflare, "012.dev", &zone)]);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("stopped") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        ["cloudflare/012.dev failed at cloudflare bot_management"]
    );
    assert_eq!(
        lines,
        [
            "cloudflare/012.dev/bot_management failed cloudflare changed a field not sent: \
             ai_search: disabled -> block, ai_user: only_on_ad_pages -> none"
        ]
    );
}

// A removal whose name holds another object when the pass reads the account again is left alone
// and named, and nothing is asked of the provider: the plan showed another object.
#[tokio::test]
async fn a_removal_whose_name_holds_another_object_is_left_alone() {
    let declaration = declaration(&[("github", "012-dev", &[])]);
    let repository = |id: &str| {
        let kind = Kind::Forge(forge::Kind::Repository { name: "old".into() });
        listed(kind, id, json!({ "archived": false, "description": "" }))
    };
    let owner = Memory::new([vec![repository("23")], vec![repository("24")]], []);
    let accounts = in_memory(
        &declaration,
        &[(Provider::Forge(Forge::Github), "012-dev", &owner)],
    );
    let plan = accounts.plan().await;
    assert_eq!(words(&plan), ["github/012-dev/repository/old removed"]);
    let (passed, lines) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("left") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        ["github/012-dev/repository/old changed since the plan"]
    );
    assert_eq!(
        lines,
        [
            "github/012-dev/repository/old left changed since the plan, now removed archived: \
             false, description: ; archive"
        ]
    );
    assert!(owner.changes().is_empty());
}

/// The zone `012.dev` and the project of the cloud host `forge`, of the locket `dev`, which
/// names `forge.012.dev` and lists an MX record of the zone.
fn forge() -> Declared {
    let host = crate::google_cloud::Host {
        name: String::from("forge"),
        project: String::from(fixtures::PROJECT),
        zone: "us-central1-a".parse().expect("a zone"),
        machine_type: String::from("c4a-standard-4"),
        disk: 100,
        architecture: crate::google_cloud::Architecture::Arm64,
        ports: Vec::new(),
        store: false,
        snapshots: None,
        restore: None,
    };
    let required: crate::Requirements = serde_json::from_value(json!({
        "names": ["forge.012.dev"],
        "dns": { "012.dev": [{ "type": "MX", "name": null, "content": "forge.012.dev",
                               "priority": 10 }] },
        "ports": [],
        "resend": {},
        "buckets": {},
    }))
    .expect("the requirements");
    declaration(&[
        ("cloudflare", "012.dev", &[]),
        (
            "google-cloud",
            fixtures::PROJECT,
            &["number = 123456789012"],
        ),
    ])
    .with_hosts(&fixtures::dev(), [host])
    .expect("the cloud host")
    .with_requirements(
        &fixtures::dev(),
        &crate::dns::Records::new(),
        &BTreeMap::from([("forge".parse().expect("a name"), required)]),
        &crate::Keys::default(),
    )
    .expect("the requirements")
}

/// Returns each Google Cloud resource of `declaration` as Compute answers its creation, in the
/// pass's order, its address reserved as `203.0.113.7`.
fn created(declaration: &Declared) -> Vec<Listed> {
    let project = declaration
        .resources()
        .iter()
        .filter(|(resource, _)| resource.kind.provider() == Provider::GoogleCloud);
    project
        .map(|(resource, fields)| {
            let mut fields = fields.clone();
            if let Kind::GoogleCloud(crate::google_cloud::Kind::Address { .. }) = resource.kind {
                fields.insert(String::from("address"), json!("203.0.113.7"));
            }
            Listed {
                kind: resource.kind.clone(),
                id: resource.kind.key(),
                fields,
            }
        })
        .collect()
}

// A record a host's name derives waits on the address its cloud host's project reserves: the
// plan shows it pending, and the pass makes it in a second round, once the first reserved the
// address. Where the address is still not held, the pass stops naming what the record waits on.
#[tokio::test]
async fn a_pending_record_is_made_once_its_address_exists() {
    let declaration = forge();
    let mark = format!("locket {} forge", fixtures::dev().id);
    let marked = |id: &str, r#type: &str, name: &str, content: &str, extra: Json| {
        let mut listed = record(id, r#type, name, content);
        listed.fields.insert(String::from("comment"), json!(mark));
        listed.fields.extend(fixtures::given(extra));
        Ok(listed)
    };
    let project = created(&declaration);
    let zone = Memory::new(
        [vec![]],
        [
            marked(
                "m1",
                "MX",
                "012.dev",
                "forge.012.dev",
                json!({ "priority": 10 }),
            ),
            marked("a1", "A", "forge.012.dev", "203.0.113.7", json!({})),
        ],
    );
    let compute = Memory::new(
        [vec![], vec![], project.clone()],
        [
            Ok(project[0].clone()),
            Ok(project[1].clone()),
            Ok(project[2].clone()),
            Ok(project[3].clone()),
        ],
    );
    let accounts = in_memory(
        &declaration,
        &[
            (Provider::Cloudflare, "012.dev", &zone),
            (Provider::GoogleCloud, fixtures::PROJECT, &compute),
        ],
    );
    let plan = accounts.plan().await;
    let pending = plan
        .entries()
        .iter()
        .find(|entry| matches!(entry.change, crate::plan::Change::Pending { .. }))
        .expect("the address record");
    assert_eq!(
        format!(
            "{} {} {}",
            pending.resource,
            pending.word(),
            pending.detail()
        ),
        "cloudflare/012.dev/dns_record/A/forge.012.dev new known once \
         google-cloud/acme-infra/address/us-central1/forge exists"
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("both rounds");
    assert_eq!(
        lines.last().map(String::as_str),
        Some(
            "cloudflare/012.dev/dns_record/A/forge.012.dev created comment: \
             locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34 forge, \
             content: 203.0.113.7, proxied: false, ttl: 1"
        )
    );
    assert_eq!(zone.changes().len(), 2);

    let zone = Memory::new(
        [vec![]],
        [marked(
            "m1",
            "MX",
            "012.dev",
            "forge.012.dev",
            json!({ "priority": 10 }),
        )],
    );
    let refused = Err(Failure::Refused(String::from("403: quota")));
    let compute = Memory::new([vec![]], [Ok(project[0].clone()), refused]);
    let accounts = in_memory(
        &declaration,
        &[
            (Provider::Cloudflare, "012.dev", &zone),
            (Provider::GoogleCloud, fixtures::PROJECT, &compute),
        ],
    );
    let plan = accounts.plan().await;
    let (passed, _) = pass(&accounts, &plan).await;
    let Error::Stopped(stopped) = passed.expect_err("stopped") else {
        panic!("the pass stops");
    };
    assert_eq!(
        stopped,
        [
            "google-cloud/acme-infra failed at google-cloud address, skipped google-cloud firewall, google-cloud instance",
            "cloudflare/012.dev/dns_record/A/forge.012.dev still waits on google-cloud/acme-infra/address/us-central1/forge"
        ]
    );
}
