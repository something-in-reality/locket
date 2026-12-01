//! The Google Cloud provider against Compute Engine and Cloud Storage served on loopback, each
//! exchange as the APIs' references state it: a request the client repeats, skips or changes
//! fails its mock's expectation.

use std::collections::BTreeMap;
use std::io::Write as _;

use futures_util::future::LocalBoxFuture;
use google_cloud_auth::credentials::anonymous;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::kind::Kind as _;
use crate::plan::{Change, Held, Plan};
use crate::resource::{Provider as ResourceProvider, Resource};
use crate::{Declaration, Source, Subject};

const PROJECT: &str = "acme-infra";

/// The boot disk of every host: its bytes, written to a new temporary file on each call.
struct Disk(&'static [u8]);

impl Images for Disk {
    fn disk<'a>(
        &'a self,
        _: &'a str,
    ) -> LocalBoxFuture<'a, Result<File, Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move {
            let mut file = tempfile::tempfile()?;
            file.write_all(self.0)?;
            Ok(file)
        })
    }
}

/// The client of the project against `server`, with no credentials.
fn client<'a>(server: &MockServer, images: Option<&'a dyn Images>) -> Client<'a> {
    let storage = format!("{}/", server.uri());
    Client::at(
        PROJECT,
        anonymous::Builder::new().build(),
        (&server.uri(), &storage),
        images,
    )
}

/// The host `forge`: aarch64 in `us-central1-a`, a C4A machine with a 100 GiB disk, serving
/// HTTPS and the daemon's port.
fn forge() -> Host {
    Host {
        name: String::from("forge"),
        project: String::from(PROJECT),
        zone: "us-central1-a".parse().expect("a zone"),
        machine_type: String::from("c4a-standard-4"),
        disk: 100,
        architecture: Architecture::Arm64,
        ports: vec![
            "443/tcp".parse().expect("a port"),
            Port::new(Protocol::Udp, 23566),
            "443/udp".parse().expect("a port"),
        ],
    }
}

/// The declaration of the project, with `hosts`.
fn declared(hosts: Vec<Host>) -> Declaration {
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        default: "",
        files: BTreeMap::new(),
    };
    Declaration::new([project])
        .expect("the project")
        .with_hosts(hosts)
        .expect("its hosts")
}

/// Returns `path` of Compute's API in the project.
fn compute(path: &str) -> String {
    format!("/compute/v1/projects/{PROJECT}/{path}")
}

/// An operation Compute answers done.
fn done() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "kind": "compute#operation", "id": "1", "name": "operation-1", "status": "DONE",
        "progress": 100,
    }))
}

/// An error answer of Compute or Cloud Storage, of `status` with `message`.
fn error(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": { "code": status, "message": message, "errors": [{ "message": message }] },
    }))
}

/// The instance `belmont-forge` as Compute answers it, in `status`, of `machine_type`.
fn held_instance(status: &str, machine_type: &str) -> Json {
    json!({
        "kind": "compute#instance", "id": "7", "name": "belmont-forge",
        "zone": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a"),
        "machineType": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a/machineTypes/{machine_type}"),
        "status": status,
        "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64", "autoDelete": true }],
        "tags": { "items": ["belmont-forge"] },
    })
}

// A host declares its address in its region, a firewall rule of its ports sorted, and its
// instance; the project's network goes with its hosts.
#[test]
fn a_host_declares_its_address_firewall_rule_and_instance() {
    let declaration = declared(vec![forge()]);
    let lines: Vec<String> = declaration
        .resources()
        .iter()
        .map(|(resource, fields)| format!("{resource} {}", Json::from_iter(fields.clone())))
        .collect();
    assert_eq!(
        lines,
        [
            "google-cloud/acme-infra/network/belmont {\"autoCreateSubnetworks\":true,\"mtu\":1500}",
            "google-cloud/acme-infra/address/us-central1/belmont-forge \
             {\"addressType\":\"EXTERNAL\",\"networkTier\":\"PREMIUM\"}",
            "google-cloud/acme-infra/firewall/belmont-forge \
             {\"allowed\":[\"tcp:443\",\"udp:23566\",\"udp:443\"],\"sourceRanges\":[\"0.0.0.0/0\"],\
             \"targetTags\":[\"belmont-forge\"]}",
            "google-cloud/acme-infra/instance/belmont-forge \
             {\"architecture\":\"ARM64\",\"diskSizeGb\":100,\"machineType\":\"c4a-standard-4\",\
             \"status\":\"RUNNING\",\"zone\":\"us-central1-a\"}",
        ]
    );
    assert!(declared(Vec::new()).resources().is_empty());
}

