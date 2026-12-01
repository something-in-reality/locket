//! A Cloudflare account's R2 buckets, planned and changed against Cloudflare's REST API served on
//! loopback: no request names an object of a bucket.

use serde_json::{Value as Json, json};
use wiremock::matchers::{body_json, header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{accounts, declaration, pass, words};
use crate::Kind;
use crate::cloudflare;
use crate::fixtures::answer;
use crate::plan::Change;
use crate::resource::Resource;

/// The account's id, the name of its directory.
const ID: &str = "0123456789abcdef0123456789abcdef";

/// The account's buckets.
const BUCKETS: &str = "/cloudflare/accounts/0123456789abcdef0123456789abcdef/r2/buckets";

/// The jurisdiction header.
const JURISDICTION: &str = "cf-r2-jurisdiction";

/// Returns the bucket `name` of the account.
fn bucket(name: &str) -> Resource {
    Resource {
        account: String::from(ID),
        kind: Kind::R2(cloudflare::r2::Kind::Bucket { name: name.into() }),
    }
}

/// Returns the bucket `name` in the default jurisdiction at `location`, as Cloudflare answers it.
fn held(name: &str, location: &str) -> Json {
    json!({
        "name": name, "creation_date": "2026-01-01T00:00:00.000Z", "jurisdiction": "default",
        "location": location, "storage_class": "Standard",
    })
}

/// Mounts the account's list of `jurisdiction`, holding `buckets` on one page, read `reads`
/// times.
async fn listing(server: &MockServer, jurisdiction: &str, buckets: Json, reads: u64) {
    let count = buckets.as_array().map_or(0, Vec::len);
    Mock::given(method("GET"))
        .and(path(BUCKETS))
        .and(header(JURISDICTION, jurisdiction))
        .and(header("authorization", "Bearer provider-test-token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [],
            "result": { "buckets": buckets },
            "result_info": { "per_page": 1000, "total_count": count },
        })))
        .expect(reads)
        .mount(server)
        .await;
}

/// Mounts a write of `verb` the pass must not make.
async fn unwritten(server: &MockServer, verb: &str) {
    Mock::given(method(verb))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(server)
        .await;
}

/// The declaration of the account with the bucket `backups` its file `text` declares.
fn backups(text: &'static str) -> crate::declaration::Declaration {
    let files: &'static [(&str, &str)] = Box::leak(Box::new([("backups", text)]));
    declaration(&[("cloudflare", ID, "", files)])
}

// A bucket declared and not held is created in its jurisdiction with its location hint and the
// default storage class.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_declared_and_not_held_is_created() {
    let server = MockServer::start().await;
    listing(&server, "default", json!([]), 2).await;
    Mock::given(method("POST"))
        .and(path(BUCKETS))
        .and(header(JURISDICTION, "default"))
        .and(body_json(json!({
            "name": "backups", "locationHint": "weur", "storageClass": "Standard",
        })))
        .respond_with(answer(held("backups", "WEUR")))
        .expect(1)
        .mount(&server)
        .await;
    let declaration = backups("location = \"weur\"");
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(words(&plan), [format!("{} new", bucket("backups"))]);
    let (passed, lines) = pass(&accounts, &plan, false).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [format!(
            "{} created jurisdiction: default, location: weur, storage_class: Standard",
            bucket("backups")
        )]
    );
}

// A bucket held as declared is unchanged, its location compared up to case and its creation
// date read as known.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_held_as_declared_is_unchanged() {
    let server = MockServer::start().await;
    listing(&server, "default", json!([held("backups", "WEUR")]), 1).await;
    let declaration = backups("location = \"weur\"\nstorage_class = \"Standard\"");
    let plan = accounts(&declaration, &server).plan().await;
    let changes: Vec<_> = plan.entries().iter().map(|entry| &entry.change).collect();
    assert_eq!(changes, [&Change::Unchanged]);
    assert!(plan.notes().is_empty(), "{:?}", plan.notes());
}

