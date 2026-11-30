//! The pass against Compute Engine, Cloud Storage and Cloudflare served on loopback, each
//! exchange as the provider's REST reference states it: a request the pass repeats, skips or
//! changes fails its mock's expectation.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde_json::json;
use wiremock::matchers::{body_partial_json, header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::declaration::Instance;
use crate::kind::Step;
use crate::plan::Listed;
use crate::record::{Provisions, State};
use crate::{Declaration, Source, plan};
use google_cloud_storage::model::Bucket;

mod kinds;

const PROJECT: &str = "/compute/v1/projects/belmont-012";
const CLOUDFLARE_TOKEN: &str = "cloudflare-test-token";

fn name(text: &str) -> Name {
    text.parse().expect("a name")
}

/// The declaration of the cluster `012` with `cloud` in `zone`, addressed `cloud.012.dev`, or
/// with no host.
fn declaration(zone: Option<&str>) -> Declaration {
    let instances = zone
        .map(|zone| {
            let text = format!(
                "google = {{ machine-type = \"e2-micro\", zone = \"{zone}\", boot-disk-size = \
                 30, hostname = \"cloud.012.dev\" }}"
            );
            let instance: Instance = toml::from_str(&text).expect("an instance");
            (name("cloud"), instance)
        })
        .into_iter()
        .collect();
    let id = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        .parse()
        .expect("an id");
    let sources = [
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
    ];
    Declaration::new(&name("012"), id, sources, [], instances).expect("the declaration")
}

/// The accounts of `declaration`, against the APIs `server` serves.
fn accounts(declaration: &Declaration, server: &MockServer) -> Accounts {
    accounts_with(declaration, server, google::testing::Buckets::default()).0
}

/// The accounts of `declaration` against `server`, with `buckets` as Cloud Storage's bucket
/// service, which is gRPC: the buckets' stub is returned to read the calls it took.
fn accounts_with(
    declaration: &Declaration,
    server: &MockServer,
    buckets: google::testing::Buckets,
) -> (Accounts, Arc<google::testing::Buckets>) {
    let uri = server.uri();
    let (control, stub) = buckets.client();
    let google = google::Client::at(
        &google::Account {
            project: "belmont-012".into(),
        },
        google::testing::anonymous(),
        declaration.mark.clone(),
        google::Route::loopback(&uri, &uri, control),
    );
    let zones = BTreeMap::from([("012.dev".to_owned(), cloudflare::Zone::default())]);
    let cloudflare = cloudflare::Client::at(
        &cloudflare::Account { zones },
        SecretString::from(CLOUDFLARE_TOKEN),
        declaration.mark.clone(),
        &format!("{uri}/cloudflare/"),
    );
    let accounts = Accounts {
        clients: BTreeMap::from([
            (
                (Provider::Google, String::from("012")),
                Ok(Box::new(google) as Box<dyn DynProvider>),
            ),
            (
                (Provider::Cloudflare, String::from("012.dev")),
                Ok(Box::new(cloudflare) as Box<dyn DynProvider>),
            ),
        ]),
    };
    (accounts, stub)
}

/// A finished operation whose target is `id`.
fn done(id: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "kind": "compute#operation", "name": format!("operation-{id}"), "status": "DONE",
        "targetId": id,
    }))
}

/// A Cloudflare answer holding `result`.
fn answer(result: serde_json::Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "success": true, "errors": [], "messages": [], "result": result,
    }))
}

/// Mounts Cloudflare's zone lookup.
async fn zone(server: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones"))
        .and(query_param("name", "012.dev"))
        .and(header(
            "authorization",
            format!("Bearer {CLOUDFLARE_TOKEN}").as_str(),
        ))
        .respond_with(answer(json!([{ "id": "zone-1", "name": "012.dev" }])))
        .mount(server)
        .await;
}

/// Mounts the staging of one image: the resumable upload of the packed disk, the image, and the
/// image's deletion once the instance exists. The bucket's calls are the stub's.
async fn staging(server: &MockServer, mark: &str) {
    Mock::given(method("POST"))
        .and(path_regex("^/upload/storage/v1/b/belmont-[0-9a-f]{32}/o$"))
        .and(query_param("uploadType", "resumable"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("location", format!("{}/session/1", server.uri()).as_str()),
        )
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/session/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": "disk.tar.gz" })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{PROJECT}/global/images")))
        .and(body_partial_json(json!({
            "labels": { "belmont-cluster": mark },
            "rawDisk": { "containerType": "TAR" },
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }],
        })))
        .respond_with(done("31"))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path_regex(format!(
            "^{PROJECT}/global/images/belmont-012-cloud-[0-9a-f]{{8}}$"
        )))
        .respond_with(done("31"))
        .expect(1)
        .mount(server)
        .await;
}