// A host names a declared project, and a staging bucket within Cloud Storage's length.
#[test]
fn a_host_names_a_declared_project_and_a_bucket_of_valid_length() {
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        default: "",
        files: BTreeMap::new(),
    };
    let other = Host {
        project: String::from("other-project"),
        ..forge()
    };
    let refused = Declaration::new([project.clone()])
        .expect("the project")
        .with_hosts([other])
        .expect_err("an unknown project");
    assert_eq!(
        refused.to_string(),
        "unknown project `other-project` of host `forge`: declare it as \
         `services/google-cloud/other-project/default.toml`"
    );
    let long = Host {
        name: "h".repeat(50),
        ..forge()
    };
    let refused = Declaration::new([project.clone()])
        .expect("the project")
        .with_hosts([long])
        .expect_err("a long name");
    assert!(
        refused.to_string().contains("longer than 63 characters"),
        "{refused}"
    );
    let file = Source {
        files: BTreeMap::from([("extra", "")]),
        ..project
    };
    assert!(Declaration::new([file]).is_err());
}

// A zone is `<region>-<letter>`; a port is `<port>[-<port>]/<tcp|udp>`.
#[test]
fn zones_and_ports_read_as_compute_names_them() {
    let zone: Zone = "northamerica-northeast1-b".parse().expect("a zone");
    assert_eq!(zone.region(), "northamerica-northeast1");
    for invalid in [
        "us-central1",
        "us-central1-ab",
        "central1-a",
        "US-central1-a",
        "-a",
    ] {
        assert!(invalid.parse::<Zone>().is_err(), "{invalid}");
    }
    let range: Port = "60000-61000/udp".parse().expect("a range");
    assert_eq!(range.ports(), 60000..=61000);
    assert_eq!(range.protocol(), Protocol::Udp);
    assert_eq!(range.to_string(), "60000-61000/udp");
    assert_eq!(range.allowed(), "udp:60000-61000");
    for invalid in ["443", "443/sctp", "0/tcp", "2-1/tcp", "70000/tcp", "a/tcp"] {
        assert!(invalid.parse::<Port>().is_err(), "{invalid}");
    }
}

/// Returns the change the plan holds of the declared instance of `forge` against an instance
/// held with `fields` changed.
fn instance_change(changed: Json) -> Change {
    let declaration = declared(vec![forge()]);
    let resource = Resource {
        account: String::from(PROJECT),
        kind: ResourceKind::GoogleCloud(Kind::Instance {
            name: String::from("belmont-forge"),
        }),
    };
    let mut fields = declaration.resources()[&resource].clone();
    fields.extend(serde_json::from_value::<Fields<Json>>(changed).expect("fields"));
    let held = Listed {
        kind: resource.kind.clone(),
        id: String::from("us-central1-a/belmont-forge"),
        fields,
    };
    let declared = BTreeMap::from([(resource.clone(), declaration.resources()[&resource].clone())]);
    let account = BTreeMap::from([(String::from(PROJECT), Ok(Listing::from(vec![held])))]);
    let plan = Plan::new(
        &declared,
        &Held::from([(ResourceProvider::GoogleCloud, Ok(account))]),
    );
    plan.entries()[0].change.clone()
}

