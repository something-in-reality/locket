//! Cloudflare's kinds against its API served on loopback, the records the declaration requires
//! of a zone, and its accounts through the engine.

use provider::{DomainName, Required};
use secrecy::SecretString;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::required::Conflict;
use super::{Access, Cloudflare, Declaration, File, bot_management, bucket, record, setting};
use crate::cloudflare::r2::Jurisdiction;
use crate::engine::{
    Accounts, Address, Change, Context, Held, Kind as _, Known, Observed, Refused, changes,
    difference, entry, held, observe, plan,
};
use crate::google_cloud::{self, AddressState};
use crate::http::{Failure, Refusal};
use crate::locket::Locket;
use crate::resend::{self, Resend};
use crate::test_utils::{self, answered, requirements, root, table};

const TOKEN: &str = "cloudflare-test-token";
const ACCOUNT: &str = "0123456789abcdef0123456789abcdef";

/// Returns the id of the tests' locket, `dev`, in iroh's z-base-32 form.
fn id() -> String {
    root().child(&test_utils::name("dev")).id().to_z32()
}

/// The mapping of the locket `dev`, which requires nothing.
fn mapped() -> Locket {
    let files = test_utils::files(&[("cloudflare", "012.dev", "")]);
    Locket::new(&dev(json!([]), None), &files, &root()).expect("mapped")
}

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

/// Returns the key of the one record of `type` at `name`.
fn one(r#type: &str, name: &str) -> record::Key {
    record::Key::One {
        r#type: r#type.to_owned(),
        name: name.to_owned(),
    }
}

/// Returns a record holding `content` at Cloudflare's automatic TTL, unproxied, marked `comment`.
fn listed(content: &str, comment: Option<&str>) -> record::State {
    record::State {
        content: content.to_owned(),
        ttl: 1,
        proxied: false,
        priority: None,
        comment: comment.map(str::to_owned),
    }
}