/// Mounts the read of the instance `status`, as `zone` holds it with machine type `machine`.
async fn running(server: &MockServer, zone: &str, machine: &str) {
    Mock::given(method("GET"))
        .and(path(format!(
            "{PROJECT}/zones/{zone}/instances/belmont-012-cloud"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "12", "name": "belmont-012-cloud", "status": "RUNNING",
            "zone": format!("{PROJECT}/zones/{zone}"),
            "machineType": format!("{PROJECT}/zones/{zone}/machineTypes/{machine}"),
            "disks": [{ "boot": true, "diskSizeGb": "30" }],
        })))
        .mount(server)
        .await;
}

/// Mounts the instance's creation in `zone`, with `address`.
async fn instance(server: &MockServer, zone: &str, mark: &str) {
    Mock::given(method("POST"))
        .and(path(format!("{PROJECT}/zones/{zone}/instances")))
        .and(body_partial_json(json!({
            "name": "belmont-012-cloud",
            "machineType": format!("zones/{zone}/machineTypes/e2-micro"),
            "labels": { "belmont-cluster": mark },
            "tags": { "items": ["belmont-012-cloud"] },
            "networkInterfaces": [{ "accessConfigs": [{ "natIP": "203.0.113.7" }] }],
        })))
        .respond_with(done("12"))
        .expect(1)
        .mount(server)
        .await;
    running(server, zone, "e2-micro").await;
}

/// A stamped disk of a few bytes for `cloud`, in a temporary directory.
fn images() -> (tempfile::TempDir, BTreeMap<Name, PathBuf>) {
    let dir = tempfile::tempdir().expect("a directory");
    let raw = dir.path().join("cloud.raw");
    fs_err::write(&raw, b"a stamped disk").expect("the disk");
    (dir, BTreeMap::from([(name("cloud"), raw)]))
}

/// What a pass appended and reported.
#[derive(Debug, Default)]
struct Recorded {
    provisions: Vec<Provision>,
    events: Vec<Event>,
}

impl Recorded {
    /// Returns each appended record as `belmont read provision` prints its payload.
    fn lines(&self) -> Vec<String> {
        self.provisions.iter().map(ToString::to_string).collect()
    }

    /// Returns the fold of the appended records.
    fn fold(&self) -> Provisions {
        let mut provisions = Provisions::default();
        for (index, provision) in self.provisions.iter().enumerate() {
            provisions.insert(log::Record {
                offset: Offset::from(index as u64 + 1),
                time: "2026-11-19T03:09:12Z".parse().expect("a time"),
                author: "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98"
                    .parse()
                    .expect("an endpoint id"),
                payload: provision.clone(),
            });
        }
        provisions
    }

    /// Asserts no record and no event names the token.
    fn names_no_token(&self) {
        let text = format!("{:?} {:?} {:?}", self.lines(), self.events, self.provisions);
        assert!(
            !text.contains(CLOUDFLARE_TOKEN),
            "{CLOUDFLARE_TOKEN} in {text}"
        );
    }
}

/// Runs the pass of `declaration`'s plan against `provisions` and `held`, agreeing to every
/// question the plan asks when `agree` holds, and to none otherwise.
async fn pass(
    accounts: &Accounts,
    declaration: &Declaration,
    provisions: &Provisions,
    held: &Held,
    agree: bool,
) -> (Passed, Recorded) {
    let declared = declaration
        .declared(provisions, held, &BTreeSet::new())
        .expect("declared");
    let entries = plan(&declared, provisions, held);
    let agreed = entries
        .iter()
        .filter(|entry| agree && entry.asks().is_some())
        .map(|entry| entry.resource.clone())
        .collect();
    let (_dir, images) = images();
    let mut recorded = Recorded::default();
    let mut provisions = Vec::new();
    let mut events = Vec::new();
    let passed = accounts
        .pass(
            &entries,
            Answers {
                agreed,
                settle: Settle::Create,
            },
            &images,
            async |provision: &Provision| {
                provisions.push(provision.clone());
                Ok(Offset::from(provisions.len() as u64))
            },
            |event| events.push(event),
        )
        .await
        .expect("the pass");
    recorded.provisions = provisions;
    recorded.events = events;
    (passed, recorded)
}

/// Returns the kind the declaration names a listed `kind` by: an instance's `A` record leaves out
/// its content, which the address assigns.
fn declared(kind: &Kind) -> Kind {
    match kind {
        Kind::Cloudflare(cloudflare::Kind::DnsRecord {
            zone, r#type, name, ..
        }) => Kind::Cloudflare(cloudflare::Kind::DnsRecord {
            zone: zone.clone(),
            r#type: r#type.clone(),
            name: name.clone(),
            content: None,
        }),
        kind => kind.clone(),
    }
}

