//! Cloudflare's kinds against its API served on loopback, the records the declaration requires
//! of a zone, and its accounts through the engine.

use std::collections::{BTreeMap, BTreeSet};

use declaration::dns::{Domain, Records};
use expect_test::expect;
use identity::Name;
use secrecy::SecretString;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::required::dkim;
use super::{Access, Cloudflare, Declaration, File, bot_management, bucket, record, setting};
use crate::engine::{
    Accounts, Context, Held, Kind, Known, Observed, Refused, observe, plan, render,
};
use crate::google_cloud::{self, AddressState};
use crate::http::Failure;
use crate::locket::{Host, Locket};
use crate::resend::{self, Resend};

const TOKEN: &str = "cloudflare-test-token";
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

/// The id of the tests' locket, `dev`.
const ID: &str = "8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34";

fn token() -> SecretString {
    SecretString::from(TOKEN)
}

fn api(server: &MockServer) -> String {
    format!("{}/", server.uri())
}

/// The access of the zone `012.dev`, whose file is `file`, reading the records the locket `own`
/// marks.
fn zone_access(server: &MockServer, file: &str) -> Access {
    let file: File = toml::from_str(file).expect("a zone's file");
    Access::new("012.dev", &file, token(), &api(server), Some("own"))
}

/// The access of the Cloudflare account, whose file is `file`.
fn account_access(server: &MockServer, file: &str) -> Access {
    let file: File = toml::from_str(file).expect("an account's file");
    Access::new(ACCOUNT, &file, token(), &api(server), None)
}

async fn zone(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/zones"))
        .and(query_param("name", "012.dev"))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(answer(json!([{ "id": "z1", "name": "012.dev" }])))
        .mount(server)
        .await;
}

fn page(result: Json) -> ResponseTemplate {
    let count = result.as_array().map_or(0, Vec::len);
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
        "result_info": { "page": 1, "per_page": 100, "count": count, "total_count": count,
                         "total_pages": 1 },
    }))
}

/// Writes held objects one to a line: key, id and state.
fn shown<K: Kind>(held: &[Held<K>]) -> String
where
    K::State: serde::Serialize,
{
    held.iter()
        .map(|held| {
            let state = serde_json::to_string(&held.state).expect("a state");
            format!("{} #{} {state}\n", held.key, held.id)
        })
        .collect()
}