/// Returns the record of a mail exchanger `content` of priority 10, marked `comment`.
fn exchanger(content: &str, comment: Option<&str>) -> record::State {
    record::State {
        priority: Some(10),
        ..listed(content, comment)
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
    let normal = |r#type, name, content: &str, id: &str, state| {
        (each(r#type, name, content), id.to_owned(), state)
    };
    assert_eq!(
        held(&listing.held),
        [
            normal(
                "A",
                "www.012.dev",
                "192.0.2.1",
                "a-www",
                listed("192.0.2.1", Some("locket own web"))
            ),
            normal(
                "CNAME",
                "alias.012.dev",
                "target.example.net",
                "cname-Alias.012.dev.",
                listed("target.example.net", None)
            ),
            normal(
                "TXT",
                "012.dev",
                "v=spf1 -all",
                "txt-012.dev",
                listed("v=spf1 -all", None)
            ),
            normal(
                "AAAA",
                "v6.012.dev",
                "2001:db8::1",
                "aaaa-v6.012.dev",
                listed("2001:db8::1", None)
            ),
            normal(
                "MX",
                "012.dev",
                "mail.012.dev",
                "mx-012.dev",
                exchanger("mail.012.dev", None)
            ),
        ]
    );
}

#[tokio::test]
async fn record_is_created_overwritten_and_deleted() {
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

/// What the locket `dev` requires: `records` beside its hosts, and the host `mail`, a machine of
/// `acme-infra` where `cloud`, requiring `requirements`.
fn dev(records: Json, mail: Option<(Json, bool)>) -> Required {
    let root = root();
    let mut required = test_utils::required(&root, "dev");
    required.requirements = requirements(json!({ "records": records }));
    if let Some((requirements, cloud)) = mail {
        let machine = cloud.then(|| {
            table(
                "google-cloud",
                "project = \"acme-infra\"\nzone = \"us-central1-a\"\n\
                 machine-type = \"c4a-standard-1\"\ndisk = \"10GiB\"",
            )
        });
        let requirements = test_utils::requirements(requirements);
        test_utils::host(
            &root,
            &mut required,
            "mail",
            "aarch64-linux",
            machine,
            requirements,
        );
    }
    required
}

/// The mark of what the locket `dev` requires beside its hosts.
fn own() -> String {
    crate::mark::locket(&id())
}

/// The mark of what the host `mail` of the locket `dev` requires.
fn mail() -> String {
    format!("{} mail", own())
}

/// The accounts of what `required` requires: the zone `012.dev`, the project `acme-infra`, and
/// the Resend team `acme` whose file is `team`, where given. None is read.
fn accounts(required: &Required, team: Option<&str>) -> Accounts<'static> {
    let mut files = vec![
        ("cloudflare", "012.dev", ""),
        ("google-cloud", "acme-infra", "number = 1"),
    ];
    files.extend(team.map(|team| ("resend", "acme", team)));
    let locket = Locket::new(required, &test_utils::files(&files), &root()).expect("mapped");
    let mut accounts = Accounts::new(locket);
    accounts.add::<Cloudflare>("012.dev", File::default(), unread());
    if let Some(team) = team {
        let file: resend::File = toml::from_str(team).expect("a team's file");
        accounts.add::<Resend>("acme", file, unread());
    }
    accounts
}

/// Returns the failure of an account's client that does not open.
fn unread<T>() -> Result<T, Failure> {
    Err(answered("unread"))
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

/// Returns the records the zone `012.dev` of `accounts` requires against `observed`.
fn required(
    accounts: &Accounts<'_>,
    observed: &Observed,
) -> Result<Vec<(record::Key, Known<record::State>)>, Refused> {
    zone_context(accounts, observed, record::Kind::desired)
}

/// Returns why the records the zone `012.dev` of `accounts` requires are refused.
fn refused(accounts: &Accounts<'_>) -> Refused {
    required(accounts, &Observed::default()).expect_err("refused")
}

// The records the locket and its hosts require: the one of its type at its name is keyed by its
// type and name, as a CNAME always is, and two of one type at one name by their content. Each is
// marked as its source's; an MX record's value is its priority and exchange.
#[test]
fn required_records_are_keyed_by_what_shares_their_name() {
    let own = json!([
        { "name": "012.dev", "type": "TXT", "value": "\"a\"" },
        { "name": "012.dev", "type": "TXT", "value": "b" },
        { "name": "www.012.dev", "type": "CNAME", "value": "Target.Example." },
    ]);
    let mail =
        json!({ "records": [{ "name": "012.dev", "type": "MX", "value": "10 mail.012.dev" }] });
    let accounts = accounts(&dev(own, Some((mail, false))), None);
    let (own, mail) = (self::own(), self::mail());
    assert_eq!(
        required(&accounts, &Observed::default()).expect("required"),
        [
            (
                each("TXT", "012.dev", "a"),
                Known::Now(listed("a", Some(&own)))
            ),
            (
                each("TXT", "012.dev", "b"),
                Known::Now(listed("b", Some(&own)))
            ),
            (
                one("CNAME", "www.012.dev"),
                Known::Now(listed("target.example", Some(&own)))
            ),
            (
                one("MX", "012.dev"),
                Known::Now(exchanger("mail.012.dev", Some(&mail)))
            ),
        ]
    );
}

// A cloud host's name is an address record of its address, which waits on the address until
// Compute holds it, then holds it, marked as the host's.
#[test]
fn hosts_name_waits_on_its_address() {
    let mail = json!({ "names": ["mail.012.dev"] });
    let accounts = accounts(&dev(json!([]), Some((mail, true))), None);
    let key = google_cloud::address_key("us-central1", "mail");
    let after = Address::of::<google_cloud::Address>("acme-infra", &key);
    assert_eq!(
        required(&accounts, &Observed::default()).expect("required"),
        [(one("A", "mail.012.dev"), Known::After(after))]
    );
    let address = Held::<google_cloud::Address> {
        key,
        id: String::from("a1"),
        state: AddressState {
            address_type: String::from("EXTERNAL"),
            network_tier: String::from("PREMIUM"),
            address: Some(String::from("192.0.2.7")),
        },
    };
    let observed = Observed::default().with("acme-infra", vec![address]);
    assert_eq!(
        required(&accounts, &observed).expect("required"),
        [(
            one("A", "mail.012.dev"),
            Known::Now(listed("192.0.2.7", Some(&self::mail())))
        )]
    );
}

// A host's record whose value is the public key of its `ed25519` secret holds that key as a DKIM
// key record (RFC 8463), marked as the host's; one of the locket, or of a key the host does not
// derive, is refused.
#[test]
fn hosts_dkim_record_holds_its_public_key() {
    let dkim = json!({ "records": [
        { "name": "mail._domainkey.012.dev", "type": "TXT", "value": { "public-key": "dkim" } },
    ] });
    let mut stated = dev(json!([]), Some((dkim.clone(), false)));
    let mail = stated
        .hosts
        .get_mut(&test_utils::name("mail"))
        .expect("mail");
    mail.public_keys.insert(String::from("dkim"), [7; 32]);
    let accounts = accounts(&stated, None);
    let key = "v=DKIM1; k=ed25519; p=BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc=";
    assert_eq!(crate::cloudflare::dkim(&[7; 32]), key);
    assert_eq!(
        required(&accounts, &Observed::default()).expect("required"),
        [(
            one("TXT", "mail._domainkey.012.dev"),
            Known::Now(listed(key, Some(&self::mail())))
        )]
    );

    let files = test_utils::files(&[("cloudflare", "012.dev", "")]);
    let underived = dev(json!([]), Some((dkim.clone(), false)));
    let own = dev(dkim["records"].clone(), None);
    for refused in [underived, own] {
        let mapped = Locket::new(&refused, &files, &root());
        assert!(
            matches!(mapped, Err(crate::Error::Required(_))),
            "{mapped:?}"
        );
    }
}

// What a zone's or the Cloudflare account's file does not hold is refused, naming the field, and
// so is a serving Cloudflare refuses: proxying an MX record, or a proxied record's TTL.
#[test]
fn file_refuses_what_its_account_does_not_hold() {
    let account = "0123456789abcdef0123456789abcdef";
    let served = "[records.\"www.012.dev\".A]\nttl = 300\n";
    let refused = |account: &str, file: &str| {
        let file = toml::from_str::<File>(file).expect("parses");
        let accounts = Accounts::new(Locket::empty());
        let observed = Observed::default();
        let refused = record::Kind::desired(&Context {
            account,
            file: &file,
            accounts: &accounts,
            observed: &observed,
        });
        match refused {
            Ok(_) => None,
            Err(refused) => {
                refused
                    .0
                    .downcast_ref::<Declaration>()
                    .map(|declaration| match declaration {
                        Declaration::Misplaced { field, .. }
                        | Declaration::Serving { field, .. } => (*field).to_owned(),
                        Declaration::Bucket { .. } => String::from("bucket"),
                    })
            }
        }
    };
    assert_eq!(
        refused("012.dev", "[buckets.abc]\n").as_deref(),
        Some("buckets")
    );
    assert_eq!(refused(account, served).as_deref(), Some("records"));
    assert_eq!(refused("012.dev", served), None);
    let mx = "[records.\"012.dev\".MX]\nproxied = true\n";
    assert_eq!(refused("012.dev", mx).as_deref(), Some("proxied"));
    let ttl = "[records.\"www.012.dev\".A]\nproxied = true\nttl = 300\n";
    assert_eq!(refused("012.dev", ttl).as_deref(), Some("ttl"));
    let short = "[records.\"www.012.dev\".A]\nttl = 10\n";
    assert_eq!(refused("012.dev", short).as_deref(), Some("ttl"));
}

// The records the zone's file serves take its TTL and proxying, by name and type, the others
// Cloudflare's automatic TTL unproxied; a serving that names no required record is a note.
#[test]
fn zones_file_serves_its_records() {
    let own = json!([
        { "name": "www.012.dev", "type": "CNAME", "value": "target.example" },
        { "name": "012.dev", "type": "TXT", "value": "a" },
        { "name": "012.dev", "type": "TXT", "value": "b" },
    ]);
    let files = test_utils::files(&[("cloudflare", "012.dev", "")]);
    let locket = Locket::new(&dev(own, None), &files, &root()).expect("mapped");
    let mut accounts = Accounts::new(locket);
    let file: File = toml::from_str(
        "[records.\"www.012.dev\".CNAME]\nproxied = true\n\
         [records.\"012.dev\".TXT]\nttl = 300\n\
         [records.\"gone.012.dev\".A]\nttl = 60\n",
    )
    .expect("a zone's file");
    accounts.add::<Cloudflare>("012.dev", file, unread());
    let observed = Observed::default();
    let notes = zone_context(&accounts, &observed, record::Kind::notes);
    let own = self::own();
    let txt = |content| record::State {
        ttl: 300,
        ..listed(content, Some(&own))
    };
    let proxied = record::State {
        proxied: true,
        ..listed("target.example", Some(&own))
    };
    assert_eq!(
        required(&accounts, &observed).expect("required"),
        [
            (one("CNAME", "www.012.dev"), Known::Now(proxied)),
            (each("TXT", "012.dev", "a"), Known::Now(txt("a"))),
            (each("TXT", "012.dev", "b"), Known::Now(txt("b"))),
        ]
    );
    assert_eq!(
        notes,
        ["`[records.\"gone.012.dev\".A]` names no record the locket requires"]
    );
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
        key: "012.dev".parse::<DomainName>().expect("a name"),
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
fn resend_domain_requires_the_records_resend_lists() {
    let team = accounts(&dev(json!([]), None), Some(TEAM));
    let domain: DomainName = "012.dev".parse().expect("a name");
    let after = Address::of::<resend::Domain>("acme", &domain);
    let keys = [
        one("TXT", "resend._domainkey.012.dev"),
        one("MX", "send.012.dev"),
        one("TXT", "send.012.dev"),
    ];
    let waiting = keys.clone().map(|key| (key, Known::After(after.clone())));
    assert_eq!(
        required(&team, &Observed::default()).expect("required"),
        waiting
    );
    let elsewhere = Observed::default().with("acme", vec![sending("us-east-1")]);
    assert_eq!(required(&team, &elsewhere).expect("required"), waiting);
    let held = Observed::default().with("acme", vec![sending("ap-northeast-1")]);
    let own = own();
    let states = [
        listed("p=MIGf", Some(&own)),
        exchanger("feedback-smtp.ap-northeast-1.amazonses.com", Some(&own)),
        listed("v=spf1 include:amazonses.com ~all", Some(&own)),
    ];
    let records: Vec<_> = keys.into_iter().zip(states.map(Known::Now)).collect();
    assert_eq!(required(&team, &held).expect("required"), records);

    let below = "[domains.\"mail.012.dev\"]\nregion = \"ap-northeast-1\"\n";
    let subdomain = accounts(&dev(json!([]), None), Some(below));
    assert!(refused(&subdomain).0.is::<Conflict>());
}

// A stated SPF record that permits a sender, at a domain no Resend team lists, is noted; one a
// team lists, and one that permits no sender, are not.
#[test]
fn sending_domain_no_resend_team_lists_is_noted() {
    let spf = |text: &str| {
        dev(
            json!([{ "name": "012.dev", "type": "TXT", "value": text }]),
            None,
        )
    };
    let notes =
        |accounts: &Accounts<'_>| zone_context(accounts, &Observed::default(), record::Kind::notes);
    let sends = "v=spf1 include:amazonses.com ~all";
    assert_eq!(
        notes(&accounts(&spf(sends), None)),
        ["`012.dev` sends mail and no Resend account lists it"]
    );
    assert!(notes(&accounts(&spf(sends), Some(TEAM))).is_empty());
    assert!(notes(&accounts(&spf("v=spf1 -all"), None)).is_empty());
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
    let mut listed = held(&listing.held);
    listed.sort_by(|(a, ..), (b, ..)| a.cmp(b));
    let setting = |key: &str, value| {
        let id = format!("012.dev/{key}");
        (key.to_owned(), id, setting::State { value })
    };
    assert_eq!(
        listed,
        [
            setting("always_use_https", json!("off")),
            setting("ssl", json!("strict")),
        ]
    );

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
    let accounts = Accounts::new(Locket::empty());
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
    let fields = [
        (String::from("ai_agents"), json!({ "muse": "block" })),
        (String::from("fight_mode"), json!(false)),
    ];
    assert_eq!(
        held(&listing.held),
        [(String::from("012.dev"), String::from("z1"), fields.into())]
    );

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
    let accounts = Accounts::new(Locket::empty());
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
    let listed = |id: &str, jurisdiction, class: &str| {
        let state = bucket::State {
            jurisdiction,
            location: Some(String::from("weur")),
            storage_class: class.to_owned(),
        };
        let name = id.rsplit('/').next().expect("a name").to_owned();
        (name, id.to_owned(), state)
    };
    assert_eq!(
        held(&listing.held),
        [
            listed("default/backups", Jurisdiction::Default, "Standard"),
            listed("eu/archive", Jurisdiction::Eu, "InfrequentAccess"),
        ]
    );

    let desired = bucket::State {
        jurisdiction: Jurisdiction::Eu,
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
async fn bucket_with_objects_is_refused_its_deletion() {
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
            jurisdiction: Jurisdiction::Default,
            location: None,
            storage_class: String::from("Standard"),
        },
    };
    let failed = bucket::Kind::delete(&access, &held).await;
    assert!(
        matches!(&failed, Err(Failure::Refused(Refusal::NotEmpty { bucket })) if bucket == "backups"),
        "{failed:?}"
    );
}

#[test]
fn bucket_changes_by_replacement_where_its_jurisdiction_or_location_changes() {
    let held = bucket::State {
        jurisdiction: Jurisdiction::Default,
        location: Some(String::from("weur")),
        storage_class: String::from("Standard"),
    };
    let class = bucket::State {
        storage_class: String::from("InfrequentAccess"),
        ..held.clone()
    };
    let eu = bucket::State {
        jurisdiction: Jurisdiction::Eu,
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
    let accounts = Accounts::new(Locket::empty());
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
async fn zone_and_the_account_plan_through_the_engine() {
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
    let mut accounts = Accounts::new(mapped());
    let zone: File =
        toml::from_str("settings = { ssl = \"strict\" }\nbot-management = { fight_mode = true }\n")
            .expect("the zone's file");
    let access = Access::new("012.dev", &zone, token(), &api(&server), Some("own"));
    accounts.add::<Cloudflare>("012.dev", zone, Ok(access));
    let account: File = toml::from_str("[buckets.backups]\nstorage_class = \"InfrequentAccess\"\n")
        .expect("the account's file");
    let access = Access::new(ACCOUNT, &account, token(), &api(&server), None);
    accounts.add::<Cloudflare>(ACCOUNT, account, Ok(access));
    let observed = observe(&accounts).await;
    let update = |field, held, declared| Change::Update(vec![difference(field, held, declared)]);
    let record = |name: &str| format!("cloudflare/012.dev/dns_record/{name}");
    let bucket = |name: &str| format!("cloudflare/{ACCOUNT}/r2_bucket/{name}");
    let class = update(
        "storage_class",
        json!("Standard"),
        json!("InfrequentAccess"),
    );
    assert_eq!(
        changes(&plan(&accounts, &observed)),
        [
            entry(
                "cloudflare/012.dev/setting/ssl",
                update("value", json!("full"), json!("strict"))
            ),
            entry(
                "cloudflare/012.dev/bot_management/012.dev",
                update("fight_mode", json!(false), json!(true))
            ),
            entry(&record("A/www.012.dev 192.0.2.1"), Change::Delete),
            entry(&record("TXT/012.dev old"), Change::Delete),
            entry(&bucket("backups"), class),
            entry(&bucket("scratch"), Change::Delete),
        ]
    );
}

// A record a host marks, a CNAME or a TXT record beside the ones Resend's documentation names,
// which a Resend domain now requires of the locket with the same content, is one record whose
// mark is updated in place, though the zone is read before Resend lists it.
#[tokio::test]
async fn record_a_resend_domain_takes_over_is_updated_in_place() {
    let server = MockServer::start().await;
    zone(&server).await;
    let marked = |mut record: Json| {
        record["comment"] = json!(format!("locket {} forge", id()));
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
            Some(&id()),
        );
        accounts.add::<Cloudflare>("012.dev", File::default(), Ok(access));
    };
    let mut read = Accounts::new(mapped());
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
    let mut planned = Accounts::new(mapped());
    zone(&mut planned);
    let file: resend::File = toml::from_str(TEAM).expect("a team's file");
    planned.add::<Resend>("acme", file, unread());
    let plan = plan(&planned, &observed);
    let records: Vec<_> = (changes(&plan).into_iter())
        .filter(|(address, _)| address.contains("/dns_record/"))
        .collect();
    let record = |name: &str| format!("cloudflare/012.dev/dns_record/{name}");
    let own = own();
    let marked = || {
        let forge = format!("{own} forge");
        Change::Update(vec![difference("comment", json!(forge), json!(own))])
    };
    assert_eq!(
        records,
        [
            entry(&record("TXT/resend._domainkey.012.dev"), Change::Create),
            entry(&record("MX/send.012.dev"), Change::Create),
            entry(&record("TXT/send.012.dev"), Change::Create),
            entry(&record("CNAME/rsend.012.dev"), marked()),
            entry(&record("TXT/_dmarc.012.dev"), marked()),
        ]
    );
}

/// Returns a Cloudflare answer holding `result`.
fn answer(result: Json) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
    }))
}