/// What both accounts hold of `cloud` as created in `us-west1-b`, each owned at its id.
fn owned() -> (Provisions, Held) {
    let mark = true;
    let listed = |kind: Kind, id: &str, fields: &[(&str, &str)]| Listed {
        kind,
        id: id.into(),
        fields: fields
            .iter()
            .map(|(field, value)| ((*field).to_owned(), serde_json::Value::from(*value)))
            .collect(),
        marked: mark,
    };
    let google = vec![
        listed(
            Kind::Google(google::Kind::Address {
                region: "us-west1".into(),
                name: "belmont-012-cloud".into(),
            }),
            "11",
            &[("address", "203.0.113.7")],
        ),
        listed(
            Kind::Google(google::Kind::Instance {
                name: "belmont-012-cloud".into(),
            }),
            "12",
            &[
                ("machine-type", "e2-micro"),
                ("zone", "us-west1-b"),
                ("boot-disk-size", "30"),
                ("status", "RUNNING"),
                ("address", "203.0.113.7"),
            ],
        ),
        listed(
            Kind::Google(google::Kind::Firewall {
                name: "belmont-012-cloud".into(),
            }),
            "13",
            &[("ingress", "all; the host's firewall decides")],
        ),
    ];
    let cloudflare = vec![listed(
        Kind::Cloudflare(cloudflare::Kind::DnsRecord {
            zone: "012.dev".into(),
            r#type: "A".into(),
            name: "cloud.012.dev".into(),
            content: Some("203.0.113.7".into()),
        }),
        "14",
        &[("content", "203.0.113.7")],
    )];
    let mut provisions = Provisions::default();
    let all = google
        .iter()
        .map(|listed| (Provider::Google, listed))
        .chain(
            cloudflare
                .iter()
                .map(|listed| (Provider::Cloudflare, listed)),
        );
    for (index, (provider, listed)) in all.enumerate() {
        provisions.insert(log::Record {
            offset: Offset::from(index as u64 + 1),
            time: "2026-11-19T03:09:12Z".parse().expect("a time"),
            author: "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98"
                .parse()
                .expect("an id"),
            payload: Provision {
                resource: Resource {
                    account: match provider {
                        Provider::Cloudflare => String::from("012.dev"),
                        _ => String::from("012"),
                    },
                    kind: declared(&listed.kind),
                },
                action: Action::Create,
                outcome: Some(Outcome::Done(listed.id.clone())),
            },
        });
    }
    let held = Held::from([
        ((Provider::Google, String::from("012")), Ok(google)),
        (
            (Provider::Cloudflare, String::from("012.dev")),
            Ok(cloudflare),
        ),
    ]);
    (provisions, held)
}