// A running instance agrees while it starts; a stopped one is started; a larger disk grows it
// and a machine type is asked; a smaller disk, another zone or architecture replaces it.
#[test]
fn an_instance_changes_in_place_or_is_replaced_as_compute_allows() {
    for status in ["RUNNING", "PROVISIONING", "STAGING"] {
        assert_eq!(
            instance_change(json!({ "status": status })),
            Change::Unchanged
        );
    }
    let words = |changed: Json| match instance_change(changed) {
        Change::Update { .. } => "update",
        Change::Replace { .. } => "replace",
        _ => "other",
    };
    assert_eq!(words(json!({ "status": "TERMINATED" })), "update");
    assert_eq!(words(json!({ "diskSizeGb": 64 })), "update");
    assert_eq!(words(json!({ "machineType": "c4a-standard-2" })), "update");
    assert_eq!(words(json!({ "diskSizeGb": 200 })), "replace");
    assert_eq!(words(json!({ "zone": "us-central1-b" })), "replace");
    assert_eq!(words(json!({ "architecture": "X86_64" })), "replace");
    let info = Kind::Instance {
        name: String::from("belmont-forge"),
    }
    .info();
    let machine = Difference {
        field: String::from(MACHINE_TYPE),
        held: json!("c4a-standard-2"),
        declared: json!("c4a-standard-4"),
    };
    assert!(info.asks(&machine));
    let grow = Difference {
        field: String::from(DISK),
        held: json!(64),
        declared: json!(100),
    };
    assert!(!info.asks(&grow));
}

// Without the cluster's hosts, a project is not read; with them, its token is opened.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_is_read_only_with_the_clusters_hosts() {
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        default: "",
        files: BTreeMap::new(),
    };
    let token = |_| Ok::<_, std::io::Error>(String::from("{}").into());
    let unread = Declaration::new([project]).expect("the project");
    let plan = unread.open(token, None).plan().await;
    assert_eq!(
        plan.unread(),
        [(
            Subject::Provider(ResourceProvider::GoogleCloud),
            Failure::Refused(String::from(
                "not read: its resources derive from the cluster's hosts"
            ))
        )]
    );
    let plan = declared(vec![forge()]).open(token, None).plan().await;
    assert!(
        matches!(
            plan.unread(),
            [(provider, Failure::Refused(message))]
                if *provider == Subject::Provider(ResourceProvider::GoogleCloud) && message.contains("google-cloud token")
        ),
        "{plan:?}"
    );
}

