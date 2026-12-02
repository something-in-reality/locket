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
use crate::fixtures::{PROJECT, compute, declared, done};
use crate::plan::{Change, Held, Plan};
use crate::resource::{Provider as ResourceProvider, Resource};
use crate::{Declaration, Source, Subject};

/// The digest of the image every host boots in the tests.
const DIGEST: &str = "0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb";

/// The digest of an image of the same architecture the project kept before.
const OLDER: &str = "1b2n8wqpamqvbxd2fbm1nh0yzynvl2fc";

/// The digest of an image of another architecture the project keeps.
const OTHER: &str = "9x2n8wqpamqvbxd2fbm1nh0yzynvl2fd";

/// The source of every host's disks: the image of `digest`, which this machine gives unless
/// `unavailable` says why not; its disk and the credential's volume, each written to a new
/// temporary file on each call; and the count of the disks it gave.
struct Disks {
    digest: &'static str,
    unavailable: Option<&'static str>,
    given: std::cell::Cell<u32>,
}

impl Disks {
    /// The source of an image of `digest` this machine gives.
    fn of(digest: &'static str) -> Disks {
        Disks {
            digest,
            unavailable: None,
            given: std::cell::Cell::new(0),
        }
    }
}

/// Returns a new temporary file holding `bytes`.
fn file(bytes: &[u8]) -> Result<File, Box<dyn std::error::Error + Send + Sync>> {
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    Ok(file)
}

impl Images for Disks {
    fn image<'a>(
        &'a self,
        _: &'a str,
    ) -> LocalBoxFuture<'a, Result<BootImage, Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move {
            Ok(BootImage {
                digest: self.digest.to_owned(),
                unavailable: self.unavailable.map(str::to_owned),
            })
        })
    }

    fn disk<'a>(
        &'a self,
        _: &'a str,
    ) -> LocalBoxFuture<'a, Result<File, Box<dyn std::error::Error + Send + Sync>>> {
        self.given.set(self.given.get() + 1);
        Box::pin(async move { file(b"a GPT disk") })
    }

    fn volume<'a>(
        &'a self,
        _: &'a str,
    ) -> LocalBoxFuture<'a, Result<File, Box<dyn std::error::Error + Send + Sync>>> {
        Box::pin(async move { file(b"a FAT volume") })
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

/// An error answer of Compute or Cloud Storage, of `status` with `message`.
fn error(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": { "code": status, "message": message, "errors": [{ "message": message }] },
    }))
}