// A new addressed host: the address is reserved and its operation waited for, the image staged
// and its staging deleted, the instance created at the address, the firewall rule and the record
// created at it; each change is its record before the call and its outcome after, a Compute
// Engine call carries the request id derived from its record's offset, and the fold then owns
// all four by the providers' ids.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_host_is_created_in_order_with_a_record_around_each_call() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    let mark = declaration.mark.label().to_owned();
    let request_id = google::request_id(
        Offset::from(1),
        "google/012/address/us-west1/belmont-012-cloud",
    );
    Mock::given(method("POST"))
        .and(path(format!("{PROJECT}/regions/us-west1/addresses")))
        .and(query_param("requestId", request_id.as_str()))
        .and(body_partial_json(json!({ "name": "belmont-012-cloud" })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "operation-a", "status": "RUNNING",
            "region": format!("{PROJECT}/regions/us-west1"),
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/operations/operation-a"
        )))
        .respond_with(done("11"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "11", "name": "belmont-012-cloud", "address": "203.0.113.7",
            "labelFingerprint": "Zm9v",
            "region": format!("{PROJECT}/regions/us-west1"),
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud/setLabels"
        )))
        .and(body_partial_json(json!({
            "labelFingerprint": "Zm9v", "labels": { "belmont-cluster": mark },
        })))
        .respond_with(done("11"))
        .expect(1)
        .mount(&server)
        .await;
    staging(&server, &mark).await;
    instance(&server, "us-west1-b", &mark).await;
    Mock::given(method("POST"))
        .and(path(format!("{PROJECT}/global/firewalls")))
        .and(body_partial_json(json!({
            "name": "belmont-012-cloud", "direction": "INGRESS", "priority": 1000,
            "allowed": [{ "IPProtocol": "all" }], "sourceRanges": ["0.0.0.0/0"],
            "targetTags": ["belmont-012-cloud"],
        })))
        .respond_with(done("13"))
        .expect(1)
        .mount(&server)
        .await;
    zone(&server).await;
    Mock::given(method("POST"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .and(body_partial_json(json!({
            "type": "A", "name": "cloud.012.dev", "content": "203.0.113.7", "proxied": false,
            "comment": declaration.mark.to_string(),
        })))
        .respond_with(answer(json!({
            "id": "14", "type": "A", "name": "cloud.012.dev", "content": "203.0.113.7",
        })))
        .expect(1)
        .mount(&server)
        .await;

    let held = Held::from([
        ((Provider::Google, String::from("012")), Ok(Vec::new())),
        (
            (Provider::Cloudflare, String::from("012.dev")),
            Ok(Vec::new()),
        ),
    ]);
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) =
        pass(&accounts, &declaration, &Provisions::default(), &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(passed.created, BTreeSet::from([name("cloud")]));
    assert_eq!(
        recorded.lines(),
        [
            "google/012/address/us-west1/belmont-012-cloud create",
            "google/012/address/us-west1/belmont-012-cloud create 11",
            "google/012/instance/belmont-012-cloud create",
            "google/012/instance/belmont-012-cloud create 12",
            "google/012/firewall/belmont-012-cloud create",
            "google/012/firewall/belmont-012-cloud create 13",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev create",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev create 14",
        ]
    );
    let owned: Vec<State> = recorded
        .fold()
        .iter()
        .map(|(_, state)| state.clone())
        .collect();
    assert_eq!(owned.len(), 4);
    assert!(
        owned.iter().all(|state| matches!(state, State::Owned(_))),
        "{owned:?}"
    );
    let lines: Vec<String> = recorded
        .events
        .iter()
        .filter_map(|event| match event {
            Event::Line(resource, word, detail) => Some(format!("{resource} {word} {detail}")),
            Event::Note(_) => None,
        })
        .collect();
    assert_eq!(
        lines,
        [
            "google/012/address/us-west1/belmont-012-cloud created address: 203.0.113.7",
            "google/012/instance/belmont-012-cloud created address: 203.0.113.7, boot-disk-size: \
             30, machine-type: e2-micro, status: RUNNING, zone: us-west1-b",
            "google/012/firewall/belmont-012-cloud created ingress: all; the host's firewall \
             decides",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev created content: 203.0.113.7",
        ]
    );
    recorded.names_no_token();
}

// A host whose resources are held without the cluster's id is adopted: each is marked where its
// kind holds the id, an address's and an instance's label beside the labels they hold, a firewall
// rule's description and a record's comment, each call under the request id of its record.
#[tokio::test(flavor = "multi_thread")]
async fn an_adopted_host_is_marked_where_each_kind_holds_the_clusters_id() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    let mark = declaration.mark.label().to_owned();
    let address = "google/012/address/us-west1/belmont-012-cloud";
    Mock::given(method("GET"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": "11", "name": "belmont-012-cloud", "address": "203.0.113.7",
            "labelFingerprint": "Zm9v", "labels": { "team": "web" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud/setLabels"
        )))
        .and(query_param(
            "requestId",
            google::request_id(Offset::from(1), address).as_str(),
        ))
        .and(body_partial_json(json!({
            "labelFingerprint": "Zm9v",
            "labels": { "team": "web", "belmont-cluster": mark },
        })))
        .respond_with(done("11"))
        .expect(1)
        .mount(&server)
        .await;
    running(&server, "us-west1-b", "e2-micro").await;
    Mock::given(method("POST"))
        .and(path(format!(
            "{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud/setLabels"
        )))
        .and(query_param(
            "requestId",
            google::request_id(Offset::from(3), "google/012/instance/belmont-012-cloud").as_str(),
        ))
        .and(body_partial_json(
            json!({ "labels": { "belmont-cluster": mark } }),
        ))
        .respond_with(done("12"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!(
            "{PROJECT}/global/firewalls/belmont-012-cloud"
        )))
        .and(query_param(
            "requestId",
            google::request_id(Offset::from(5), "google/012/firewall/belmont-012-cloud").as_str(),
        ))
        .and(body_partial_json(
            json!({ "description": declaration.mark.to_string() }),
        ))
        .respond_with(done("13"))
        .expect(1)
        .mount(&server)
        .await;
    zone(&server).await;
    let record = json!({
        "id": "14", "type": "A", "name": "cloud.012.dev", "content": "203.0.113.7",
        "ttl": 1, "proxied": false,
    });
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records/14"))
        .respond_with(answer(record.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/cloudflare/zones/zone-1/dns_records/14"))
        .and(body_partial_json(
            json!({ "comment": declaration.mark.to_string() }),
        ))
        .respond_with(answer(record))
        .expect(1)
        .mount(&server)
        .await;

    let (_, mut held) = owned();
    for listed in held
        .values_mut()
        .flat_map(|listed| listed.as_mut().expect("read"))
    {
        listed.marked = false;
    }
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) =
        pass(&accounts, &declaration, &Provisions::default(), &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(
        recorded.lines(),
        [
            "google/012/address/us-west1/belmont-012-cloud import",
            "google/012/address/us-west1/belmont-012-cloud import 11",
            "google/012/instance/belmont-012-cloud import",
            "google/012/instance/belmont-012-cloud import 12",
            "google/012/firewall/belmont-012-cloud import",
            "google/012/firewall/belmont-012-cloud import 13",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev import",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev import 14",
        ]
    );
}

// The firewall rule's creation is refused: its refusal is recorded with the provider's status
// and message, the fold owns nothing of it, the record step does not run, and the pass says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_refused_change_stops_the_pass_at_its_step() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    Mock::given(method("POST"))
        .and(path(format!("{PROJECT}/global/firewalls")))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": {
                "code": 403, "status": "PERMISSION_DENIED",
                "message": "Required 'compute.firewalls.create' permission for 'projects/belmont-012/global/firewalls/belmont-012-cloud'",
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .respond_with(answer(json!({})))
        .expect(0)
        .mount(&server)
        .await;
    let (provisions, mut held) = owned();
    let mut records = provisions.iter().filter(|(resource, _)| {
        !matches!(resource.kind, Kind::Google(google::Kind::Firewall { .. }))
            && resource.kind.step() != Step::DnsRecord
    });
    let provisions = {
        let mut kept = Provisions::default();
        for (index, (resource, state)) in records.by_ref().enumerate() {
            let State::Owned(id) = state else { continue };
            kept.insert(log::Record {
                offset: Offset::from(index as u64 + 1),
                time: "2026-11-19T03:09:12Z".parse().expect("a time"),
                author: "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98"
                    .parse()
                    .expect("an id"),
                payload: Provision {
                    resource: resource.clone(),
                    action: Action::Create,
                    outcome: Some(Outcome::Done(id.clone())),
                },
            });
        }
        kept
    };
    for listed in held.values_mut() {
        listed
            .as_mut()
            .expect("read")
            .retain(|listed| listed.kind.step() < Step::Firewall);
    }
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(
        passed.stopped.as_deref(),
        Some("stopped at google firewall: cloudflare dns_record did not run")
    );
    assert_eq!(
        recorded.lines(),
        [
            "google/012/firewall/belmont-012-cloud create",
            "google/012/firewall/belmont-012-cloud create refused: 403: PERMISSION_DENIED: Required \
             'compute.firewalls.create' permission for \
             'projects/belmont-012/global/firewalls/belmont-012-cloud'",
        ]
    );
    let firewall = Resource {
        account: String::from("012"),
        kind: Kind::Google(google::Kind::Firewall {
            name: "belmont-012-cloud".into(),
        }),
    };
    assert_eq!(recorded.fold().get(&firewall), None);
}

// A host's removal, answered delete: the instance first, then the record, the firewall rule and
// the address, so the address is released last; answered orphan, nothing is called and each
// resource's ownership ends.
#[tokio::test(flavor = "multi_thread")]
async fn a_removal_deletes_the_address_last_or_orphans_everything() {
    let server = MockServer::start().await;
    let declaration = declaration(None);
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud"
        )))
        .respond_with(done("12"))
        .expect(1)
        .mount(&server)
        .await;
    zone(&server).await;
    Mock::given(method("DELETE"))
        .and(path("/cloudflare/zones/zone-1/dns_records/14"))
        .respond_with(answer(json!({ "id": "14" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{PROJECT}/global/firewalls/belmont-012-cloud"
        )))
        .respond_with(done("13"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud"
        )))
        .respond_with(done("11"))
        .expect(1)
        .mount(&server)
        .await;
    let (provisions, held) = owned();
    let deleting = accounts(&declaration, &server);
    let (passed, recorded) = pass(&deleting, &declaration, &provisions, &held, true).await;
    assert_eq!(passed, Passed::default());
    assert_eq!(
        recorded.lines(),
        [
            "google/012/instance/belmont-012-cloud delete",
            "google/012/instance/belmont-012-cloud delete 12",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev delete",
            "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev delete 14",
            "google/012/firewall/belmont-012-cloud delete",
            "google/012/firewall/belmont-012-cloud delete 13",
            "google/012/address/us-west1/belmont-012-cloud delete",
            "google/012/address/us-west1/belmont-012-cloud delete 11",
        ]
    );

    let quiet = MockServer::start().await;
    let orphaning = accounts(&declaration, &quiet);
    let (_, recorded) = pass(&orphaning, &declaration, &provisions, &held, false).await;
    assert_eq!(recorded.provisions.len(), 4);
    assert!(
        recorded
            .provisions
            .iter()
            .all(|provision| provision.action == Action::Orphan)
    );
    let mut folded = provisions.clone();
    for (index, provision) in recorded.provisions.iter().enumerate() {
        folded.insert(log::Record {
            offset: Offset::from(100 + index as u64),
            time: "2026-11-19T03:09:12Z".parse().expect("a time"),
            author: "ebaa9f5f7f2559d8cc403adfaecdf7385e66f00746721c8201f4548b3167aa98"
                .parse()
                .expect("an id"),
            payload: provision.clone(),
        });
    }
    assert_eq!(folded.iter().count(), 0);
    assert!(
        quiet
            .received_requests()
            .await
            .expect("recorded")
            .is_empty()
    );
}