// A declared jurisdiction or location other than the held one replaces the bucket, asked by
// name: not agreed to, no write is made and the bucket stays as held; agreed to, it is deleted,
// then created as declared.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_field_fixed_at_creation_differing_replaces_the_bucket() {
    for (text, difference) in [
        ("jurisdiction = \"eu\"", "jurisdiction: default -> eu"),
        ("location = \"enam\"", "location: WEUR -> enam"),
    ] {
        let server = MockServer::start().await;
        listing(&server, "default", json!([held("backups", "WEUR")]), 2).await;
        Mock::given(method("GET"))
            .and(path(BUCKETS))
            .and(header(JURISDICTION, "eu"))
            .respond_with(answer(json!({ "buckets": [] })))
            .mount(&server)
            .await;
        for verb in ["POST", "PATCH", "PUT", "DELETE"] {
            unwritten(&server, verb).await;
        }
        let declaration = backups(text);
        let accounts = accounts(&declaration, &server);
        let plan = accounts.plan().await;
        assert_eq!(words(&plan), [format!("{} changes", bucket("backups"))]);
        let questions: Vec<String> = plan
            .questions()
            .map(|question| question.to_string())
            .collect();
        assert_eq!(questions, [format!("replace {}", bucket("backups"))]);
        let (passed, lines) = pass(&accounts, &plan, false).await;
        passed.expect("the pass");
        assert_eq!(
            lines,
            [format!("{} left as held: {difference}", bucket("backups"))]
        );
    }

    let server = MockServer::start().await;
    listing(&server, "default", json!([held("backups", "WEUR")]), 2).await;
    Mock::given(method("DELETE"))
        .and(path(format!("{BUCKETS}/backups")))
        .and(header(JURISDICTION, "default"))
        .respond_with(answer(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(BUCKETS))
        .and(header(JURISDICTION, "default"))
        .and(body_json(json!({
            "name": "backups", "locationHint": "enam", "storageClass": "Standard",
        })))
        .respond_with(answer(held("backups", "ENAM")))
        .expect(1)
        .mount(&server)
        .await;
    let declaration = backups("location = \"enam\"");
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, true).await;
    passed.expect("the pass");
    assert_eq!(
        lines,
        [
            format!("{} deleted default/backups", bucket("backups")),
            format!(
                "{} created jurisdiction: default, location: enam, storage_class: Standard",
                bucket("backups")
            ),
        ]
    );
}

// A held bucket the account does not declare is listed and asked by name, its question saying
// it deletes the bucket and every object in it: agreed to, it is deleted in its jurisdiction;
// not agreed to, nothing is called and it stays as held.
#[tokio::test(flavor = "multi_thread")]
async fn an_undeclared_bucket_is_deleted_only_when_agreed() {
    for (agree, deletes, lines) in [
        (
            true,
            1,
            vec![format!("{} deleted default/old", bucket("old"))],
        ),
        (false, 0, vec![]),
    ] {
        let server = MockServer::start().await;
        listing(
            &server,
            "default",
            json!([held("backups", "WEUR"), held("old", "ENAM")]),
            2,
        )
        .await;
        Mock::given(method("DELETE"))
            .and(path(format!("{BUCKETS}/old")))
            .and(header(JURISDICTION, "default"))
            .respond_with(answer(json!({})))
            .expect(deletes)
            .mount(&server)
            .await;
        let declaration = backups("");
        let accounts = accounts(&declaration, &server);
        let plan = accounts.plan().await;
        assert_eq!(words(&plan), [format!("{} undeclared", bucket("old"))]);
        let questions: Vec<_> = plan.questions().collect();
        assert_eq!(
            questions
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            [format!("delete {}", bucket("old"))]
        );
        assert_eq!(
            questions[0].detail(),
            "deletes the bucket and every object in it"
        );
        let (passed, recorded) = pass(&accounts, &plan, agree).await;
        passed.expect("the pass");
        assert_eq!(recorded, lines);
    }
}

// Cloudflare's refusal to delete a bucket that holds objects fails the deletion and says so;
// belmont removes no object.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_that_holds_objects_is_not_deleted() {
    let server = MockServer::start().await;
    listing(&server, "default", json!([held("old", "ENAM")]), 2).await;
    Mock::given(method("DELETE"))
        .and(path(format!("{BUCKETS}/old")))
        .respond_with(ResponseTemplate::new(409).set_body_json(json!({
            "success": false, "messages": [], "result": null,
            "errors": [{ "code": 10008, "message": "The bucket you tried to delete is not empty" }],
        })))
        .expect(1..)
        .mount(&server)
        .await;
    let declaration = declaration(&[("cloudflare", ID, "", &[])]);
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert!(passed.is_err());
    let [line] = lines.as_slice() else {
        panic!("one line: {lines:?}");
    };
    assert!(
        line.starts_with(&format!(
            "{} failed refused: cannot delete bucket `old`: not empty",
            bucket("old")
        )),
        "{line}"
    );
}

// A bucket Cloudflare answers under a name its declaration does not find fails its create, as
// the next plan would create it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_bucket_created_under_another_name_fails() {
    let server = MockServer::start().await;
    listing(&server, "default", json!([]), 2).await;
    Mock::given(method("POST"))
        .and(path(BUCKETS))
        .respond_with(answer(held("other", "WEUR")))
        .expect(1)
        .mount(&server)
        .await;
    let declaration = backups("");
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let (passed, lines) = pass(&accounts, &plan, true).await;
    assert!(passed.is_err());
    assert_eq!(
        lines,
        [format!(
            "{} failed cloudflare holds it as {}, not under its declared name",
            bucket("backups"),
            bucket("other")
        )]
    );
}