/// The instance `locket-forge` as Compute answers it, in `status`, of `machine_type`.
fn held_instance(status: &str, machine_type: &str) -> Json {
    json!({
        "kind": "compute#instance", "id": "7", "name": "locket-forge",
        "zone": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a"),
        "machineType": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a/machineTypes/{machine_type}"),
        "status": status,
        "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64", "autoDelete": true }],
        "tags": { "items": ["locket-forge"] },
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
            "google-cloud/acme-infra/network/locket {\"autoCreateSubnetworks\":true,\"mtu\":1500}",
            "google-cloud/acme-infra/address/us-central1/locket-forge \
             {\"addressType\":\"EXTERNAL\",\"networkTier\":\"PREMIUM\"}",
            "google-cloud/acme-infra/firewall/locket-forge \
             {\"allowed\":[\"tcp:443\",\"udp:23566\",\"udp:443\"],\"sourceRanges\":[\"0.0.0.0/0\"],\
             \"targetTags\":[\"locket-forge\"]}",
            "google-cloud/acme-infra/instance/locket-forge \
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
            name: String::from("locket-forge"),
        }),
    };
    let mut fields = declaration.resources()[&resource].clone();
    fields.extend(serde_json::from_value::<Fields<Json>>(changed).expect("fields"));
    let held = Listed {
        kind: resource.kind.clone(),
        id: String::from("us-central1-a/locket-forge"),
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
// and a machine type is set; a smaller disk, another zone or architecture replaces it.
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

/// Mounts the lists of the project: the network `default` and `locket`; an address, a firewall
/// rule and an instance of locket's and one of the owner's each; an image and a bucket an
/// interrupted creation of `locket-old` left.
async fn serve_lists(server: &MockServer) {
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    Mock::given(method("GET"))
        .and(path(compute("global/networks")))
        .respond_with(answer(json!({
            "kind": "compute#networkList",
            "items": [
                { "name": "default", "autoCreateSubnetworks": true, "mtu": 1460 },
                { "name": "locket", "autoCreateSubnetworks": true, "mtu": 1500 },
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
                    { "name": "locket-forge", "address": "203.0.113.7", "addressType": "EXTERNAL",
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
                { "name": "locket-forge", "direction": "INGRESS",
                  "allowed": [
                      { "IPProtocol": "udp", "ports": ["23566", "443"] },
                      { "IPProtocol": "tcp", "ports": ["443"] },
                  ],
                  "sourceRanges": ["0.0.0.0/0"], "targetTags": ["locket-forge"] },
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
            "items": [
                { "name": "locket-old" },
                { "name": "debian-custom" },
                { "name": format!("locket-image-{DIGEST}"), "architecture": "ARM64",
                  "status": "READY" },
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(query_param("prefix", "acme-infra-locket-"))
        .respond_with(answer(json!({
            "kind": "storage#buckets",
            "items": [{ "name": "acme-infra-locket-old" }, { "name": "acme-infra-locket-gone" }],
        })))
        .expect(1)
        .mount(server)
        .await;
}

// A read lists the network `locket` and each object named `locket-…`, each as the plan
// compares it, and what interrupted creations staged, an image and a bucket of one name as one;
// an image the project keeps for new instances is not staging.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_lists_what_locket_named() {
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
            "network/locket locket {\"autoCreateSubnetworks\":true,\"mtu\":1500}",
            "address/us-central1/locket-forge us-central1/locket-forge \
             {\"address\":\"203.0.113.7\",\"addressType\":\"EXTERNAL\",\"networkTier\":\"PREMIUM\"}",
            "firewall/locket-forge locket-forge \
             {\"allowed\":[\"tcp:443\",\"udp:23566\",\"udp:443\"],\"sourceRanges\":[\"0.0.0.0/0\"],\
             \"targetTags\":[\"locket-forge\"]}",
            "instance/locket-forge us-central1-a/locket-forge \
             {\"architecture\":\"ARM64\",\"diskSizeGb\":100,\"machineType\":\"c4a-standard-4\",\
             \"status\":\"RUNNING\",\"zone\":\"us-central1-a\"}",
            "staging/locket-gone locket-gone {\"bucket\":\"acme-infra-locket-gone\",\"image\":false}",
            "staging/locket-old locket-old {\"bucket\":\"acme-infra-locket-old\",\"image\":true}",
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
// staging is removed.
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
            "google-cloud/acme-infra/network/locket unchanged",
            "google-cloud/acme-infra/address/us-central1/locket-forge unchanged",
            "google-cloud/acme-infra/firewall/locket-forge unchanged",
            "google-cloud/acme-infra/instance/locket-forge unchanged",
            "google-cloud/acme-infra/staging/locket-gone removed",
            "google-cloud/acme-infra/staging/locket-old removed",
        ]
    );
}

/// Mounts the deletion of what the creation of `locket-forge` staged, answered by
/// `image`, `object` and `bucket`, each expected `times`.
async fn serve_unstage(
    server: &MockServer,
    (image, object, bucket): (ResponseTemplate, ResponseTemplate, ResponseTemplate),
    times: u64,
) {
    Mock::given(method("DELETE"))
        .and(path(compute("global/images/locket-forge")))
        .respond_with(image)
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/storage/v1/b/acme-infra-locket-forge/o/disk.tar.gz"))
        .respond_with(object)
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/storage/v1/b/acme-infra-locket-forge"))
        .respond_with(bucket)
        .up_to_n_times(times)
        .expect(times)
        .mount(server)
        .await;
}

/// Mounts the machine type `c4a-standard-4` of `architecture`, and the address
/// `locket-forge`.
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
        .and(path(compute("regions/us-central1/addresses/locket-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "locket-forge", "address": "203.0.113.7", "addressType": "EXTERNAL",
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

/// Mounts the creation of a bucket `acme-infra-locket-forge` and an upload to it, each
/// expected `times`.
async fn serve_upload(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(body_partial_json(json!({
            "name": "acme-infra-locket-forge", "location": "us-central1",
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "acme-infra-locket-forge",
        })))
        .expect(times)
        .mount(server)
        .await;
    let session = format!("{}/upload/session/1", server.uri());
    Mock::given(method("POST"))
        .and(path("/upload/storage/v1/b/acme-infra-locket-forge/o"))
        .and(query_param("uploadType", "resumable"))
        .and(query_param("name", "disk.tar.gz"))
        .respond_with(ResponseTemplate::new(200).insert_header("location", session.as_str()))
        .expect(times)
        .mount(server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/upload/session/1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": "disk.tar.gz" })))
        .expect(times)
        .mount(server)
        .await;
}

/// Mounts the images the project holds, `images`, answered to each read.
async fn serve_images(server: &MockServer, images: Json) {
    Mock::given(method("GET"))
        .and(path(compute("global/images")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": images })))
        .mount(server)
        .await;
}

/// Mounts the import of the volume `locket-forge`, the creation of the instance from the image
/// of [`DIGEST`] and the volume, and the instance's read.
async fn serve_instance(server: &MockServer) {
    Mock::given(method("POST"))
        .and(path(compute("global/images")))
        .and(body_partial_json(json!({
            "name": "locket-forge",
            "rawDisk": { "source": "https://storage.googleapis.com/acme-infra-locket-forge/disk.tar.gz" },
        })))
        .respond_with(done())
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("zones/us-central1-a/instances")))
        .and(body_partial_json(json!({
            "name": "locket-forge",
            "machineType": "zones/us-central1-a/machineTypes/c4a-standard-4",
            "disks": [
                {
                    "boot": true, "autoDelete": true,
                    "initializeParams": {
                        "diskName": "locket-forge", "diskSizeGb": "100",
                        "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
                        "sourceImage": format!("projects/acme-infra/global/images/locket-image-{DIGEST}"),
                    },
                },
                {
                    "autoDelete": true, "deviceName": "locket",
                    "initializeParams": {
                        "diskSizeGb": "4",
                        "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
                        "sourceImage": "projects/acme-infra/global/images/locket-forge",
                    },
                },
            ],
            "networkInterfaces": [{
                "network": "global/networks/locket", "nicType": "GVNIC",
                "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "natIP": "203.0.113.7",
                                    "networkTier": "PREMIUM" }],
            }],
            "tags": { "items": ["locket-forge"] },
            "shieldedInstanceConfig": { "enableSecureBoot": false },
        })))
        .respond_with(done())
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/instances/locket-forge")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(held_instance("RUNNING", "c4a-standard-4")),
        )
        .expect(1)
        .mount(server)
        .await;
}

/// Returns the body of each image import `server` received.
async fn imports(server: &MockServer) -> Vec<Json> {
    let requests = server.received_requests().await.expect("requests");
    requests
        .iter()
        .filter(|request| {
            request.method.as_str() == "POST" && request.url.path() == compute("global/images")
        })
        .map(|request| serde_json::from_slice(&request.body).expect("a body"))
        .collect()
}

// The first instance of an image imports it: its machine type's architecture is checked, its
// address read, a leftover staging cleared, the image's disk archived into a new bucket of its
// region by a resumable upload and imported as an ARM64, UEFI and gVNIC image the project keeps
// as `locket-image-<digest>`, the image the project kept before of the same architecture
// deleted and one of another kept; then the host's credential volume is staged the same way as an
// image of no architecture, the instance made from both on the network and address, and the
// staging deleted.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_instance_of_an_image_imports_it() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let none = || error(404, "not found");
    serve_unstage(&server, (none(), none(), none()), 1).await;
    let deleted = || ResponseTemplate::new(204);
    serve_unstage(&server, (done(), deleted(), deleted()), 2).await;
    serve_images(
        &server,
        json!([
            { "name": format!("locket-image-{OLDER}"), "architecture": "ARM64", "status": "READY" },
            { "name": format!("locket-image-{OTHER}"), "architecture": "X86_64", "status": "READY" },
        ]),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(compute(&format!(
            "global/images/locket-image-{OLDER}"
        ))))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve_upload(&server, 2).await;
    Mock::given(method("POST"))
        .and(path(compute("global/images")))
        .and(body_partial_json(json!({
            "name": format!("locket-image-{DIGEST}"),
            "architecture": "ARM64",
            "rawDisk": { "source": "https://storage.googleapis.com/acme-infra-locket-forge/disk.tar.gz" },
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }],
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve_instance(&server).await;

    let disks = Disks::of(DIGEST);
    let name = String::from("locket-forge");
    let created = client(&server, Some(&disks))
        .create(&Kind::Instance { name }, &instance_fields())
        .await
        .expect("created");
    assert_eq!(created.id, "us-central1-a/locket-forge");
    assert_eq!(disks.given.get(), 1);
    let volume = imports(&server)
        .await
        .into_iter()
        .find(|body| body["name"] == "locket-forge");
    let volume = volume.expect("the volume's import");
    assert!(volume.get("architecture").is_none() && volume.get("guestOsFeatures").is_none());
    let requests = server.received_requests().await.expect("requests");
    let paths: Vec<String> = requests
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert!(
        !paths.contains(&compute(&format!("global/images/locket-image-{OTHER}"))),
        "another architecture's image is kept: {paths:?}"
    );
    let creating = paths
        .iter()
        .position(|path| *path == compute("zones/us-central1-a/instances"))
        .expect("the instance's creation");
    assert!(
        paths[creating + 1..].contains(&compute("global/images/locket-forge"))
            && paths[creating + 1..]
                .contains(&String::from("/storage/v1/b/acme-infra-locket-forge")),
        "the staging is deleted after the creation: {paths:?}"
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

// An instance of an image the project keeps takes it: nothing of the image is built, uploaded or
// imported, and the host's volume alone is staged.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_instance_takes_the_kept_image() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let none = || error(404, "not found");
    serve_unstage(&server, (none(), none(), none()), 1).await;
    let deleted = || ResponseTemplate::new(204);
    serve_unstage(&server, (done(), deleted(), deleted()), 1).await;
    serve_images(
        &server,
        json!([{ "name": format!("locket-image-{DIGEST}"), "architecture": "ARM64", "status": "READY" }]),
    )
    .await;
    serve_upload(&server, 1).await;
    serve_instance(&server).await;

    let disks = Disks {
        unavailable: Some("nix on this machine builds no aarch64-linux"),
        ..Disks::of(DIGEST)
    };
    let name = String::from("locket-forge");
    client(&server, Some(&disks))
        .create(&Kind::Instance { name }, &instance_fields())
        .await
        .expect("created");
    assert_eq!(disks.given.get(), 0, "no disk of the image is built");
    let imported: Vec<Json> = imports(&server).await;
    assert_eq!(imported.len(), 1, "{imported:?}");
    assert_eq!(imported[0]["name"], "locket-forge");
}

// A read fails the instance of a host the project does not hold when this machine cannot give
// its image and the project keeps none of it, so the plan refuses it before anything is made; an
// image the project keeps, or one this machine gives, fails nothing.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_fails_an_instance_whose_image_cannot_be_given() {
    let new = Kind::Instance {
        name: String::from("locket-new"),
    };
    let held = Kind::Instance {
        name: String::from("locket-forge"),
    };
    let why = "nix on this machine builds no aarch64-linux; run `apply` on a machine that builds \
               aarch64-linux, or give this one a builder for it";
    for (digest, unavailable, fails) in [
        (OTHER, Some(why), true),
        (DIGEST, Some(why), false),
        (OTHER, None, false),
    ] {
        let server = MockServer::start().await;
        serve_lists(&server).await;
        let disks = Disks {
            unavailable,
            ..Disks::of(digest)
        };
        let listing = client(&server, Some(&disks))
            .read(&[&new, &held])
            .await
            .expect("a read");
        let failed: Vec<(String, String)> = listing
            .failed
            .iter()
            .map(|(kind, failure)| {
                let ResourceKind::GoogleCloud(kind) = kind else {
                    panic!("not Google Cloud's: {kind:?}");
                };
                (kind.to_string(), failure.to_string())
            })
            .collect();
        let refused = format!(
            "refused: cannot give the image of host `new`: project `acme-infra` keeps no \
             `locket-image-{OTHER}`, and {why}"
        );
        let expected = if fails {
            vec![(String::from("instance/locket-new"), refused)]
        } else {
            Vec::new()
        };
        assert_eq!(failed, expected, "{digest} {unavailable:?}");
    }
}

// An operation Compute ends `DONE` with an error fails its step with the error's code and
// message, under the status the request would have answered.
#[tokio::test(flavor = "multi_thread")]
async fn an_operation_that_ends_with_an_error_fails_with_it() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(compute("global/networks")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "compute#operation", "id": "1", "name": "operation-1", "status": "DONE",
            "httpErrorStatusCode": 403, "httpErrorMessage": "FORBIDDEN",
            "error": { "errors": [{
                "code": "QUOTA_EXCEEDED",
                "message": "Quota 'CPUS_ALL_REGIONS' exceeded. Limit: 12.0 globally.",
            }] },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let failed = client(&server, None)
        .create(&Kind::Network, &Fields::new())
        .await;
    assert_eq!(
        failed,
        Err(Failure::Refused(String::from(
            "403: QUOTA_EXCEEDED: Quota 'CPUS_ALL_REGIONS' exceeded. Limit: 12.0 globally."
        )))
    );
}

// The network's deletion deletes the images the project keeps for new instances, and no other.
#[tokio::test(flavor = "multi_thread")]
async fn the_networks_deletion_deletes_the_kept_images() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/locket")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve_images(
        &server,
        json!([{ "name": format!("locket-image-{DIGEST}") }, { "name": "locket-old" }]),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(compute(&format!(
            "global/images/locket-image-{DIGEST}"
        ))))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    client(&server, None)
        .delete(&Kind::Network, "locket")
        .await
        .expect("deleted");
    let requests = server.received_requests().await.expect("requests");
    assert_eq!(requests.len(), 3);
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
    let name = String::from("locket-forge");
    let refused = client(&server, Some(&Disks::of(DIGEST)))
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

// A creation that fails at the image still deletes what it staged, and fails with Cloud
// Storage's answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_creation_deletes_what_it_staged() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let none = || error(404, "not found");
    serve_unstage(&server, (none(), none(), none()), 3).await;
    serve_images(&server, json!([])).await;
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .respond_with(error(
            409,
            "Your previous request to create the named bucket succeeded",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let name = String::from("locket-forge");
    let failed = client(&server, Some(&Disks::of(DIGEST)))
        .create(&Kind::Instance { name }, &instance_fields())
        .await;
    assert_eq!(
        failed,
        Err(Failure::Refused(String::from(
            "failed to create bucket `acme-infra-locket-forge`: 409: Your previous request to \
             create the named bucket succeeded"
        )))
    );
}

// A machine type is set with the instance stopped, then it is started; a larger disk is
// resized in place.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_resized_with_its_machine_stopped() {
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/locket-forge");
    Mock::given(method("POST"))
        .and(path(compute(
            "zones/us-central1-a/disks/locket-forge/resize",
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
            name: String::from("locket-forge"),
        }),
        id: String::from("us-central1-a/locket-forge"),
        fields: Fields::new(),
    };
    let fields = Fields::from([
        (String::from(DISK), json!(200)),
        (String::from(MACHINE_TYPE), json!("c4a-standard-8")),
    ]);
    let updated = client(&server, None)
        .update(
            &Kind::Instance {
                name: String::from("locket-forge"),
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
        ["resize", "stop", "setMachineType", "start", "locket-forge"]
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
            "name": "locket", "autoCreateSubnetworks": true, "mtu": 1500,
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/networks/locket")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "locket", "autoCreateSubnetworks": true, "mtu": 1500,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("global/firewalls")))
        .and(body_partial_json(json!({
            "name": "locket-forge", "network": "global/networks/locket", "direction": "INGRESS",
            "allowed": [
                { "IPProtocol": "tcp", "ports": ["443"] },
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["locket-forge"],
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls/locket-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "locket-forge",
            "allowed": [
                { "IPProtocol": "tcp", "ports": ["443"] },
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["locket-forge"],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("zones/us-central1-a/instances/locket-gone")))
        .respond_with(error(404, "The resource 'locket-gone' was not found"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/locket")))
        .respond_with(error(
            400,
            "The network resource 'locket' is already being used",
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
        name: String::from("locket-gone"),
    };
    assert!(matches!(
        client.delete(&gone, "us-central1-a/locket-gone").await,
        Err(Failure::Absent(message)) if message.starts_with("404: ")
    ));
    assert!(matches!(
        client.delete(&Kind::Network, "locket").await,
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