// A change of zone replaces the instance: its image is staged while the old one runs, the old
// instance is deleted, and only then is the new one created, at the address it kept.
#[tokio::test(flavor = "multi_thread")]
async fn a_replacement_deletes_the_instance_before_it_creates_its_successor() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-c"));
    let mark = declaration.mark.label().to_owned();
    staging(&server, &mark).await;
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud"
        )))
        .respond_with(done("12"))
        .expect(1)
        .mount(&server)
        .await;
    instance(&server, "us-west1-c", &mark).await;
    let (provisions, held) = owned();
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(
        recorded.lines(),
        [
            "google/012/instance/belmont-012-cloud delete",
            "google/012/instance/belmont-012-cloud delete 12",
            "google/012/instance/belmont-012-cloud create",
            "google/012/instance/belmont-012-cloud create 12",
        ]
    );
    let requests = server.received_requests().await.expect("recorded");
    let position = |wanted: &str, method: &str| {
        requests
            .iter()
            .position(|request| request.url.path() == wanted && request.method.as_str() == method)
            .expect(wanted)
    };
    let images = position(&format!("{PROJECT}/global/images"), "POST");
    let deleted = position(
        &format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud"),
        "DELETE",
    );
    let created = position(&format!("{PROJECT}/zones/us-west1-c/instances"), "POST");
    assert!(
        images < deleted && deleted < created,
        "{images} {deleted} {created}"
    );
    let insert = &requests[created];
    let request_id = insert
        .url
        .query_pairs()
        .find(|(key, _)| key == "requestId")
        .expect("a request id")
        .1;
    assert_eq!(
        request_id,
        google::request_id(Offset::from(3), "google/012/instance/belmont-012-cloud")
    );
}