/// Mounts the lists of the project: the network `default` and `belmont`; an address, a firewall
/// rule and an instance of belmont's and one of the owner's each; an image and a bucket an
/// interrupted creation of `belmont-old` left.
async fn serve_lists(server: &MockServer) {
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    Mock::given(method("GET"))
        .and(path(compute("global/networks")))
        .respond_with(answer(json!({
            "kind": "compute#networkList",
            "items": [
                { "name": "default", "autoCreateSubnetworks": true, "mtu": 1460 },
                { "name": "belmont", "autoCreateSubnetworks": true, "mtu": 1500 },
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("aggregated/addresses")))
        .respond_with(answer(json!({
            "kind": "compute#addressAggregatedList",
            "items": {
                "regions/us-central1": { "addresses": [
                    { "name": "belmont-forge", "address": "203.0.113.7", "addressType": "EXTERNAL",
                      "networkTier": "PREMIUM",
                      "region": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1") },
                    { "name": "website", "address": "203.0.113.8", "addressType": "EXTERNAL",
                      "networkTier": "PREMIUM",
                      "region": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1") },
                ] },
                "regions/europe-west4": { "warning": { "code": "NO_RESULTS_ON_PAGE" } },
            },
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls")))
        .respond_with(answer(json!({
            "items": [
                { "name": "belmont-forge", "direction": "INGRESS",
                  "allowed": [
                      { "IPProtocol": "udp", "ports": ["23566", "443"] },
                      { "IPProtocol": "tcp", "ports": ["443"] },
                  ],
                  "sourceRanges": ["0.0.0.0/0"], "targetTags": ["belmont-forge"] },
                { "name": "default-allow-ssh", "allowed": [{ "IPProtocol": "tcp", "ports": ["22"] }] },
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("aggregated/instances")))
        .respond_with(answer(json!({
            "items": {
                "zones/us-central1-a": { "instances": [
                    held_instance("RUNNING", "c4a-standard-4"),
                    { "name": "owners-vm", "status": "RUNNING" },
                ] },
            },
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/images")))
        .respond_with(answer(json!({
            "items": [{ "name": "belmont-old" }, { "name": "debian-custom" }],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(query_param("prefix", "acme-infra-belmont-"))
        .respond_with(answer(json!({
            "kind": "storage#buckets",
            "items": [{ "name": "acme-infra-belmont-old" }, { "name": "acme-infra-belmont-gone" }],
        })))
        .expect(1)
        .mount(server)
        .await;
}

// A read lists the network `belmont` and each object named `belmont-…`, each as the plan
// compares it, and what interrupted creations staged, an image and a bucket of one name as one.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_lists_what_belmont_named() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let listing = client(&server, None).read(&[]).await.expect("a read");
    let lines: Vec<String> = listing
        .listed
        .iter()
        .map(|listed| {
            format!(
                "{} {} {}",
                kind_of(listed),
                listed.id,
                Json::from_iter(listed.fields.clone())
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            "network/belmont belmont {\"autoCreateSubnetworks\":true,\"mtu\":1500}",
            "address/us-central1/belmont-forge us-central1/belmont-forge \
             {\"address\":\"203.0.113.7\",\"addressType\":\"EXTERNAL\",\"networkTier\":\"PREMIUM\"}",
            "firewall/belmont-forge belmont-forge \
             {\"allowed\":[\"tcp:443\",\"udp:23566\",\"udp:443\"],\"sourceRanges\":[\"0.0.0.0/0\"],\
             \"targetTags\":[\"belmont-forge\"]}",
            "instance/belmont-forge us-central1-a/belmont-forge \
             {\"architecture\":\"ARM64\",\"diskSizeGb\":100,\"machineType\":\"c4a-standard-4\",\
             \"status\":\"RUNNING\",\"zone\":\"us-central1-a\"}",
            "staging/belmont-gone belmont-gone {\"bucket\":\"acme-infra-belmont-gone\",\"image\":false}",
            "staging/belmont-old belmont-old {\"bucket\":\"acme-infra-belmont-old\",\"image\":true}",
        ]
    );
}

/// Returns the kind of `listed`, a Google Cloud resource, as its path writes it.
fn kind_of(listed: &Listed) -> String {
    match &listed.kind {
        ResourceKind::GoogleCloud(kind) => kind.to_string(),
        kind => panic!("not Google Cloud's: {kind:?}"),
    }
}

// The project's plan against what it holds: what the declaration names is unchanged, and the
// staging is undeclared, its removal asked.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_plans_against_what_it_holds() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let listing = client(&server, None).read(&[]).await.expect("a read");
    let declaration = declared(vec![forge()]);
    let account = BTreeMap::from([(String::from(PROJECT), Ok(listing))]);
    let plan = Plan::new(
        declaration.resources(),
        &Held::from([(ResourceProvider::GoogleCloud, Ok(account))]),
    );
    let lines: Vec<String> = plan
        .entries()
        .iter()
        .map(|entry| format!("{} {}", entry.resource, entry.word()))
        .collect();
    assert_eq!(
        lines,
        [
            "google-cloud/acme-infra/network/belmont unchanged",
            "google-cloud/acme-infra/address/us-central1/belmont-forge unchanged",
            "google-cloud/acme-infra/firewall/belmont-forge unchanged",
            "google-cloud/acme-infra/instance/belmont-forge unchanged",
            "google-cloud/acme-infra/staging/belmont-gone undeclared",
            "google-cloud/acme-infra/staging/belmont-old undeclared",
        ]
    );
    let questions: Vec<String> = plan
        .questions()
        .map(|question| question.to_string())
        .collect();
    assert_eq!(
        questions,
        [
            "delete google-cloud/acme-infra/staging/belmont-gone",
            "delete google-cloud/acme-infra/staging/belmont-old",
        ]
    );
}

/// Mounts the deletion of what the creation of `belmont-forge` staged, answered by
/// `image`, `object` and `bucket`, each expected `times`.
async fn serve_unstage(
    server: &MockServer,
    (image, object, bucket): (ResponseTemplate, ResponseTemplate, ResponseTemplate),
    times: u64,
) {
    Mock::given(method("DELETE"))
        .and(path(compute("global/images/belmont-forge")))
        .respond_with(image)
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/storage/v1/b/acme-infra-belmont-forge/o/disk.tar.gz"))
        .respond_with(object)
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/storage/v1/b/acme-infra-belmont-forge"))
        .respond_with(bucket)
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
}

/// Mounts the machine type `c4a-standard-4` of `architecture`, and the address
/// `belmont-forge`.
async fn serve_machine(server: &MockServer, architecture: &str) {
    Mock::given(method("GET"))
        .and(path(compute(
            "zones/us-central1-a/machineTypes/c4a-standard-4",
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "c4a-standard-4", "architecture": architecture, "guestCpus": 4,
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("regions/us-central1/addresses/belmont-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "belmont-forge", "address": "203.0.113.7", "addressType": "EXTERNAL",
        })))
        .expect(1)
        .mount(server)
        .await;
}

/// The declared fields of the instance of `forge`.
fn instance_fields() -> Fields<Json> {
    resources(PROJECT, &[forge()])
        .expect("the resources")
        .into_iter()
        .find(|(kind, _)| matches!(kind, Kind::Instance { .. }))
        .expect("the instance")
        .1
}

// An instance is created from its host's disk: its machine type's architecture is checked, its
// address read, a leftover staging cleared, the disk archived into a new bucket of its region by
// a resumable upload, imported as an ARM64, UEFI and gVNIC image, the instance made from it on
// the network and address, and the staging deleted.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_created_from_its_hosts_staged_disk() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let none = || error(404, "not found");
    serve_unstage(&server, (none(), none(), none()), 1).await;
    let deleted = || ResponseTemplate::new(204);
    serve_unstage(&server, (done(), deleted(), deleted()), 1).await;
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(body_partial_json(json!({
            "name": "acme-infra-belmont-forge", "location": "us-central1",
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "acme-infra-belmont-forge",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let session = format!("{}/upload/session/1", server.uri());
    Mock::given(method("POST"))
        .and(path("/upload/storage/v1/b/acme-infra-belmont-forge/o"))
        .and(query_param("uploadType", "resumable"))
        .and(query_param("name", "disk.tar.gz"))
        .respond_with(ResponseTemplate::new(200).insert_header("location", session.as_str()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/upload/session/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": "disk.tar.gz" })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("global/images")))
        .and(body_partial_json(json!({
            "name": "belmont-forge",
            "architecture": "ARM64",
            "rawDisk": { "source": "https://storage.googleapis.com/acme-infra-belmont-forge/disk.tar.gz" },
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }],
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("zones/us-central1-a/instances")))
        .and(body_partial_json(json!({
            "name": "belmont-forge",
            "machineType": "zones/us-central1-a/machineTypes/c4a-standard-4",
            "disks": [{
                "boot": true, "autoDelete": true,
                "initializeParams": {
                    "diskName": "belmont-forge", "diskSizeGb": "100",
                    "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
                    "sourceImage": "projects/acme-infra/global/images/belmont-forge",
                },
            }],
            "networkInterfaces": [{
                "network": "global/networks/belmont", "nicType": "GVNIC",
                "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "natIP": "203.0.113.7",
                                    "networkTier": "PREMIUM" }],
            }],
            "tags": { "items": ["belmont-forge"] },
            "shieldedInstanceConfig": { "enableSecureBoot": false },
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/instances/belmont-forge")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(held_instance("RUNNING", "c4a-standard-4")),
        )
        .expect(1)
        .mount(&server)
        .await;

    let disk = Disk(b"a GPT disk");
    let name = String::from("belmont-forge");
    let created = client(&server, Some(&disk))
        .create(&Kind::Instance { name }, &instance_fields())
        .await
        .expect("created");
    assert_eq!(created.id, "us-central1-a/belmont-forge");
    let requests = server.received_requests().await.expect("requests");
    let creating = requests
        .iter()
        .position(|request| request.url.path() == compute("zones/us-central1-a/instances"))
        .expect("the instance's creation");
    let after: Vec<&str> = requests[creating + 1..]
        .iter()
        .map(|request| request.url.path())
        .collect();
    assert!(
        after.contains(&compute("global/images/belmont-forge").as_str())
            && after.contains(&"/storage/v1/b/acme-infra-belmont-forge"),
        "the staging is deleted after the creation: {after:?}"
    );
    let upload = requests
        .iter()
        .find(|request| request.url.path() == "/upload/session/1")
        .expect("the upload");
    let range = upload.headers.get("content-range").expect("a range");
    assert!(
        range.to_str().expect("text").starts_with("bytes 0-"),
        "{range:?}"
    );
}

// A machine type of another architecture than the host's is refused before any disk is
// staged.
#[tokio::test(flavor = "multi_thread")]
async fn a_machine_type_of_another_architecture_is_refused_first() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(compute(
            "zones/us-central1-a/machineTypes/c4a-standard-4",
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "c4a-standard-4", "architecture": "X86_64",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let name = String::from("belmont-forge");
    let refused = client(&server, Some(&Disk(b"")))
        .create(&Kind::Instance { name }, &instance_fields())
        .await;
    assert_eq!(
        refused,
        Err(Failure::Refused(String::from(
            "machine type `c4a-standard-4` is X86_64; host `forge` is ARM64"
        )))
    );
    assert_eq!(server.received_requests().await.expect("requests").len(), 1);
}

// A creation that fails at the image still deletes what it staged, and fails with Compute's
// answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_creation_deletes_what_it_staged() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let none = || error(404, "not found");
    serve_unstage(&server, (none(), none(), none()), 2).await;
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .respond_with(error(
            409,
            "Your previous request to create the named bucket succeeded",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let name = String::from("belmont-forge");
    let failed = client(&server, Some(&Disk(b"a GPT disk")))
        .create(&Kind::Instance { name }, &instance_fields())
        .await;
    assert_eq!(
        failed,
        Err(Failure::Refused(String::from(
            "failed to create bucket `acme-infra-belmont-forge`: 409: Your previous request to \
             create the named bucket succeeded"
        )))
    );
}

// A machine type is set with the instance stopped, then it is started; a larger disk is
// resized in place.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_resized_with_its_machine_stopped() {
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/belmont-forge");
    Mock::given(method("POST"))
        .and(path(compute(
            "zones/us-central1-a/disks/belmont-forge/resize",
        )))
        .and(body_partial_json(json!({ "sizeGb": "200" })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{instance}/stop")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{instance}/setMachineType")))
        .and(body_partial_json(json!({
            "machineType": "zones/us-central1-a/machineTypes/c4a-standard-8",
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("{instance}/start")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(instance.as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(held_instance("RUNNING", "c4a-standard-8")),
        )
        .expect(1)
        .mount(&server)
        .await;
    let held = Listed {
        kind: ResourceKind::GoogleCloud(Kind::Instance {
            name: String::from("belmont-forge"),
        }),
        id: String::from("us-central1-a/belmont-forge"),
        fields: Fields::new(),
    };
    let fields = Fields::from([
        (String::from(DISK), json!(200)),
        (String::from(MACHINE_TYPE), json!("c4a-standard-8")),
    ]);
    let updated = client(&server, None)
        .update(
            &Kind::Instance {
                name: String::from("belmont-forge"),
            },
            &held,
            &fields,
        )
        .await
        .expect("updated");
    assert_eq!(updated.fields[MACHINE_TYPE], json!("c4a-standard-8"));
    let order: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| {
            request
                .url
                .path()
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .collect();
    assert_eq!(
        order,
        ["resize", "stop", "setMachineType", "start", "belmont-forge"]
    );
}

// A network is created as declared; a firewall rule's ports are sent grouped by protocol; an
// object Compute does not hold is absent, and its other errors keep their status.
#[tokio::test(flavor = "multi_thread")]
async fn objects_are_created_and_errors_classified() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(compute("global/networks")))
        .and(body_partial_json(json!({
            "name": "belmont", "autoCreateSubnetworks": true, "mtu": 1500,
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/networks/belmont")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "belmont", "autoCreateSubnetworks": true, "mtu": 1500,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("global/firewalls")))
        .and(body_partial_json(json!({
            "name": "belmont-forge", "network": "global/networks/belmont", "direction": "INGRESS",
            "allowed": [
                { "IPProtocol": "tcp", "ports": ["443"] },
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["belmont-forge"],
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls/belmont-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "belmont-forge",
            "allowed": [
                { "IPProtocol": "tcp", "ports": ["443"] },
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["belmont-forge"],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("zones/us-central1-a/instances/belmont-gone")))
        .respond_with(error(404, "The resource 'belmont-gone' was not found"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/belmont")))
        .respond_with(error(
            400,
            "The network resource 'belmont' is already being used",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server, None);
    let network = client
        .create(&Kind::Network, &Fields::new())
        .await
        .expect("a network");
    assert_eq!(network.fields[MTU], json!(1500));
    let declared = resources(PROJECT, &[forge()]).expect("the resources");
    let (kind, fields) = declared
        .iter()
        .find(|(kind, _)| matches!(kind, Kind::Firewall { .. }))
        .expect("the rule");
    let rule = client.create(kind, fields).await.expect("a rule");
    assert_eq!(rule.fields, *fields);
    let gone = Kind::Instance {
        name: String::from("belmont-gone"),
    };
    assert!(matches!(
        client.delete(&gone, "us-central1-a/belmont-gone").await,
        Err(Failure::Absent(message)) if message.starts_with("404: ")
    ));
    assert!(matches!(
        client.delete(&Kind::Network, "belmont").await,
        Err(Failure::Refused(message)) if message.contains("already being used")
    ));
}

// An upload resumes from where Cloud Storage says it holds the bytes to.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_resumes_from_what_storage_holds() {
    let server = MockServer::start().await;
    let session = format!("{}/upload/session/2", server.uri());
    Mock::given(method("POST"))
        .and(path("/upload/storage/v1/b/bucket/o"))
        .respond_with(ResponseTemplate::new(200).insert_header("location", session.as_str()))
        .expect(1)
        .mount(&server)
        .await;
    let length = CHUNK_BYTES + 10;
    let first = format!("bytes 0-{}/{length}", CHUNK_BYTES - 1);
    Mock::given(method("PUT"))
        .and(path("/upload/session/2"))
        .and(header("content-range", first.as_str()))
        .respond_with(
            ResponseTemplate::new(308)
                .insert_header("range", format!("bytes=0-{}", CHUNK_BYTES - 1)),
        )
        .expect(1)
        .mount(&server)
        .await;
    let last = format!("bytes {CHUNK_BYTES}-{}/{length}", length - 1);
    Mock::given(method("PUT"))
        .and(path("/upload/session/2"))
        .and(header("content-range", last.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": "disk.tar.gz" })))
        .expect(1)
        .mount(&server)
        .await;
    let mut archive = tempfile::tempfile().expect("an archive");
    archive
        .write_all(&vec![7; usize::try_from(length).expect("a length")])
        .expect("its bytes");
    client(&server, None)
        .upload("bucket", archive, length)
        .await
        .expect("uploaded");
}

/// One chunk of an upload, as the tests count it.
const CHUNK_BYTES: u64 = 8 << 20;