fn dns(r#type: &str, name: &str, content: &str) -> Json {
    json!({ "id": format!("{}-{name}", r#type.to_lowercase()), "type": r#type, "name": name,
            "content": content, "ttl": 1, "proxied": false })
}

fn state(content: &str) -> record::State {
    record::State {
        content: content.to_owned(),
        ttl: 1,
        proxied: false,
        priority: None,
        comment: Some(String::from("locket own web")),
    }
}

/// Returns the key of the record of `type` at `name` holding `content`.
fn each(r#type: &str, name: &str, content: &str) -> record::Key {
    record::Key::Each {
        r#type: r#type.to_owned(),
        name: name.to_owned(),
        content: content.to_owned(),
    }
}

// A record is read in its normal form: its name in full, a host name, TXT text and AAAA address
// as they compare, and its mark kept only where the comment is one. A record another locket
// marks is not listed.
#[tokio::test]
async fn records_list_in_their_normal_form() {
    let server = MockServer::start().await;
    zone(&server).await;
    let marked = |mut record: Json, comment: &str| {
        record["comment"] = json!(comment);
        record
    };
    let mut mx = dns("MX", "012.dev", "Mail.012.dev.");
    mx["priority"] = json!(10);
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([
            marked(dns("A", "www", "192.0.2.1"), "locket own web"),
            marked(
                dns("CNAME", "Alias.012.dev.", "Target.Example.NET."),
                "hello"
            ),
            dns("TXT", "012.dev", r#""v=spf1 " "-all""#),
            dns("AAAA", "v6.012.dev", "2001:0db8:0:0:0:0:0:1"),
            mx,
            marked(dns("A", "other.012.dev", "192.0.2.9"), "locket other web"),
        ])))
        .mount(&server)
        .await;
    let access = zone_access(&server, "");
    let listing = record::Kind::list(&access, &[]).await.expect("listed");
    expect![[r#"
        A/www.012.dev 192.0.2.1 #a-www {"content":"192.0.2.1","ttl":1,"proxied":false,"priority":null,"comment":"locket own web"}
        CNAME/alias.012.dev target.example.net #cname-Alias.012.dev. {"content":"target.example.net","ttl":1,"proxied":false,"priority":null,"comment":null}
        TXT/012.dev v=spf1 -all #txt-012.dev {"content":"v=spf1 -all","ttl":1,"proxied":false,"priority":null,"comment":null}
        AAAA/v6.012.dev 2001:db8::1 #aaaa-v6.012.dev {"content":"2001:db8::1","ttl":1,"proxied":false,"priority":null,"comment":null}
        MX/012.dev mail.012.dev #mx-012.dev {"content":"mail.012.dev","ttl":1,"proxied":false,"priority":10,"comment":null}
    "#]]
    .assert_eq(&shown(&listing.held));
}

#[tokio::test]
async fn a_record_is_created_overwritten_and_deleted() {
    let server = MockServer::start().await;
    zone(&server).await;
    let created = json!({
        "id": "r1", "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
        "proxied": false, "comment": "locket own web",
    });
    Mock::given(method("POST"))
        .and(path("/zones/z1/dns_records"))
        .and(body_json(json!({
            "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 1,
            "proxied": false, "comment": "locket own web",
        })))
        .respond_with(answer(created.clone()))
        .expect(1)
        .mount(&server)
        .await;
    let access = zone_access(&server, "");
    let key = each("A", "www.012.dev", "192.0.2.1");
    let held = record::Kind::create(&access, &key, &state("192.0.2.1"))
        .await
        .expect("created");
    assert_eq!(held.id, "r1");

    // An update keeps what the held record carries and lays the state over it.
    let mut current = created.clone();
    current["tags"] = json!(["a:b"]);
    current["zone_id"] = json!("z1");
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records/r1"))
        .respond_with(answer(current))
        .expect(1)
        .mount(&server)
        .await;
    let mut changed = created.clone();
    changed["ttl"] = json!(300);
    Mock::given(method("PUT"))
        .and(path("/zones/z1/dns_records/r1"))
        .and(body_json(json!({
            "type": "A", "name": "www.012.dev", "content": "192.0.2.1", "ttl": 300,
            "proxied": false, "comment": "locket own web", "tags": ["a:b"],
        })))
        .respond_with(answer(changed))
        .expect(1)
        .mount(&server)
        .await;
    let desired = record::State {
        ttl: 300,
        ..state("192.0.2.1")
    };
    let updated = record::Kind::update(&access, &held, &desired)
        .await
        .expect("updated");
    assert_eq!(updated.state, desired);

    Mock::given(method("DELETE"))
        .and(path("/zones/z1/dns_records/r1"))
        .respond_with(answer(json!({ "id": "r1" })))
        .expect(1)
        .mount(&server)
        .await;
    record::Kind::delete(&access, &held).await.expect("deleted");
}

#[test]
fn record_content_is_normalised_by_type() {
    for (r#type, raw, normal) in [
        ("CNAME", "Target.Example.NET.", "target.example.net"),
        ("MX", "mail.bücher.example", "mail.xn--bcher-kva.example"),
        ("NS", "NS1.Example.net", "ns1.example.net"),
        ("PTR", ".", "."),
        (
            "TXT",
            r#""v=spf1 " "include:x -all""#,
            "v=spf1 include:x -all",
        ),
        ("TXT", r#""a\"b""#, "a\"b"),
        ("TXT", "plain", "plain"),
        ("TXT", r#""open"#, r#""open"#),
        ("AAAA", "2001:0DB8:0:0::1", "2001:db8::1"),
        ("AAAA", "not an address", "not an address"),
        ("A", "192.0.2.1", "192.0.2.1"),
        (
            "CAA",
            r#"0 issue "Example.net""#,
            r#"0 issue "Example.net""#,
        ),
    ] {
        assert_eq!(record::content(r#type, raw), normal, "{type} {raw}");
    }
}

/// The locket `dev`, whose own modules state `records`, with `hosts`.
fn locket(records: Records, hosts: BTreeMap<Name, Host>) -> Locket {
    Locket {
        owner: google_cloud::Locket {
            name: String::from("dev"),
            id: String::from(ID),
            chain: BTreeSet::new(),
        },
        records,
        hosts,
    }
}

fn records(value: Json) -> Records {
    serde_json::from_value(value).expect("records")
}

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// A host stating `dns` and answering to `names`, a cloud host of `acme-infra` where `cloud`.
fn host(dns: Json, names: &[&str], cloud: bool) -> Host {
    let requirements = json!({ "names": names, "dns": dns, "ports": [], "buckets": {} });
    Host {
        requirements: serde_json::from_value(requirements).expect("requirements"),
        cloud: cloud.then(|| google_cloud::Host {
            name: String::from("mail"),
            project: String::from("acme-infra"),
            zone: "us-central1-a".parse().expect("a zone"),
            machine_type: String::from("c4a-standard-1"),
            disk: 10,
            architecture: declaration::google_cloud::Architecture::Arm64,
            ports: Vec::new(),
            store: false,
            snapshots: None,
            restore: None,
        }),
        dkim: BTreeMap::new(),
        buckets: BTreeMap::new(),
    }
}

/// The accounts of `locket`: the zone `012.dev`, and the Resend team `acme` whose file is
/// `team`, where given. None is read.
fn accounts(locket: Option<Locket>, team: Option<&str>) -> Accounts<'static> {
    let mut accounts = Accounts::new(locket);
    accounts
        .add::<Cloudflare>("012.dev", File::default(), unread())
        .expect("the zone");
    if let Some(team) = team {
        let file: resend::File = toml::from_str(team).expect("a team's file");
        accounts
            .add::<Resend>("acme", file, unread())
            .expect("the team");
    }
    accounts
}

/// Returns the failure of an account's client that does not open.
fn unread<T>() -> Result<T, Failure> {
    Err(Failure::Refused(String::from("unread")))
}

/// Returns the context of the zone `012.dev` of `accounts`, against `observed`, to `f`.
fn zone_context<T>(
    accounts: &Accounts<'_>,
    observed: &Observed,
    f: impl FnOnce(&Context<'_, Cloudflare>) -> T,
) -> T {
    let (_, file) = (accounts.files::<Cloudflare>())
        .find(|(account, _)| *account == "012.dev")
        .expect("the zone");
    f(&Context {
        account: "012.dev",
        file,
        accounts,
        observed,
    })
}

/// Returns the records the zone `012.dev` of `accounts` requires against `observed`, one to a
/// line: key, then the state, or `after` the object it waits on.
fn required(accounts: &Accounts<'_>, observed: &Observed) -> Result<String, Refused> {
    let desired = zone_context(accounts, observed, record::Kind::desired)?;
    Ok(desired
        .iter()
        .map(|(key, known)| match known {
            Known::Now(state) => {
                let state = serde_json::to_string(state).expect("a state");
                format!("{key} {state}\n")
            }
            Known::After(address) => format!("{key} after {address}\n"),
        })
        .collect())
}

/// Returns why the records the zone `012.dev` of `accounts` requires are refused.
fn refused(accounts: &Accounts<'_>) -> String {
    let refused = required(accounts, &Observed::default()).expect_err("refused");
    refused.0.to_string()
}

// The records the locket's modules and hosts state: the one of its type at its name is keyed by
// its type and name, as a CNAME always is, and two of one type at one name by their content.
// Each is marked as its source's; a host's DKIM record holds the public key derived for it.
#[test]
fn stated_records_are_keyed_by_what_shares_their_name() {
    let own = records(json!({ "012.dev": [
        { "type": "TXT", "content": "\"a\"" },
        { "type": "TXT", "content": "b" },
        { "type": "CNAME", "name": "www", "content": "Target.Example." },
    ] }));
    let dns = json!({ "012.dev": [
        { "type": "MX", "content": "mail.012.dev", "priority": 10 },
        { "type": "TXT", "name": "mail._domainkey", "dkim": "dkim" },
    ] });
    let mut mail = host(dns, &[], false);
    let key = serde_json::from_value(json!("dkim")).expect("a secret's name");
    mail.dkim.insert(key, [7; 32]);
    let locket = locket(own, BTreeMap::from([(name("mail"), mail)]));
    let accounts = accounts(Some(locket), None);
    expect![[r#"
        TXT/012.dev a {"content":"a","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"}
        TXT/012.dev b {"content":"b","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"}
        CNAME/www.012.dev {"content":"target.example","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"}
        MX/012.dev {"content":"mail.012.dev","ttl":1,"proxied":false,"priority":10,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34 mail"}
        TXT/mail._domainkey.012.dev {"content":"v=DKIM1; k=ed25519; p=BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34 mail"}
    "#]]
    .assert_eq(&required(&accounts, &Observed::default()).expect("required"));
    assert_eq!(
        dkim(&[7; 32]),
        "v=DKIM1; k=ed25519; p=BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc="
    );
}

// Without the locket's hosts a zone requires no record of them; a zone's file states none.
#[test]
fn a_zone_without_the_locket_requires_no_stated_record() {
    let accounts = accounts(None, None);
    assert_eq!(
        required(&accounts, &Observed::default()).expect("required"),
        ""
    );
}

// A cloud host's name is an address record of its address, which waits on the address until
// Compute holds it, then holds it, marked as the host's.
#[test]
fn a_hosts_name_waits_on_its_address() {
    let mail = host(json!({}), &["mail.012.dev"], true);
    let accounts = accounts(
        Some(locket(
            Records::new(),
            BTreeMap::from([(name("mail"), mail)]),
        )),
        None,
    );
    expect![[r#"
        A/mail.012.dev after google-cloud/acme-infra/address/us-central1/mail
    "#]]
    .assert_eq(&required(&accounts, &Observed::default()).expect("required"));
    let address = Held::<google_cloud::Address> {
        key: google_cloud::address_key("us-central1", "mail"),
        id: String::from("a1"),
        state: AddressState {
            address_type: String::from("EXTERNAL"),
            network_tier: String::from("PREMIUM"),
            address: Some(String::from("192.0.2.7")),
        },
    };
    let observed = Observed::default().with("acme-infra", vec![address]);
    expect![[r#"
        A/mail.012.dev {"content":"192.0.2.7","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34 mail"}
    "#]]
    .assert_eq(&required(&accounts, &observed).expect("required"));
}

// A record two sources state, a name of a host that is no cloud host, one an address record of
// another source holds, a record in no declared zone, a record Cloudflare refuses, and a
// statement of what a zone's file does not hold are refused, naming what conflicts.
#[test]
fn conflicting_statements_are_refused_naming_both() {
    let txt = json!({ "012.dev": [{ "type": "TXT", "content": "x" }] });
    let twice = locket(
        records(txt.clone()),
        BTreeMap::from([(name("mail"), host(txt, &[], false))]),
    );
    expect![[r#"duplicate record `012.dev/dns_record/TXT 012.dev`: locket `dev` and host `mail` declare it"#]]
        .assert_eq(&refused(&accounts(Some(twice), None)));
    let named = locket(
        records(json!({ "012.dev": [{ "type": "A", "name": "mail", "content": "192.0.2.1" }] })),
        BTreeMap::from([(name("mail"), host(json!({}), &["mail.012.dev"], true))]),
    );
    expect![[
        r#"name `mail.012.dev` of host `mail`: locket `dev` declares `A mail.012.dev` at it"#
    ]]
    .assert_eq(&refused(&accounts(Some(named), None)));
    let bare = locket(
        Records::new(),
        BTreeMap::from([(name("mail"), host(json!({}), &["mail.012.dev"], false))]),
    );
    expect![[r#"name `mail.012.dev` of host `mail`: only a cloud host has a public address its provider reports"#]]
        .assert_eq(&refused(&accounts(Some(bare), None)));
    let outside = locket(
        records(json!({ "example.org": [{ "type": "TXT", "content": "x" }] })),
        BTreeMap::new(),
    );
    expect![[r#"record `example.org` of locket `dev` is in no zone: declare the zone that holds it as `accounts/cloudflare/<zone>.toml`"#]]
        .assert_eq(&refused(&accounts(Some(outside), None)));
    let proxied = locket(
        records(json!({ "012.dev": [{ "type": "TXT", "content": "x", "proxied": true }] })),
        BTreeMap::new(),
    );
    let reason = refused(&accounts(Some(proxied), None));
    assert!(reason.starts_with("record of locket `dev`: "), "{reason}");

    let in_zone = toml::from_str::<File>("[[records]]\ntype = \"A\"\n").expect("parses");
    let bucket = toml::from_str::<File>("[buckets.abc]\n").expect("parses");
    for (file, field) in [(in_zone, "records"), (bucket, "buckets")] {
        let accounts = Accounts::new(None);
        let observed = Observed::default();
        let refused = record::Kind::desired(&Context {
            account: "012.dev",
            file: &file,
            accounts: &accounts,
            observed: &observed,
        })
        .expect_err("refused");
        let declaration = refused
            .0
            .downcast_ref::<Declaration>()
            .expect("a declaration");
        assert!(
            matches!(declaration, Declaration::Misplaced { field: stated, .. } if *stated == field),
            "{declaration:?}"
        );
    }
}

/// The team `acme`, which sends from `012.dev` in Tokyo.
const TEAM: &str = "[domains.\"012.dev\"]\nregion = \"ap-northeast-1\"\n";

/// The domain `012.dev` as Resend holds it in `region`, with the records it lists.
fn sending(region: &str) -> Held<resend::Domain> {
    let record = |r#type: &str, name: &str, value: &str, priority| resend::Record {
        r#type: r#type.to_owned(),
        name: name.to_owned(),
        value: value.to_owned(),
        priority,
    };
    Held {
        key: "012.dev".parse::<Domain>().expect("a name"),
        id: String::from("d1"),
        state: resend::DomainState {
            region: region.to_owned(),
            status: String::from("verified"),
            records: vec![
                record("TXT", "resend._domainkey", "p=MIGf", None),
                record(
                    "MX",
                    "send",
                    "feedback-smtp.ap-northeast-1.amazonses.com",
                    Some(10),
                ),
                record("TXT", "send", "\"v=spf1 include:amazonses.com ~all\"", None),
            ],
        },
    }
}

// A domain a Resend team lists requires the records Resend lists of it, marked as the locket's,
// once Resend holds it in its declared region; until then each record Resend's documentation
// names waits on the domain. A domain below its zone's apex is refused.
#[test]
fn a_resend_domain_requires_the_records_resend_lists() {
    let team = accounts(Some(locket(Records::new(), BTreeMap::new())), Some(TEAM));
    expect![[r#"
        TXT/resend._domainkey.012.dev after resend/acme/domain/012.dev
        MX/send.012.dev after resend/acme/domain/012.dev
        TXT/send.012.dev after resend/acme/domain/012.dev
    "#]]
    .assert_eq(&required(&team, &Observed::default()).expect("required"));
    let elsewhere = Observed::default().with("acme", vec![sending("us-east-1")]);
    let waiting = required(&team, &elsewhere).expect("required");
    assert_eq!(waiting.matches(" after ").count(), 3, "{waiting}");
    let held = Observed::default().with("acme", vec![sending("ap-northeast-1")]);
    expect![[r#"
        TXT/resend._domainkey.012.dev {"content":"p=MIGf","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"}
        MX/send.012.dev {"content":"feedback-smtp.ap-northeast-1.amazonses.com","ttl":1,"proxied":false,"priority":10,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"}
        TXT/send.012.dev {"content":"v=spf1 include:amazonses.com ~all","ttl":1,"proxied":false,"priority":null,"comment":"locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"}
    "#]]
    .assert_eq(&required(&team, &held).expect("required"));

    let below = "[domains.\"mail.012.dev\"]\nregion = \"ap-northeast-1\"\n";
    let subdomain = accounts(None, Some(below));
    expect![[r#"unsupported domain `mail.012.dev` of Resend account `acme`: only a zone's apex, `012.dev`, derives the records Resend requires"#]]
        .assert_eq(&refused(&subdomain));
}

// A stated SPF record that permits a sender, at a domain no Resend team lists, is noted; one a
// team lists, and one that permits no sender, are not.
#[test]
fn a_sending_domain_no_resend_team_lists_is_noted() {
    let spf = |text: &str| {
        let own = records(json!({ "012.dev": [{ "type": "TXT", "content": text }] }));
        Some(locket(own, BTreeMap::new()))
    };
    let notes =
        |accounts: &Accounts<'_>| zone_context(accounts, &Observed::default(), record::Kind::notes);
    let sends = "v=spf1 include:amazonses.com ~all";
    assert_eq!(
        notes(&accounts(spf(sends), None)),
        ["`012.dev` sends mail and no Resend account lists it"]
    );
    assert!(notes(&accounts(spf(sends), Some(TEAM))).is_empty());
    assert!(notes(&accounts(spf("v=spf1 -all"), None)).is_empty());
}

#[tokio::test]
async fn settings_list_the_declared_and_read_the_rest_by_id() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([
            { "id": "ssl", "value": "strict", "editable": true },
            { "id": "brotli", "value": "on" },
        ])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings/always_use_https"))
        .respond_with(answer(json!({ "id": "always_use_https", "value": "off" })))
        .expect(1)
        .mount(&server)
        .await;
    let access = zone_access(
        &server,
        "settings = { always_use_https = \"on\", ssl = \"full\" }",
    );
    let listing = setting::Kind::list(&access, &[]).await.expect("listed");
    expect![[r#"
        always_use_https #012.dev/always_use_https {"value":"off"}
        ssl #012.dev/ssl {"value":"strict"}
    "#]]
    .assert_eq(&shown(&{
        let mut held = listing.held;
        held.sort_by(|a, b| a.key.cmp(&b.key));
        held
    }));

    Mock::given(method("PATCH"))
        .and(path("/zones/z1/settings/ssl"))
        .and(body_json(json!({ "value": "full" })))
        .respond_with(answer(json!({ "id": "ssl", "value": "full" })))
        .expect(1)
        .mount(&server)
        .await;
    let desired = setting::State {
        value: json!("full"),
    };
    let held = Held {
        key: String::from("ssl"),
        id: String::from("012.dev/ssl"),
        state: setting::State {
            value: json!("strict"),
        },
    };
    let updated = setting::Kind::update(&access, &held, &desired)
        .await
        .expect("updated");
    assert_eq!(updated.state, desired);
}

// A zone's settings are stated by Cloudflare's id.
#[test]
fn declared_settings_are_stated_by_id() {
    let file = toml::from_str::<File>(
        r#"settings = { browser_cache_ttl = 30, security_header = { enabled = true } }"#,
    )
    .expect("a zone");
    let desired = desired_setting(&file);
    assert_eq!(
        desired
            .iter()
            .map(|(key, _)| key.as_str())
            .collect::<Vec<_>>(),
        ["browser_cache_ttl", "security_header"]
    );
}

fn desired_setting(file: &File) -> Vec<(String, Known<setting::State>)> {
    let accounts = Accounts::new(None);
    let observed = Observed::default();
    setting::Kind::desired(&Context {
        account: "012.dev",
        file,
        accounts: &accounts,
        observed: &observed,
    })
    .expect("declared")
}

#[tokio::test]
async fn bot_management_puts_the_fields_that_change_alone() {
    let server = MockServer::start().await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(json!({
            "fight_mode": false, "ai_training": null, "ai_agents": { "muse": "block" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let access = zone_access(&server, "bot-management = { fight_mode = false }");
    let listing = bot_management::Kind::list(&access, &[])
        .await
        .expect("listed");
    expect![[r#"
        012.dev #z1 {"ai_agents":{"muse":"block"},"fight_mode":false}
    "#]]
    .assert_eq(&shown(&listing.held));

    Mock::given(method("PUT"))
        .and(path("/zones/z1/bot_management"))
        .and(body_json(json!({
            "ai_agents": { "muse": "block", "openai_agent": "block" },
        })))
        .respond_with(answer(json!({
            "fight_mode": false, "ai_agents": { "muse": "block", "openai_agent": "block" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let held = &listing.held[0];
    let mut desired = held.state.clone();
    desired.insert(
        String::from("ai_agents"),
        json!({ "muse": "block", "openai_agent": "block" }),
    );
    bot_management::Kind::update(&access, held, &desired)
        .await
        .expect("put");
}

// A declared field the zone does not hold agrees; one it holds is laid over by its declared
// members.
#[test]
fn bot_management_states_the_held_fields_with_the_declared_changes() {
    let file = toml::from_str::<File>(
        r#"bot-management = { fight_mode = true, ai_training = "block", ai_agents = { openai_agent = "block" } }"#,
    )
    .expect("a zone");
    let accounts = Accounts::new(None);
    let observed = Observed::default();
    let desired = bot_management::Kind::desired(&Context {
        account: "012.dev",
        file: &file,
        accounts: &accounts,
        observed: &observed,
    })
    .expect("declared");
    let [(key, Known::Now(state))] = desired.as_slice() else {
        panic!("one object: {desired:?}");
    };
    assert_eq!(key, "012.dev");
    assert_eq!(state["ai_agents"], json!({ "openai_agent": "block" }));
    assert_eq!(state["fight_mode"], json!(true));
}

fn bucket_json(name: &str, location: &str, class: &str, jurisdiction: Option<&str>) -> Json {
    let mut bucket = json!({ "name": name, "location": location, "storage_class": class,
                             "creation_date": "2024-01-01T00:00:00Z" });
    if let Some(jurisdiction) = jurisdiction {
        bucket["jurisdiction"] = json!(jurisdiction);
    }
    bucket
}

fn buckets_page(buckets: Json) -> ResponseTemplate {
    answer(json!({ "buckets": buckets }))
}

#[tokio::test]
async fn buckets_list_create_patch_and_delete_in_their_jurisdiction() {
    let server = MockServer::start().await;
    let route = format!("/accounts/{ACCOUNT}/r2/buckets");
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .and(header("cf-r2-jurisdiction", "default"))
        .respond_with(buckets_page(json!([bucket_json(
            "backups", "WEUR", "Standard", None
        )])))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .and(header("cf-r2-jurisdiction", "eu"))
        .respond_with(buckets_page(json!([bucket_json(
            "archive",
            "WEUR",
            "InfrequentAccess",
            Some("eu")
        )])))
        .expect(1)
        .mount(&server)
        .await;
    let access = account_access(&server, "[buckets.archive]\njurisdiction = \"eu\"\n");
    let listing = bucket::Kind::list(&access, &[]).await.expect("listed");
    expect![[r#"
        backups #default/backups {"jurisdiction":"default","location":"weur","storage_class":"Standard"}
        archive #eu/archive {"jurisdiction":"eu","location":"weur","storage_class":"InfrequentAccess"}
    "#]]
    .assert_eq(&shown(&listing.held));

    let desired = bucket::State {
        jurisdiction: crate::cloudflare::r2::Jurisdiction::Eu,
        location: Some(String::from("weur")),
        storage_class: String::from("Standard"),
    };
    Mock::given(method("POST"))
        .and(path(route.as_str()))
        .and(header("cf-r2-jurisdiction", "eu"))
        .and(body_json(json!({
            "name": "archive", "locationHint": "weur", "storageClass": "Standard",
        })))
        .respond_with(answer(bucket_json(
            "archive",
            "WEUR",
            "Standard",
            Some("eu"),
        )))
        .expect(1)
        .mount(&server)
        .await;
    bucket::Kind::create(&access, &String::from("archive"), &desired)
        .await
        .expect("created");

    Mock::given(method("PATCH"))
        .and(path(format!("{route}/archive")))
        .and(header("cf-r2-jurisdiction", "eu"))
        .and(header("cf-r2-storage-class", "Standard"))
        .respond_with(answer(bucket_json(
            "archive",
            "WEUR",
            "Standard",
            Some("eu"),
        )))
        .expect(1)
        .mount(&server)
        .await;
    bucket::Kind::update(&access, &listing.held[1], &desired)
        .await
        .expect("patched");

    Mock::given(method("DELETE"))
        .and(path(format!("{route}/backups")))
        .and(header("cf-r2-jurisdiction", "default"))
        .respond_with(answer(json!(null)))
        .expect(1)
        .mount(&server)
        .await;
    bucket::Kind::delete(&access, &listing.held[0])
        .await
        .expect("deleted");
}

#[tokio::test]
async fn a_bucket_with_objects_is_refused_its_deletion() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path(format!("/accounts/{ACCOUNT}/r2/buckets/backups")))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "success": false, "messages": [], "result": null,
            "errors": [{ "code": 10008, "message": "The bucket you tried to delete is not empty" }],
        })))
        .mount(&server)
        .await;
    let access = account_access(&server, "");
    let held = Held::<bucket::Kind> {
        key: String::from("backups"),
        id: String::from("default/backups"),
        state: bucket::State {
            jurisdiction: crate::cloudflare::r2::Jurisdiction::Default,
            location: None,
            storage_class: String::from("Standard"),
        },
    };
    let failed = bucket::Kind::delete(&access, &held).await;
    assert!(matches!(failed, Err(Failure::Refused(_))), "{failed:?}");
}

#[test]
fn a_bucket_changes_by_replacement_where_its_jurisdiction_or_location_changes() {
    let held = bucket::State {
        jurisdiction: crate::cloudflare::r2::Jurisdiction::Default,
        location: Some(String::from("weur")),
        storage_class: String::from("Standard"),
    };
    let class = bucket::State {
        storage_class: String::from("InfrequentAccess"),
        ..held.clone()
    };
    let eu = bucket::State {
        jurisdiction: crate::cloudflare::r2::Jurisdiction::Eu,
        ..held.clone()
    };
    let enam = bucket::State {
        location: Some(String::from("enam")),
        ..held.clone()
    };
    assert!(!bucket::Kind::replaces(&held, &class));
    assert!(bucket::Kind::replaces(&held, &eu));
    assert!(bucket::Kind::replaces(&held, &enam));

    let bad = toml::from_str::<File>("[buckets.ab]\n").expect("parses");
    let accounts = Accounts::new(None);
    let observed = Observed::default();
    let refused = bucket::Kind::desired(&Context {
        account: ACCOUNT,
        file: &bad,
        accounts: &accounts,
        observed: &observed,
    })
    .expect_err("refused");
    let declaration = refused
        .0
        .downcast_ref::<Declaration>()
        .expect("a declaration");
    assert!(matches!(declaration, Declaration::Bucket { name, .. } if name == "ab"));
}

// A zone and the Cloudflare account through the engine: the zone holds a record its locket does
// not state, its own marked record, which it no longer states, and another locket's, unread; a
// setting and bot management that differ; the account holds a bucket it declares in another
// storage class and one it does not.
#[tokio::test]
async fn a_zone_and_the_account_plan_through_the_engine() {
    let server = MockServer::start().await;
    zone(&server).await;
    let mut www = dns("A", "www.012.dev", "192.0.2.1");
    www["comment"] = json!("locket own web");
    let mut other = dns("A", "theirs.012.dev", "192.0.2.9");
    other["comment"] = json!("locket other web");
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([www, other, dns("TXT", "012.dev", "old")])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/settings"))
        .respond_with(answer(json!([{ "id": "ssl", "value": "full" }])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/bot_management"))
        .respond_with(answer(json!({ "fight_mode": false })))
        .mount(&server)
        .await;
    let route = format!("/accounts/{ACCOUNT}/r2/buckets");
    Mock::given(method("GET"))
        .and(path(route.as_str()))
        .respond_with(buckets_page(json!([
            bucket_json("backups", "WEUR", "Standard", None),
            bucket_json("scratch", "ENAM", "Standard", None),
        ])))
        .mount(&server)
        .await;
    let mut accounts = Accounts::new(Some(locket(Records::new(), BTreeMap::new())));
    let zone: File =
        toml::from_str("settings = { ssl = \"strict\" }\nbot-management = { fight_mode = true }\n")
            .expect("the zone's file");
    let access = Access::new("012.dev", &zone, token(), &api(&server), Some("own"));
    accounts
        .add::<Cloudflare>("012.dev", zone, Ok(access))
        .expect("the zone");
    let account: File = toml::from_str("[buckets.backups]\nstorage_class = \"InfrequentAccess\"\n")
        .expect("the account's file");
    let access = Access::new(ACCOUNT, &account, token(), &api(&server), None);
    accounts
        .add::<Cloudflare>(ACCOUNT, account, Ok(access))
        .expect("the account");
    let observed = observe(&accounts).await;
    expect![[r#"
        cloudflare/012.dev/setting/ssl update value: full -> strict
        cloudflare/012.dev/bot_management/012.dev update fight_mode: false -> true
        cloudflare/012.dev/dns_record/A/www.012.dev 192.0.2.1 delete
        cloudflare/012.dev/dns_record/TXT/012.dev old delete
        cloudflare/0123456789abcdef0123456789abcdef/r2_bucket/backups update storage_class: Standard -> InfrequentAccess
        cloudflare/0123456789abcdef0123456789abcdef/r2_bucket/scratch delete
    "#]]
    .assert_eq(&render(&plan(&accounts, &observed)));
}

// A record a host marks, a CNAME or a TXT record beside the ones Resend's documentation names,
// which a Resend domain now requires of the locket with the same content, is one record whose
// mark is updated in place, though the zone is read before Resend lists it.
#[tokio::test]
async fn a_record_a_resend_domain_takes_over_is_updated_in_place() {
    let server = MockServer::start().await;
    zone(&server).await;
    let marked = |mut record: Json| {
        record["comment"] = json!(format!("locket {ID} forge"));
        record
    };
    let cname = marked(dns("CNAME", "rsend.012.dev", "send.forge.rmta.net"));
    let dmarc = marked(dns("TXT", "_dmarc.012.dev", "v=DMARC1; p=none"));
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(page(json!([cname, dmarc])))
        .mount(&server)
        .await;
    let zone = |accounts: &mut Accounts<'_>| {
        let access = Access::new(
            "012.dev",
            &File::default(),
            token(),
            &api(&server),
            Some(ID),
        );
        accounts
            .add::<Cloudflare>("012.dev", File::default(), Ok(access))
            .expect("the zone");
    };
    let mut read = Accounts::new(Some(locket(Records::new(), BTreeMap::new())));
    zone(&mut read);
    let mut domain = sending("ap-northeast-1");
    for (r#type, name, value) in [
        ("CNAME", "rsend", "send.forge.rmta.net"),
        ("TXT", "_dmarc", "v=DMARC1; p=none"),
    ] {
        domain.state.records.push(resend::Record {
            r#type: r#type.to_owned(),
            name: name.to_owned(),
            value: value.to_owned(),
            priority: None,
        });
    }
    let observed = observe(&read).await.with("acme", vec![domain]);
    let mut planned = Accounts::new(Some(locket(Records::new(), BTreeMap::new())));
    zone(&mut planned);
    let file: resend::File = toml::from_str(TEAM).expect("a team's file");
    planned
        .add::<Resend>("acme", file, unread())
        .expect("the team");
    let plan = plan(&planned, &observed);
    let records: Vec<String> = (render(&plan).lines())
        .filter(|line| line.contains("dns_record"))
        .map(str::to_owned)
        .collect();
    expect![[r#"
        [
            "cloudflare/012.dev/dns_record/TXT/resend._domainkey.012.dev create",
            "cloudflare/012.dev/dns_record/MX/send.012.dev create",
            "cloudflare/012.dev/dns_record/TXT/send.012.dev create",
            "cloudflare/012.dev/dns_record/CNAME/rsend.012.dev update comment: locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34 forge -> locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34",
            "cloudflare/012.dev/dns_record/TXT/_dmarc.012.dev update comment: locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34 forge -> locket 8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34",
        ]
    "#]]
    .assert_debug_eq(&records);
}

/// Returns a Cloudflare answer holding `result`.
fn answer(result: Json) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
    }))
}