// The sweep deletes the staging a run left; the read lists each kind, read to the cluster's
// resources with their fields and marks; what neither the cluster's id marks nor the declaration
// names is planned unmanaged.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_lists_each_kind_and_deletes_leftover_staging() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    let mark = declaration.mark.label().to_owned();
    let description = declaration.mark.to_string();
    Mock::given(method("GET"))
        .and(path(format!("{PROJECT}/aggregated/instances")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": {
                "zones/us-west1-a": { "warning": { "code": "NO_RESULTS_ON_PAGE" } },
                "zones/us-west1-b": { "instances": [{
                    "id": "12", "name": "belmont-012-cloud", "status": "RUNNING",
                    "zone": "https://compute.googleapis.com/compute/v1/projects/belmont-012/zones/us-west1-b",
                    "machineType": "https://compute.googleapis.com/compute/v1/projects/belmont-012/zones/us-west1-b/machineTypes/e2-micro",
                    "labels": { "belmont-cluster": mark },
                    "disks": [{ "boot": true, "diskSizeGb": "30" }],
                }] },
            }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{PROJECT}/aggregated/addresses")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": { "regions/us-west1": { "addresses": [{
                "id": "11", "name": "belmont-012-cloud", "address": "203.0.113.7",
                "labels": { "belmont-cluster": mark },
                "region": "https://compute.googleapis.com/compute/v1/projects/belmont-012/regions/us-west1",
            }] } }
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{PROJECT}/global/firewalls")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{
                "id": "1", "name": "default-allow-ssh", "allowed": [{ "IPProtocol": "tcp", "ports": ["22"] }],
                "sourceRanges": ["0.0.0.0/0"],
            }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{PROJECT}/global/images")))
        .and(query_param("filter", format!("labels.belmont-cluster={mark}").as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [{ "name": "belmont-012-cloud-0a0b0c0d", "labels": { "belmont-cluster": mark } }]
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{PROJECT}/global/images/belmont-012-cloud-0a0b0c0d"
        )))
        .respond_with(done("31"))
        .expect(1)
        .mount(&server)
        .await;
    zone(&server).await;
    Mock::given(method("GET"))
        .and(path("/cloudflare/zones/zone-1/dns_records"))
        .and(query_param("page", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "result": [
                { "id": "14", "type": "A", "name": "Cloud.012.dev.", "content": "203.0.113.7", "comment": description },
                { "id": "15", "type": "A", "name": "www.012.dev", "content": "198.51.100.1", "comment": null },
            ],
            "result_info": { "page": 1, "total_pages": 1 },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let buckets = google::testing::Buckets::default();
    buckets.held.lock().expect("the buckets").extend([
        Bucket::new()
            .set_name("projects/_/buckets/belmont-00112233445566778899aabbccddeeff")
            .set_labels([("belmont-cluster", mark.as_str())]),
        Bucket::new().set_name("projects/_/buckets/someone-elses"),
    ]);
    let (accounts, stub) = accounts_with(&declaration, &server, buckets);
    let notes = accounts.sweep().await;
    let held = accounts.read(&Provisions::default()).await;
    assert_eq!(
        notes,
        [
            "deleted image belmont-012-cloud-0a0b0c0d that a run left in google/012",
            "deleted bucket belmont-00112233445566778899aabbccddeeff that a run left in google/012",
        ]
    );
    assert!(stub.calls().contains(&String::from(
        "delete projects/_/buckets/belmont-00112233445566778899aabbccddeeff"
    )));
    let google = held[&(Provider::Google, String::from("012"))]
        .as_ref()
        .expect("read");
    assert_eq!(google.len(), 3);
    assert_eq!(google[0].fields["machine-type"], "e2-micro");
    assert_eq!(google[0].fields["boot-disk-size"], "30");
    assert!(google[0].marked && google[1].marked && !google[2].marked);
    assert_eq!(google[2].fields["ingress"], "another policy");
    let records = held[&(Provider::Cloudflare, String::from("012.dev"))]
        .as_ref()
        .expect("read");
    assert!(
        matches!(&records[0].kind, Kind::Cloudflare(cloudflare::Kind::DnsRecord { name, .. }) if name == "cloud.012.dev")
    );
    assert!(records[0].marked && !records[1].marked);
    let declared = declaration
        .declared(&Provisions::default(), &held, &BTreeSet::new())
        .expect("declared");
    let entries = plan(&declared, &Provisions::default(), &held);
    let unmanaged: Vec<String> = entries
        .iter()
        .filter(|entry| entry.change == Change::Unmanaged)
        .map(|entry| entry.resource.to_string())
        .collect();
    assert_eq!(
        unmanaged,
        [
            "google/012/firewall/default-allow-ssh",
            "cloudflare/012.dev/dns_record/012.dev/A/www.012.dev 198.51.100.1",
        ]
    );
    assert!(
        entries.iter().all(|entry| matches!(
            entry.change,
            Change::Import { .. } | Change::Create { .. } | Change::Unmanaged
        )),
        "{entries:?}"
    );
}

// An operation the provider accepted and whose wait fails leaves its create unknown: the fold
// holds it pending, and the pass stops at its step.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_wait_leaves_the_create_pending() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    Mock::given(method("POST"))
        .and(path(format!("{PROJECT}/regions/us-west1/addresses")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "operation-a", "status": "RUNNING",
            "region": "https://compute.googleapis.com/compute/v1/projects/belmont-012/regions/us-west1",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/operations/operation-a"
        )))
        .respond_with(ResponseTemplate::new(403).set_body_json(json!({
            "error": { "code": 403, "status": "PERMISSION_DENIED", "message": "no" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let held = Held::from([
        ((Provider::Google, String::from("012")), Ok(Vec::new())),
        (
            (Provider::Cloudflare, String::from("012.dev")),
            Ok(Vec::new()),
        ),
    ]);
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) =
        pass(&accounts, &declaration, &Provisions::default(), &held, true).await;
    assert!(passed.stopped.is_some());
    assert_eq!(
        recorded.lines(),
        [
            "google/012/address/us-west1/belmont-012-cloud create",
            "google/012/address/us-west1/belmont-012-cloud create unknown: polling the operation: \
             403: PERMISSION_DENIED: no",
        ]
    );
    let address = Resource {
        account: String::from("012"),
        kind: Kind::Google(google::Kind::Address {
            region: "us-west1".into(),
            name: "belmont-012-cloud".into(),
        }),
    };
    assert!(matches!(
        recorded.fold().get(&address),
        Some(State::Pending { .. })
    ));
}

/// Returns [`owned`] with the instance's held `field` set to `value`.
fn owned_with(field: &'static str, value: &str) -> (Provisions, Held) {
    let (provisions, mut held) = owned();
    let google = held
        .get_mut(&(Provider::Google, String::from("012")))
        .expect("google")
        .as_mut()
        .expect("read");
    google[1]
        .fields
        .insert(field.to_owned(), serde_json::Value::from(value));
    (provisions, held)
}

/// Mounts the instance's read as holding machine type `e2-small`, and its stop, machine type and
/// start, each answered by `answer`.
async fn restart(server: &MockServer, set: ResponseTemplate) {
    running(server, "us-west1-b", "e2-small").await;
    let url = format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud");
    for (step, response) in [
        ("stop", done("12")),
        ("setMachineType", set),
        ("start", done("12")),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("{url}/{step}")))
            .respond_with(response)
            .mount(server)
            .await;
    }
}

// A machine type is set by stopping the instance, setting it and starting it; the host is then
// one the pass restarted.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_type_is_set_by_a_stop_and_a_start() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    restart(&server, done("12")).await;
    let (provisions, held) = owned_with("machine-type", "e2-small");
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    assert_eq!(passed.restarted, BTreeSet::from([name("cloud")]));
    assert_eq!(
        recorded.lines(),
        [
            "google/012/instance/belmont-012-cloud update",
            "google/012/instance/belmont-012-cloud update 12",
        ]
    );
}

// A machine type that fails to set leaves the instance stopped, and says so; the next plan
// sees the stopped instance and starts it again.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_type_that_fails_partway_says_the_instance_is_stopped() {
    let server = MockServer::start().await;
    let declaration = declaration(Some("us-west1-b"));
    restart(
        &server,
        ResponseTemplate::new(403).set_body_json(json!({
            "error": { "code": 403, "status": "PERMISSION_DENIED", "message": "no" },
        })),
    )
    .await;
    let (provisions, held) = owned_with("machine-type", "e2-small");
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert!(passed.stopped.is_some());
    assert_eq!(
        recorded.lines()[1],
        "google/012/instance/belmont-012-cloud update unknown: the instance is stopped; setting \
         the machine type failed: 403: PERMISSION_DENIED: no"
    );
    let (provisions, held) = owned_with("status", "TERMINATED");
    let declared = declaration
        .declared(&provisions, &held, &BTreeSet::new())
        .expect("declared");
    let entries = plan(&declared, &provisions, &held);
    let instance = entries
        .iter()
        .find(|entry| {
            matches!(
                entry.resource.kind,
                Kind::Google(google::Kind::Instance { .. })
            )
        })
        .expect("the instance");
    assert_eq!(
        instance.detail(),
        "status: TERMINATED -> RUNNING; stops the instance, sets its machine type, and starts it"
    );
}

// A removed host's record the listing lacks is gone, since the listing covers every zone the
// account declares or owns a record in: its deletion is recorded with no call, before the address
// is released.
#[tokio::test(flavor = "multi_thread")]
async fn a_record_the_listing_lacks_is_recorded_gone_before_its_address() {
    let server = MockServer::start().await;
    let declaration = declaration(None);
    for url in [
        format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud"),
        format!("{PROJECT}/global/firewalls/belmont-012-cloud"),
        format!("{PROJECT}/regions/us-west1/addresses/belmont-012-cloud"),
    ] {
        Mock::given(method("DELETE"))
            .and(path(url))
            .respond_with(done("1"))
            .expect(1)
            .mount(&server)
            .await;
    }
    let (provisions, mut held) = owned();
    held.insert(
        (Provider::Cloudflare, String::from("012.dev")),
        Ok(Vec::new()),
    );
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(passed.stopped, None);
    let lines = recorded.lines();
    let record = lines
        .iter()
        .position(|line| line == "cloudflare/012.dev/dns_record/012.dev/A/cloud.012.dev delete 14")
        .expect("the record's deletion");
    let address = lines
        .iter()
        .position(|line| line.starts_with("google/012/address/us-west1/belmont-012-cloud delete"))
        .expect("the address's deletion");
    assert!(record < address, "{lines:?}");
    let requests = server.received_requests().await.expect("recorded");
    assert!(
        requests
            .iter()
            .all(|request| !request.url.path().starts_with("/cloudflare/")),
        "{requests:?}"
    );
}

// A removed host's record whose account is no longer declared can only be orphaned, so its
// address is kept: the plan says why, and the pass stops before releasing it.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_is_kept_while_an_undeletable_record_may_point_at_it() {
    let server = MockServer::start().await;
    let id = "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
        .parse()
        .expect("an id");
    let google_only = [Source {
        provider: "google",
        account: "012",
        default: "project = \"belmont-012\"",
        files: BTreeMap::new(),
    }];
    let declaration =
        Declaration::new(&name("012"), id, google_only, [], BTreeMap::new()).expect("declared");
    for url in [
        format!("{PROJECT}/zones/us-west1-b/instances/belmont-012-cloud"),
        format!("{PROJECT}/global/firewalls/belmont-012-cloud"),
    ] {
        Mock::given(method("DELETE"))
            .and(path(url))
            .respond_with(done("1"))
            .mount(&server)
            .await;
    }
    Mock::given(method("DELETE"))
        .and(path(format!(
            "{PROJECT}/regions/us-west1/addresses/belmont-012-cloud"
        )))
        .respond_with(done("11"))
        .expect(0)
        .mount(&server)
        .await;
    let (provisions, mut held) = owned();
    held.remove(&(Provider::Cloudflare, String::from("012.dev")));
    let declared = declaration
        .declared(&provisions, &held, &BTreeSet::new())
        .expect("declared");
    let entries = plan(&declared, &provisions, &held);
    let address = entries
        .iter()
        .find(|entry| {
            matches!(
                entry.resource.kind,
                Kind::Google(google::Kind::Address { .. })
            )
        })
        .expect("the address");
    assert_eq!(address.word(), "failed");
    assert!(
        address
            .detail()
            .starts_with("kept: cloudflare/012.dev/dns_record"),
        "{}",
        address.detail()
    );
    let accounts = accounts(&declaration, &server);
    let (passed, recorded) = pass(&accounts, &declaration, &provisions, &held, true).await;
    assert_eq!(
        passed.stopped.as_deref(),
        Some("stopped at google address deletion")
    );
    assert!(
        recorded
            .lines()
            .iter()
            .any(|line| line.ends_with("dns_record/012.dev/A/cloud.012.dev orphan"))
    );
}

// An account whose provider's token is missing is unopened, naming the token to seal; reading
// it calls no API.
#[test]
fn an_account_without_its_token_is_unopened() {
    let accounts = declaration(None).open(&Seed::<Root>::generate());
    let unopened: Vec<(Provider, &str, &str)> = accounts.unopened().collect();
    assert_eq!(
        unopened,
        [
            (
                Provider::Google,
                "012",
                "expected the token clusters/012/providers/google/token.secret, found none; seal \
                 it with `belmont secret clusters/012/providers/google/token.secret`"
            ),
            (
                Provider::Cloudflare,
                "012.dev",
                "expected the token clusters/012/providers/cloudflare/token.secret, found none; \
                 seal it with `belmont secret clusters/012/providers/cloudflare/token.secret`"
            ),
        ]
    );
}
