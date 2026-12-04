//! The Google Cloud kinds against Compute Engine, IAM's workload identity pools and Cloud
//! Storage's uploads served on loopback, each exchange as the APIs' references state it, and
//! Cloud Storage's buckets and IAM's service accounts held in memory behind the SDKs' stubs
//! ([`fake`](crate::google_cloud::fake)): each kind's list read into `Held`, its create, update
//! and delete as requests, the mark's filtering, and the plan of a project.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;

use crate::google_cloud::{Architecture, Port, Protocol};
use expect_test::expect;
use google_cloud_auth::credentials::anonymous;
use google_cloud_iam_admin_v1::model::ServiceAccount as Account;
use google_cloud_iam_v1::model::{Binding, Policy};
use google_cloud_storage::model::{Bucket as Stored, Object};
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::address::AddressState;
use super::firewall::FirewallState;
use super::network::NetworkState;
use super::pool::PoolState;
use super::provider::ProviderState;
use super::schedule::ScheduleState;
use super::staging::StagingState;
use super::store_bucket::BucketState;
use super::*;
use crate::engine::{
    Accounts, Context, Held, Kind, Known, Listing, Observed, Refused, observe, plan, render,
};
use crate::google_cloud::federation;
use crate::google_cloud::{Clients, Endpoints, fake};
use crate::http::Failure;
use crate::test_utils::{self, root};

/// The Google Cloud project of the tests.
const PROJECT: &str = "acme-infra";

/// The digest of the image every host boots in the tests: of [`DISK`], as the driver names it.
const DIGEST: Digest = Digest;

/// The contents of the disk every host boots in the tests.
pub(crate) const DISK: &[u8] = b"a GPT disk";

/// The digest of [`DISK`]: the first 32 hex digits of its BLAKE3 hash.
pub(crate) struct Digest;

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&blake3::hash(DISK).to_hex()[..32])
    }
}

/// The digest of an image of the same architecture the project kept before.
const OLDER: &str = "1b2c8e0fa3d4b5c6a7e8f9d0c1b2a3e4";

/// The digest of an image of another architecture the project keeps.
const OTHER: &str = "9f8e7d6c5b4a39281706f5e4d3c2b1a0";

/// The locket of the tests' cloud hosts, `dev`, of the tests' key.
pub(crate) fn dev() -> Locket {
    locket("dev")
}

/// Another locket of the tests' key in the tests' project, `ops`.
fn ops() -> Locket {
    locket("ops")
}

/// The locket `name` of the tests' key.
fn locket(name: &str) -> Locket {
    Locket {
        name: name.to_owned(),
        id: root().child(&test_utils::name(name)).id().to_z32(),
    }
}

/// The number of the tests' project.
const NUMBER: u64 = 123_456_789_012;

/// The file of the tests' project, which states its number.
fn project() -> Project {
    Project {
        number: NUMBER,
        billing_export: None,
    }
}

/// Returns the description that marks an object as `locket`'s.
fn mark(locket: &Locket) -> String {
    mark::locket(&locket.id)
}

/// Returns `path` of Compute's API in [`PROJECT`].
fn compute(path: &str) -> String {
    format!("/compute/v1/projects/{PROJECT}/{path}")
}

/// Returns an operation Compute answers done.
fn done() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({
        "kind": "compute#operation", "id": "1", "name": "operation-1", "status": "DONE",
        "progress": 100,
    }))
}

/// Returns Compute, IAM and BigQuery at `server`, with no credentials, the SDKs on the provider
/// `locket`'s main installs, and Cloud Storage and IAM's service accounts at `clients`.
pub(crate) fn endpoints(server: &MockServer, clients: Option<Clients>) -> Endpoints {
    net::tls::install();
    Endpoints {
        compute: server.uri(),
        iam: format!("{}/", server.uri()),
        bigquery: server.uri(),
        credentials: Some(anonymous::Builder::new().build()),
        clients,
    }
}

/// The client of `dev`'s objects in the project against `server`, with no credentials.
fn client(server: &MockServer) -> Client {
    client_of(server, dev())
}

/// The client of `locket`'s objects in the project against `server`, with no credentials.
fn client_of(server: &MockServer, locket: Locket) -> Client {
    let unused = Failure::Refused(String::from("no key"));
    Client::new(
        PROJECT,
        locket,
        NUMBER,
        Err(&unused),
        &endpoints(server, None),
    )
    .expect("a client")
}

/// Returns the client of `dev`'s objects against `server`, reaching Cloud Storage and IAM's
/// service accounts in `project`, its uploads going to `server`.
async fn reaching(server: &MockServer, project: &fake::Project) -> Client {
    let clients = project.clients(&server.uri()).await;
    let unused = Failure::Refused(String::from("no key"));
    Client::new(
        PROJECT,
        dev(),
        NUMBER,
        Err(&unused),
        &endpoints(server, Some(clients)),
    )
    .expect("a client")
}

/// The bucket `name` at `location`, of `labels`, with soft delete of `retention` seconds.
fn bucket(name: &str, location: &str, labels: &[(&str, &str)], retention: Option<i64>) -> Stored {
    let soft_delete = retention.map(|seconds| {
        google_cloud_storage::model::bucket::SoftDeletePolicy::new()
            .set_retention_duration(google_cloud_wkt::Duration::clamp(seconds, 0))
    });
    Stored::new()
        .set_name(format!("projects/_/buckets/{name}"))
        .set_bucket_id(name)
        .set_location(location)
        .set_labels(labels.iter().map(|(key, value)| (*key, *value)))
        .set_or_clear_soft_delete_policy(soft_delete)
}

/// The policy of a bucket, each binding a role and its members, at the etag `1`.
fn policy(bindings: &[(&str, &[&str])]) -> Policy {
    Policy::new()
        .set_etag(bytes::Bytes::from_static(b"1"))
        .set_bindings(bindings.iter().map(|(role, members)| {
            Binding::new()
                .set_role(*role)
                .set_members(members.iter().copied())
        }))
}

/// The object `name` of generation `generation`, created at `created`.
fn object(name: &str, generation: i64, created: jiff::Timestamp) -> Object {
    let created = google_cloud_wkt::Timestamp::clamp(created.as_second(), 0);
    Object::new()
        .set_name(name)
        .set_generation(generation)
        .set_create_time(created)
}

/// Holds `bucket` in `project`, with `policy` and `objects`.
fn hold(project: &fake::Project, bucket: Stored, policy: Policy, objects: Vec<Object>) {
    let name = bucket.bucket_id.clone();
    let mut held = project.held();
    held.buckets.insert(name.clone(), bucket);
    held.policies.insert(name.clone(), policy);
    held.objects.insert(name, objects);
}

/// Returns each call `project` was made that starts with `method`.
fn calls(project: &fake::Project, method: &str) -> Vec<String> {
    (project.held().calls.iter())
        .filter(|call| call.starts_with(method))
        .cloned()
        .collect()
}

/// The email of `dev`'s store hosts' service account in the project.
fn store_email() -> String {
    format!("dev-store@{PROJECT}.iam.gserviceaccount.com")
}

/// An error answer of Compute or Cloud Storage, of `status` with `message`.
fn error(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": { "code": status, "message": message, "errors": [{ "message": message }] },
    }))
}

/// The instance `dev-forge` as Compute answers it, in `status`, of `machine_type`.
fn held_instance(status: &str, machine_type: &str) -> Json {
    json!({
        "kind": "compute#instance", "id": "7", "name": "dev-forge", "description": mark(&dev()),
        "zone": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a"),
        "machineType": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a/machineTypes/{machine_type}"),
        "status": status,
        "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64", "autoDelete": true,
                    "source": disk_link("dev-forge") }],
        "tags": { "items": ["dev-forge"] },
    })
}

/// The address `name` in `us-central1` of the locket of `mark`, or of none.
fn held_address(name: &str, mark: Option<&str>) -> Json {
    json!({ "name": name, "description": mark, "address": "203.0.113.7",
            "addressType": "EXTERNAL", "networkTier": "PREMIUM",
            "region": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1") })
}

/// The firewall rule `name` of the locket of `mark`, or of none.
fn held_firewall(name: &str, mark: Option<&str>) -> Json {
    json!({ "name": name, "description": mark, "direction": "INGRESS",
            "allowed": [
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
                { "IPProtocol": "tcp", "ports": ["443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": [name] })
}

/// The instance `name` of the locket of `mark`, or of none, as [`held_instance`] answers
/// `dev-forge`.
fn held_named(name: &str, mark: Option<&str>) -> Json {
    let mut instance = held_instance("RUNNING", "c4a-standard-4");
    instance["name"] = json!(name);
    instance["description"] = json!(mark);
    instance["tags"] = json!({ "items": [name] });
    instance["disks"][0]["source"] = json!(disk_link(name));
    instance
}

/// Returns the link of the disk `name` in `us-central1-a`.
fn disk_link(name: &str) -> String {
    format!(
        "https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a/disks/{name}"
    )
}

/// The disk `name` in `us-central1-a` of the locket of `mark`, or of none, under the snapshot
/// schedules `policies` of `us-central1`, made from `snapshot` where given.
fn held_disk(name: &str, mark: Option<&str>, policies: &[&str], snapshot: Option<&str>) -> Json {
    let policies: Vec<String> = (policies.iter())
        .map(|policy| format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1/resourcePolicies/{policy}"))
        .collect();
    let snapshot = snapshot.map(|snapshot| {
        format!(
            "https://www.googleapis.com/compute/v1/projects/{PROJECT}/global/snapshots/{snapshot}"
        )
    });
    json!({ "name": name, "description": mark, "selfLink": disk_link(name),
            "users": [format!("zones/us-central1-a/instances/{name}")],
            "resourcePolicies": policies, "sourceSnapshot": snapshot })
}

/// The image `name` `dev` keeps, of `architecture`, ready.
fn held_image(name: &str, architecture: &str) -> Json {
    json!({ "name": name, "description": mark(&dev()), "architecture": architecture,
            "status": "READY" })
}

/// The image of the volume of `dev`'s host `host`, `dev-<host>`, labelled with its host, ready.
fn held_volume(host: &str) -> Json {
    json!({ "name": format!("dev-{host}"), "description": mark(&dev()),
            "labels": { "locket-host": host }, "status": "READY" })
}

/// Mounts the machine type `c4a-standard-4` of `architecture`, and the address `dev-forge`.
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
        .and(path(compute("regions/us-central1/addresses/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev-forge", "address": "203.0.113.7", "addressType": "EXTERNAL",
        })))
        .expect(1)
        .mount(server)
        .await;
}

/// Mounts what the project answers to each read of its images during a creation: each of
/// `images` answered as many times as it states, in order; the last answers every read after.
async fn serve_held(server: &MockServer, images: &[(Json, u64)]) {
    for (index, (held, times)) in images.iter().enumerate() {
        let mock = Mock::given(method("GET"))
            .and(path(compute("global/images")))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": held })));
        let mock = if index + 1 < images.len() {
            mock.up_to_n_times(*times)
        } else {
            mock
        };
        mock.expect(*times).mount(server).await;
    }
}

/// Mounts the deletion of the volume's image `dev-forge` the creation of `forge` staged,
/// expected `times`.
async fn serve_unstage(server: &MockServer, times: u64) {
    Mock::given(method("DELETE"))
        .and(path(compute("global/images/dev-forge")))
        .respond_with(done())
        .expect(times)
        .mount(server)
        .await;
}

/// Mounts the upload of `disk.tar.gz` to the bucket `acme-infra-dev-forge`, expected `times`.
async fn serve_upload(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path("/upload/storage/v1/b/acme-infra-dev-forge/o"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bucket": "acme-infra-dev-forge", "name": "disk.tar.gz", "generation": "1",
        })))
        .expect(times)
        .mount(server)
        .await;
}

/// Asserts that `project` holds no staging bucket of `forge` and made one `times`, labelled
/// `dev`'s and `forge`'s, private, of no soft delete.
fn assert_staged(project: &fake::Project, times: usize) {
    let held = project.held();
    assert!(
        held.buckets.is_empty(),
        "the staging is deleted: {:?}",
        held.buckets
    );
    let created = (held.calls.iter())
        .filter(|call| **call == "create_bucket acme-infra-dev-forge")
        .count();
    assert_eq!(created, times, "{:?}", held.calls);
}

/// Mounts the import of the volume `dev-forge`, the creation of the instance from the image of
/// [`DIGEST`] and the volume, each marked `dev`'s, and the instance's read.
async fn serve_instance(server: &MockServer) {
    let boot = json!({ "sourceImage": format!("projects/acme-infra/global/images/dev-{DIGEST}") });
    serve_instance_from(
        server,
        boot,
        held_disk("dev-forge", Some(&mark(&dev())), &[], None),
    )
    .await;
}

/// Mounts the import of the volume `dev-forge`, the creation of the instance whose boot disk is
/// initialised with `boot` beside its name, mark, size and type, and the volume, each marked
/// `dev`'s, and the reads of the instance and of its boot disk, answered `disk`.
async fn serve_instance_from(server: &MockServer, boot: Json, disk: Json) {
    let ours = mark(&dev());
    let mut initialize = json!({
        "diskName": "dev-forge", "description": ours, "diskSizeGb": "100",
        "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
    });
    for (field, value) in boot.as_object().expect("an object") {
        initialize[field] = value.clone();
    }
    Mock::given(method("POST"))
        .and(path(compute("global/images")))
        .and(body_partial_json(json!({
            "name": "dev-forge",
            "description": ours,
            "rawDisk": { "source": "https://storage.googleapis.com/acme-infra-dev-forge/disk.tar.gz" },
        })))
        .respond_with(done())
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("zones/us-central1-a/instances")))
        .and(body_partial_json(json!({
            "name": "dev-forge",
            "description": ours,
            "machineType": "zones/us-central1-a/machineTypes/c4a-standard-4",
            "disks": [
                { "boot": true, "autoDelete": true, "initializeParams": initialize },
                {
                    "autoDelete": true, "deviceName": "locket",
                    "initializeParams": {
                        "diskName": "dev-forge-volume", "description": ours, "diskSizeGb": "4",
                        "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
                        "sourceImage": "projects/acme-infra/global/images/dev-forge",
                    },
                },
            ],
            "networkInterfaces": [{
                "network": "global/networks/dev", "nicType": "GVNIC",
                "accessConfigs": [{ "type": "ONE_TO_ONE_NAT", "natIP": "203.0.113.7",
                                    "networkTier": "PREMIUM" }],
            }],
            "tags": { "items": ["dev-forge"] },
            "shieldedInstanceConfig": { "enableSecureBoot": false },
        })))
        .respond_with(done())
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/instances/dev-forge")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(held_instance("RUNNING", "c4a-standard-4")),
        )
        .expect(1)
        .mount(server)
        .await;
    serve(
        server,
        &compute("zones/us-central1-a/disks/dev-forge"),
        disk,
    )
    .await;
}

/// Mounts the boot disk `dev-forge` under the snapshot schedules `policies`, expected once.
async fn serve_disk(server: &MockServer, policies: &[&str]) {
    let disk = held_disk("dev-forge", Some(&mark(&dev())), policies, None);
    serve(
        server,
        &compute("zones/us-central1-a/disks/dev-forge"),
        disk,
    )
    .await;
}

/// Mounts the answer `body` to a GET of `at`, expected once.
async fn serve(server: &MockServer, at: &str, body: Json) {
    Mock::given(method("GET"))
        .and(path(at))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .expect(1)
        .mount(server)
        .await;
}

/// Mounts the done operation of a request of `verb` to `at`, expected once.
async fn operation(server: &MockServer, verb: &str, at: &str, body: Json) {
    Mock::given(method(verb))
        .and(path(at))
        .and(body_partial_json(body))
        .respond_with(done())
        .expect(1)
        .mount(server)
        .await;
}

/// Returns the path of each request `server` received, with its method.
async fn requests(server: &MockServer) -> Vec<String> {
    server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect()
}

fn listed<K: Kind>(listing: &Listing<K>) -> String
where
    K::Key: fmt::Debug,
    K::State: fmt::Debug,
{
    format!("{listing:#?}")
}

fn network(name: &str, mark: Option<&str>) -> Json {
    json!({ "name": name, "description": mark, "autoCreateSubnetworks": true, "mtu": 1500 })
}

// The network lists as held by its mark: the locket's by its name, one of no mark as unmarked,
// one of a locket of the chain left; it is created as declared and marked, and deleted with the
// images the locket keeps, which the network of no mark does not delete.
#[tokio::test(flavor = "multi_thread")]
async fn the_network_is_listed_created_and_deleted() {
    let server = MockServer::start().await;
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    serve(
        &server,
        &compute("global/networks"),
        json!({ "items": [
            { "name": "default", "autoCreateSubnetworks": true },
            network("dev", Some(&ours)),
            network("ops", Some(&theirs)),
        ] }),
    )
    .await;
    let c = client(&server);
    let listing = Network::list(&c, &[]).await.expect("a list");
    expect![[r#"
        Listing {
            held: [
                Held {
                    key: Unmarked {
                        location: None,
                        name: "default",
                    },
                    id: "default",
                    state: NetworkState {
                        auto_create_subnetworks: true,
                        mtu: 1460,
                    },
                },
                Held {
                    key: Marked(
                        "dev",
                    ),
                    id: "dev",
                    state: NetworkState {
                        auto_create_subnetworks: true,
                        mtu: 1500,
                    },
                },
            ],
            notes: [],
            failed: [],
        }"#]]
    .assert_eq(&listed(&listing));

    let desired = NetworkState {
        auto_create_subnetworks: true,
        mtu: 1500,
    };
    operation(
        &server,
        "POST",
        &compute("global/networks"),
        json!({ "name": "dev", "description": ours, "autoCreateSubnetworks": true, "mtu": 1500 }),
    )
    .await;
    serve(
        &server,
        &compute("global/networks/dev"),
        network("dev", Some(&ours)),
    )
    .await;
    let created = Network::create(&c, &Key::Marked(String::from("dev")), &desired)
        .await
        .expect("created");
    assert_eq!(created.id, "dev");
    assert_eq!(created.state, desired);

    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/dev")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/default")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve(
        &server,
        &compute("global/images"),
        json!({ "items": [
            { "name": "dev-kept", "description": ours },
            held_volume("old"),
            { "name": format!("ops-{DIGEST}"), "description": theirs },
            { "name": "locket-old" },
        ] }),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/images/dev-kept")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    for held in &listing.held {
        Network::delete(&c, held).await.expect("deleted");
    }
    let deleted: Vec<String> = (requests(&server).await.into_iter())
        .filter(|request| request.starts_with("DELETE"))
        .collect();
    assert_eq!(deleted.len(), 3, "{deleted:?}");
}

// An address lists by its region and host, with its IP address; created in its host's region
// and reserved premium and external; a replacement of its tier is a new address; deleted from
// its region. An unmarked address, and one of the chain's, are not the host's.
#[tokio::test(flavor = "multi_thread")]
async fn an_address_is_listed_created_and_deleted() {
    let server = MockServer::start().await;
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    serve(
        &server,
        &compute("aggregated/addresses"),
        json!({ "items": {
            "regions/us-central1": { "addresses": [
                held_address("dev-forge", Some(&ours)),
                held_address("ops-forge", Some(&theirs)),
                held_address("locket-forge", None),
                { "name": "dataproc", "labels": { "goog-dataproc": "1" } },
            ] },
            "regions/europe-west4": { "warning": { "code": "NO_RESULTS_ON_PAGE" } },
        } }),
    )
    .await;
    let c = client(&server);
    let listing = Address::list(&c, &[]).await.expect("a list");
    expect![[r#"
        Listing {
            held: [
                Held {
                    key: Marked(
                        "us-central1/forge",
                    ),
                    id: "us-central1/dev-forge",
                    state: AddressState {
                        address_type: "EXTERNAL",
                        network_tier: "PREMIUM",
                        address: Some(
                            "203.0.113.7",
                        ),
                    },
                },
                Held {
                    key: Unmarked {
                        location: Some(
                            "us-central1",
                        ),
                        name: "locket-forge",
                    },
                    id: "us-central1/locket-forge",
                    state: AddressState {
                        address_type: "EXTERNAL",
                        network_tier: "PREMIUM",
                        address: Some(
                            "203.0.113.7",
                        ),
                    },
                },
            ],
            notes: [
                "`dataproc` is made by Google",
            ],
            failed: [],
        }"#]]
    .assert_eq(&listed(&listing));

    let key = Key::Marked(String::from("us-central1/forge"));
    let desired = AddressState {
        address_type: String::from("EXTERNAL"),
        network_tier: String::from("PREMIUM"),
        address: None,
    };
    assert!(Address::replaces(
        &desired,
        &AddressState {
            network_tier: String::from("STANDARD"),
            ..desired.clone()
        }
    ));
    operation(
        &server,
        "POST",
        &compute("regions/us-central1/addresses"),
        json!({ "name": "dev-forge", "description": ours, "addressType": "EXTERNAL",
                "networkTier": "PREMIUM" }),
    )
    .await;
    serve(
        &server,
        &compute("regions/us-central1/addresses/dev-forge"),
        held_address("dev-forge", Some(&ours)),
    )
    .await;
    let created = Address::create(&c, &key, &desired).await.expect("created");
    assert_eq!(created.id, "us-central1/dev-forge");
    assert_eq!(created.state.address.as_deref(), Some("203.0.113.7"));

    Mock::given(method("DELETE"))
        .and(path(compute("regions/us-central1/addresses/dev-forge")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Address::delete(&c, &created).await.expect("deleted");
}

// A firewall rule lists with its ports sorted as `<protocol>:<ports>`; one of a GKE cluster is
// a note; it is created on the locket's network with its ports grouped by protocol, patched
// with the declared state, and deleted by name.
#[tokio::test(flavor = "multi_thread")]
async fn a_firewall_rule_is_listed_created_updated_and_deleted() {
    let server = MockServer::start().await;
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    serve(
        &server,
        &compute("global/firewalls"),
        json!({ "items": [
            held_firewall("dev-forge", Some(&ours)),
            held_firewall("ops-forge", Some(&theirs)),
            held_firewall("locket-forge", None),
            { "name": "gke-web-all", "allowed": [{ "IPProtocol": "tcp" }] },
        ] }),
    )
    .await;
    let c = client(&server);
    let listing = Firewall::list(&c, &[]).await.expect("a list");
    expect![[r#"
        Listing {
            held: [
                Held {
                    key: Marked(
                        "forge",
                    ),
                    id: "dev-forge",
                    state: FirewallState {
                        allowed: [
                            "tcp:443",
                            "udp:23566",
                            "udp:443",
                        ],
                        source_ranges: [
                            "0.0.0.0/0",
                        ],
                        target_tags: [
                            "dev-forge",
                        ],
                    },
                },
                Held {
                    key: Unmarked {
                        location: None,
                        name: "locket-forge",
                    },
                    id: "locket-forge",
                    state: FirewallState {
                        allowed: [
                            "tcp:443",
                            "udp:23566",
                            "udp:443",
                        ],
                        source_ranges: [
                            "0.0.0.0/0",
                        ],
                        target_tags: [
                            "locket-forge",
                        ],
                    },
                },
            ],
            notes: [
                "`gke-web-all` is made by Google",
            ],
            failed: [],
        }"#]]
    .assert_eq(&listed(&listing));

    let key = Key::Marked(String::from("forge"));
    let desired = FirewallState {
        allowed: vec![
            String::from("tcp:443"),
            String::from("udp:23566"),
            String::from("udp:443"),
        ],
        source_ranges: vec![String::from("0.0.0.0/0")],
        target_tags: vec![String::from("dev-forge")],
    };
    let allowed = json!([
        { "IPProtocol": "tcp", "ports": ["443"] },
        { "IPProtocol": "udp", "ports": ["23566", "443"] },
    ]);
    operation(
        &server,
        "POST",
        &compute("global/firewalls"),
        json!({ "name": "dev-forge", "description": ours, "network": "global/networks/dev",
                "direction": "INGRESS", "allowed": allowed,
                "sourceRanges": ["0.0.0.0/0"], "targetTags": ["dev-forge"] }),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev-forge", "description": ours, "allowed": allowed,
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["dev-forge"],
        })))
        .expect(2)
        .mount(&server)
        .await;
    let created = Firewall::create(&c, &key, &desired).await.expect("created");
    assert_eq!(created.id, "dev-forge");
    assert_eq!(created.state, desired);

    let narrower = FirewallState {
        allowed: vec![String::from("tcp:443")],
        ..desired.clone()
    };
    operation(
        &server,
        "PATCH",
        &compute("global/firewalls/dev-forge"),
        json!({ "allowed": [{ "IPProtocol": "tcp", "ports": ["443"] }] }),
    )
    .await;
    let held = Held {
        state: narrower,
        ..created.clone()
    };
    Firewall::update(&c, &held, &desired)
        .await
        .expect("updated");

    Mock::given(method("DELETE"))
        .and(path(compute("global/firewalls/dev-forge")))
        .respond_with(error(404, "The resource 'dev-forge' was not found"))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        Firewall::delete(&c, &created).await,
        Err(Failure::Absent(_))
    ));
}

fn instance_state(machine_type: &str, disk_gb: u64) -> InstanceState {
    InstanceState {
        zone: String::from("us-central1-a"),
        machine_type: machine_type.to_owned(),
        disk_gb,
        architecture: Some(Architecture::Arm64),
        status: String::from("RUNNING"),
        service_account: None,
        resource_policies: Vec::new(),
        source_snapshot: None,
    }
}

// An instance lists with its zone, machine type, boot disk, architecture, status and account,
// a starting one as running, and the snapshot schedules its boot disk is under and the snapshot
// it was made from; an instance group's is a note; a zone, an architecture, a smaller disk or
// another source snapshot needs a new instance, a larger disk only grows it, and a schedule is
// set in place.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_listed_and_replaced_as_compute_allows() {
    let server = MockServer::start().await;
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    serve(
        &server,
        &compute("aggregated/disks"),
        json!({ "items": { "zones/us-central1-a": { "disks": [
            held_disk("dev-forge", Some(&ours), &["dev-forge"], Some("dev-forge-0901")),
            held_disk("dev-gone", Some(&ours), &[], None),
        ] } } }),
    )
    .await;
    let mut starting = held_named("dev-gone", Some(&ours));
    starting["status"] = json!("PROVISIONING");
    serve(
        &server,
        &compute("aggregated/instances"),
        json!({ "items": { "zones/us-central1-a": { "instances": [
            held_named("dev-forge", Some(&ours)),
            starting,
            held_named("ops-forge", Some(&theirs)),
            held_named("dev-ops-forge", Some(&theirs)),
            held_named("locket-build", None),
            { "name": "pool-a1b2", "status": "RUNNING",
              "metadata": { "items": [{ "key": "created-by", "value": "pool" }] } },
        ] } } }),
    )
    .await;
    let c = client(&server);
    let listing = Instance::list(&c, &[]).await.expect("a list");
    expect![[r#"
        Listing {
            held: [
                Held {
                    key: Marked(
                        "forge",
                    ),
                    id: "us-central1-a/dev-forge",
                    state: InstanceState {
                        zone: "us-central1-a",
                        machine_type: "c4a-standard-4",
                        disk_gb: 100,
                        architecture: Some(
                            Arm64,
                        ),
                        status: "RUNNING",
                        service_account: None,
                        resource_policies: [
                            "dev-forge",
                        ],
                        source_snapshot: Some(
                            "dev-forge-0901",
                        ),
                    },
                },
                Held {
                    key: Marked(
                        "gone",
                    ),
                    id: "us-central1-a/dev-gone",
                    state: InstanceState {
                        zone: "us-central1-a",
                        machine_type: "c4a-standard-4",
                        disk_gb: 100,
                        architecture: Some(
                            Arm64,
                        ),
                        status: "RUNNING",
                        service_account: None,
                        resource_policies: [],
                        source_snapshot: None,
                    },
                },
                Held {
                    key: Unmarked {
                        location: Some(
                            "us-central1-a",
                        ),
                        name: "locket-build",
                    },
                    id: "us-central1-a/locket-build",
                    state: InstanceState {
                        zone: "us-central1-a",
                        machine_type: "c4a-standard-4",
                        disk_gb: 100,
                        architecture: Some(
                            Arm64,
                        ),
                        status: "RUNNING",
                        service_account: None,
                        resource_policies: [],
                        source_snapshot: None,
                    },
                },
            ],
            notes: [
                "`pool-a1b2` is made by Google",
            ],
            failed: [],
        }"#]]
    .assert_eq(&listed(&listing));

    let held = instance_state("c4a-standard-4", 100);
    let other = |change: fn(&mut InstanceState)| {
        let mut state = held.clone();
        change(&mut state);
        Instance::replaces(&held, &state)
    };
    assert!(other(|state| state.zone = String::from("us-central1-b")));
    assert!(other(
        |state| state.architecture = Some(Architecture::X86_64)
    ));
    assert!(other(|state| state.disk_gb = 64));
    assert!(!other(|state| state.disk_gb = 200));
    assert!(!other(
        |state| state.machine_type = String::from("c4a-standard-8")
    ));
    assert!(!other(|state| state.status = String::from("TERMINATED")));
    assert!(other(
        |state| state.source_snapshot = Some(String::from("dev-forge-0901"))
    ));
    assert!(!other(
        |state| state.resource_policies = vec![String::from("dev-forge")]
    ));

    let host = Key::Marked(String::from("forge"));
    let effect = |change: fn(&mut InstanceState)| {
        let mut state = held.clone();
        change(&mut state);
        Instance::effect(&host, &held, Some(&state))
    };
    assert_eq!(
        Instance::effect(&host, &held, None),
        Some("deletes its disks")
    );
    assert_eq!(
        effect(|state| state.zone = String::from("us-central1-b")),
        Some("deletes its disks; the driver makes it again")
    );
    assert_eq!(
        effect(|state| state.service_account = Some(store_email())),
        Some("stops and starts the instance")
    );
    assert_eq!(
        effect(|state| state.disk_gb = 200),
        Some("grows its pool at the next boot")
    );
    assert_eq!(
        effect(|state| state.resource_policies = vec![String::from("dev-forge")]),
        Some("sets its disk's snapshot schedule in place")
    );
    assert_eq!(
        effect(|state| state.status = String::from("TERMINATED")),
        None
    );
}

/// The machine of a new `forge`: aarch64 in `us-central1-a`, a C4A machine with a 100 GiB disk.
const NEW: &str = r#"
project = "acme-infra"
zone = "us-central1-a"
machine-type = "c4a-standard-4"
disk = "100GiB"
"#;

/// What the locket `dev` requires of its one host `forge`, whose machine is `machine`.
fn new_forge(machine: &str) -> ::provider::Required {
    let root = root();
    let mut required = test_utils::required(&root, "dev", None, &[]);
    let machine = test_utils::table("google-cloud", machine);
    let nothing = ::provider::Requirements::default();
    test_utils::host(
        &root,
        &mut required,
        "forge",
        "aarch64-linux",
        Some(machine),
        nothing,
    );
    required
}

/// Makes the machine of `forge` of `required` through the driver against `server`, reaching
/// Cloud Storage and IAM's service accounts in `storage`, from an image of [`DISK`] and with its
/// credential.
async fn create(
    server: &MockServer,
    storage: &fake::Project,
    required: &::provider::Required,
) -> ::provider::Result<::provider::Machine> {
    use ::provider::Driver as _;
    let clients = storage.clients(&server.uri()).await;
    let projects = BTreeMap::from([(PROJECT.to_owned(), project())]);
    let unused = Err(Failure::Refused(String::from("no key")));
    let endpoints = endpoints(server, Some(clients));
    let compute =
        crate::Compute::new(&required.locket, projects, unused, endpoints).expect("the driver");
    let mut disk = tempfile::NamedTempFile::new().expect("a disk");
    disk.write_all(DISK).expect("its bytes");
    let image = ::provider::Image {
        path: disk.path().to_owned(),
        system: "aarch64-linux".parse().expect("a platform"),
    };
    let names = identity::Names {
        locket: test_utils::name("dev"),
        host: test_utils::name("forge"),
    };
    let credential = identity::Credential::new(&root(), names, None);
    let host = &required.hosts[&test_utils::name("forge")];
    compute.create(host, &image, &credential).await
}

/// Returns the failure the driver's error carries.
fn failure(error: &::provider::Error) -> Option<&Failure> {
    let (::provider::Error::Refused { source, .. } | ::provider::Error::Unavailable { source, .. }) =
        error
    else {
        return None;
    };
    source.downcast_ref::<Failure>()
}

/// The driver of `dev`'s machines against `server`, reaching Cloud Storage and IAM's service
/// accounts in `storage`.
async fn driver(
    server: &MockServer,
    storage: &fake::Project,
    required: &::provider::Required,
) -> crate::Compute {
    let clients = storage.clients(&server.uri()).await;
    let projects = BTreeMap::from([(PROJECT.to_owned(), project())]);
    let unused = Err(Failure::Refused(String::from("no key")));
    crate::Compute::new(
        &required.locket,
        projects,
        unused,
        endpoints(server, Some(clients)),
    )
    .expect("the driver")
}

// The driver observes a host's instance with what differs from its table, and none where the
// project holds none.
#[tokio::test(flavor = "multi_thread")]
async fn the_driver_observes_an_instance_against_its_table() {
    use ::provider::Driver as _;
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/dev-forge");
    serve(
        &server,
        &instance,
        held_instance("RUNNING", "c4a-standard-2"),
    )
    .await;
    serve_disk(&server, &[]).await;
    let required = new_forge(NEW);
    let made = driver(&server, &fake::Project::default(), &required).await;
    let forge = &required.hosts[&test_utils::name("forge")];
    let observed = made
        .observe(forge)
        .await
        .expect("observed")
        .expect("an instance");
    expect![[r#"
        Machine {
            id: "us-central1-a/dev-forge",
            differences: [
                "machineType: c4a-standard-2 -> c4a-standard-4",
            ],
        }
    "#]]
    .assert_debug_eq(&observed);

    let absent = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(instance.as_str()))
        .respond_with(error(404, "The resource 'dev-forge' was not found"))
        .mount(&absent)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/disks/dev-forge")))
        .respond_with(error(404, "The resource 'dev-forge' was not found"))
        .mount(&absent)
        .await;
    let made = driver(&absent, &fake::Project::default(), &required).await;
    assert!(made.observe(forge).await.expect("observed").is_none());
}

// The driver makes an instance of an image the project keeps by staging the host's volume alone
// and creating the instance on the locket's network and the host's address; it observes the
// instance as its table states it.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_created_from_the_kept_image() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let kept = held_image(&format!("dev-{DIGEST}"), "ARM64");
    serve_held(
        &server,
        &[(json!([kept]), 2), (json!([kept, held_volume("forge")]), 1)],
    )
    .await;
    serve_unstage(&server, 1).await;
    serve_upload(&server, 1).await;
    serve_instance(&server).await;
    let project = fake::Project::default();
    let created = create(&server, &project, &new_forge(NEW))
        .await
        .expect("created");
    assert_eq!(created.id, "us-central1-a/dev-forge");
    assert!(created.differences.is_empty(), "{:?}", created.differences);
    assert_staged(&project, 1);
}

// A machine type is set with the instance stopped, then it is started; a larger disk is resized
// in place first, and its snapshot schedules detached and attached; a held instance not running
// is started; a deletion of one Compute does not hold is absent.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_updated_with_its_machine_stopped_and_deleted() {
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/dev-forge");
    operation(
        &server,
        "POST",
        &compute("zones/us-central1-a/disks/dev-forge/resize"),
        json!({ "sizeGb": "200" }),
    )
    .await;
    let policy = |name: &str| format!("regions/us-central1/resourcePolicies/{name}");
    operation(
        &server,
        "POST",
        &compute("zones/us-central1-a/disks/dev-forge/removeResourcePolicies"),
        json!({ "resourcePolicies": [policy("dev-old")] }),
    )
    .await;
    operation(
        &server,
        "POST",
        &compute("zones/us-central1-a/disks/dev-forge/addResourcePolicies"),
        json!({ "resourcePolicies": [policy("dev-forge")] }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("{instance}/stop")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    operation(
        &server,
        "POST",
        &format!("{instance}/setMachineType"),
        json!({ "machineType": "zones/us-central1-a/machineTypes/c4a-standard-8" }),
    )
    .await;
    Mock::given(method("POST"))
        .and(path(format!("{instance}/start")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve(
        &server,
        &instance,
        held_instance("RUNNING", "c4a-standard-8"),
    )
    .await;
    serve_disk(&server, &["dev-forge"]).await;
    let c = client(&server);
    let held = Held::<Instance> {
        key: Key::Marked(String::from("forge")),
        id: String::from("us-central1-a/dev-forge"),
        state: InstanceState {
            resource_policies: vec![String::from("dev-old")],
            ..instance_state("c4a-standard-4", 100)
        },
    };
    let desired = InstanceState {
        machine_type: String::from("c4a-standard-8"),
        disk_gb: 200,
        resource_policies: vec![String::from("dev-forge")],
        ..held.state.clone()
    };
    let updated = Instance::update(&c, &held, &desired)
        .await
        .expect("updated");
    assert_eq!(updated.state.machine_type, "c4a-standard-8");
    assert_eq!(updated.state.resource_policies, ["dev-forge"]);
    let order: Vec<String> = requests(&server)
        .await
        .iter()
        .map(|request| request.rsplit('/').next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        order,
        [
            "resize",
            "removeResourcePolicies",
            "addResourcePolicies",
            "stop",
            "setMachineType",
            "start",
            "dev-forge",
            "dev-forge"
        ]
    );

    Mock::given(method("DELETE"))
        .and(path(instance.as_str()))
        .respond_with(error(404, "The resource 'dev-forge' was not found"))
        .expect(1)
        .mount(&server)
        .await;
    assert!(matches!(
        Instance::delete(&c, &held).await,
        Err(Failure::Absent(_))
    ));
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

// The first instance of an image imports it, named by the digest of its disk: its machine type's architecture is checked, its
// address read, no leftover staging found, the image's disk archived into a new private bucket
// of its region, labelled the locket's and the host's, uploaded and imported as an ARM64, UEFI and gVNIC
// image the locket keeps as `dev-<digest>`, the image it kept before of the same architecture
// deleted and one of another kept; then the host's credential volume is staged the same way as
// an image of no architecture, the instance made from both on the locket's network and the
// address, each marked the locket's, and the staging deleted.
#[tokio::test(flavor = "multi_thread")]
async fn the_first_instance_of_an_image_imports_it() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let older = held_image(&format!("dev-{OLDER}"), "ARM64");
    let other = held_image(&format!("dev-{OTHER}"), "X86_64");
    let volume = held_volume("forge");
    serve_held(
        &server,
        &[
            (json!([older, other]), 3),
            (json!([older, other, volume]), 1),
        ],
    )
    .await;
    serve_unstage(&server, 1).await;
    Mock::given(method("DELETE"))
        .and(path(compute(&format!("global/images/dev-{OLDER}"))))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve_upload(&server, 2).await;
    Mock::given(method("POST"))
        .and(path(compute("global/images")))
        .and(body_partial_json(json!({
            "name": format!("dev-{DIGEST}"),
            "description": mark(&dev()),
            "architecture": "ARM64",
            "rawDisk": { "source": "https://storage.googleapis.com/acme-infra-dev-forge/disk.tar.gz" },
            "guestOsFeatures": [{ "type": "UEFI_COMPATIBLE" }, { "type": "GVNIC" }],
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    serve_instance(&server).await;

    let project = fake::Project::default();
    let created = create(&server, &project, &new_forge(NEW))
        .await
        .expect("created");
    assert_eq!(created.id, "us-central1-a/dev-forge");
    assert_staged(&project, 2);
    let volume = imports(&server)
        .await
        .into_iter()
        .find(|body| body["name"] == "dev-forge")
        .expect("the volume's import");
    assert!(volume.get("architecture").is_none() && volume.get("guestOsFeatures").is_none());
    assert_eq!(volume["labels"], json!({ "locket-host": "forge" }));
    let paths: Vec<String> = requests(&server).await;
    assert!(
        !paths.contains(&format!(
            "DELETE {}",
            compute(&format!("global/images/dev-{OTHER}"))
        )),
        "another architecture's image is kept: {paths:?}"
    );
    let creating = paths
        .iter()
        .position(|request| {
            *request == format!("POST {}", compute("zones/us-central1-a/instances"))
        })
        .expect("the instance's creation");
    assert!(
        paths[creating + 1..].contains(&format!("DELETE {}", compute("global/images/dev-forge"))),
        "the staging is deleted after the creation: {paths:?}"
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
    let refused = create(&server, &fake::Project::default(), &new_forge(NEW))
        .await
        .expect_err("refused");
    assert!(
        matches!(refused, ::provider::Error::Refused { .. }),
        "{refused:?}"
    );
    assert_eq!(
        failure(&refused),
        Some(&Failure::Refused(String::from(
            "machine type `c4a-standard-4` is X86_64, not ARM64 of host `forge`"
        )))
    );
    assert_eq!(requests(&server).await.len(), 1);
}

// A creation that fails at the image still deletes what it staged, of which the project holds
// none, and fails with Cloud Storage's answer.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_creation_deletes_what_it_staged() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    serve_held(&server, &[(json!([]), 4)]).await;
    let project = fake::Project::default();
    project.held().refused = Some(
        google_cloud_gax::error::rpc::Status::default()
            .set_code(google_cloud_gax::error::rpc::Code::AlreadyExists)
            .set_message("Your previous request to create the named bucket succeeded"),
    );
    let failed = create(&server, &project, &new_forge(NEW))
        .await
        .expect_err("failed");
    assert!(
        matches!(failure(&failed), Some(Failure::Refused(_))),
        "{failed:?}"
    );
    assert_staged(&project, 1);
}

// A host that becomes a store host has its service account set with its instance stopped, then
// started.
#[tokio::test(flavor = "multi_thread")]
async fn a_service_account_is_set_with_the_instance_stopped() {
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/dev-forge");
    for (call, body) in [
        ("stop", json!({})),
        (
            "setServiceAccount",
            json!({ "email": store_email(),
                    "scopes": ["https://www.googleapis.com/auth/devstorage.read_write"] }),
        ),
        ("start", json!({})),
    ] {
        operation(&server, "POST", &format!("{instance}/{call}"), body).await;
    }
    serve(
        &server,
        &instance,
        held_instance("RUNNING", "c4a-standard-4"),
    )
    .await;
    serve_disk(&server, &[]).await;
    let held = Held::<Instance> {
        key: Key::Marked(String::from("forge")),
        id: String::from("us-central1-a/dev-forge"),
        state: instance_state("c4a-standard-4", 100),
    };
    let desired = InstanceState {
        service_account: Some(store_email()),
        ..held.state.clone()
    };
    Instance::update(&client(&server), &held, &desired)
        .await
        .expect("updated");
    let order: Vec<String> = requests(&server)
        .await
        .iter()
        .map(|request| request.rsplit('/').next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        order,
        [
            "stop",
            "setServiceAccount",
            "start",
            "dev-forge",
            "dev-forge"
        ]
    );
}

// An operation Compute ends `DONE` with an error fails its change with the error's code and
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
    let desired = NetworkState {
        auto_create_subnetworks: true,
        mtu: 1500,
    };
    let failed = Network::create(
        &client(&server),
        &Key::Marked(String::from("dev")),
        &desired,
    )
    .await;
    assert_eq!(
        failed.map(|held| held.id),
        Err(Failure::Refused(String::from(
            "403: QUOTA_EXCEEDED: Quota 'CPUS_ALL_REGIONS' exceeded. Limit: 12.0 globally."
        )))
    );
}

/// Mounts the lists of the project ([`serve_project`]) and its pools ([`serve_pools`]).
async fn serve_lists(server: &MockServer) {
    serve_project(server).await;
    serve_pools(server).await;
}

/// Returns the project's Cloud Storage and IAM's service accounts: buckets, `dev`'s in
/// `EUROPE-WEST4` with soft delete of 7 days, its role's member the store hosts' service account,
/// `ops`'s, one of no mark, `forge`'s bucket `backup`, with a snapshot written an hour ago, and
/// the staging of `old`; and service accounts, `ops`'s and the project's own.
fn holding() -> fake::Project {
    let project = fake::Project::default();
    let (cluster, host) = (("locket-cluster", dev().id), "locket-host");
    let member = format!("serviceAccount:{}", store_email());
    let role = |members: &[&str]| policy(&[("roles/storage.objectUser", members)]);
    let labelled = [(cluster.0, cluster.1.as_str())];
    let dev_bucket = bucket("acme-infra-dev", "EUROPE-WEST4", &labelled, Some(604_800));
    hold(&project, dev_bucket, role(&[&member]), Vec::new());
    let old = bucket(
        "acme-infra-dev-old",
        "US-CENTRAL1",
        &[labelled[0], (host, "old")],
        None,
    );
    hold(&project, old, policy(&[]), Vec::new());
    let theirs = ops().id;
    let theirs = bucket(
        "acme-infra-ops",
        "US-CENTRAL1",
        &[(cluster.0, &theirs)],
        None,
    );
    hold(&project, theirs, policy(&[]), Vec::new());
    let mail = bucket("acme-infra-locket-mail", "US-CENTRAL1", &[], None);
    hold(&project, mail, policy(&[]), Vec::new());
    hold(
        &project,
        backup("forge"),
        role(&["principal://p/subject/forge-backup"]),
        vec![object(
            "snapshots/1",
            1,
            jiff::Timestamp::now() - jiff::SignedDuration::from_hours(1),
        )],
    );
    project.held().accounts = vec![
        Account::new()
            .set_email(format!("ops-store@{PROJECT}.iam.gserviceaccount.com"))
            .set_description(mark(&ops())),
        Account::new().set_email(format!("deploy@{PROJECT}.iam.gserviceaccount.com")),
    ];
    project
}

/// The bucket `backup` of `host`, `dev`'s, in `US-CENTRAL1` with soft delete of 90 days.
fn backup(host: &str) -> Stored {
    let cluster = dev().id;
    bucket(
        &format!("acme-infra-dev-{host}-backup"),
        "US-CENTRAL1",
        &[
            ("locket-cluster", &cluster),
            ("locket-host", host),
            ("locket-bucket", "backup"),
        ],
        Some(7_776_000),
    )
}

/// Mounts the lists of the project but its pools, Cloud Storage and IAM's service accounts
/// ([`holding`]), which holds the objects of two lockets, `dev` and `ops`, of one chain, and of
/// none: networks, of which `legacy` is custom-mode with a subnet; `dev`'s host `forge`'s
/// address, firewall rule and instance, of the machine type `c4a-standard-2`; disks, one used
/// and one not; images, `dev`'s kept image and what an interrupted creation of its host `old`
/// staged; snapshot schedules, `dev`'s of `forge`, of `gone`, which holds a snapshot, and of
/// `old`, which holds none, `ops`'s, and one of no mark; and what Google made for itself.
async fn serve_project(server: &MockServer) {
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    let (ours, theirs) = (Some(ours.as_str()), Some(theirs.as_str()));
    let mut instance = held_named("dev-forge", ours);
    instance["machineType"] = json!("zones/us-central1-a/machineTypes/c4a-standard-2");
    let lists = [
        (
            compute("global/networks"),
            json!({ "items": [
                { "name": "default", "autoCreateSubnetworks": true },
                { "name": "legacy", "autoCreateSubnetworks": false, "subnetworks": [
                    format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1/subnetworks/legacy-a"),
                ] },
                network("dev", ours),
                network("ops", theirs),
            ] }),
        ),
        (
            compute("aggregated/addresses"),
            json!({ "items": { "regions/us-central1": { "addresses": [
                held_address("dev-forge", ours),
                held_address("ops-forge", theirs),
                held_address("locket-forge", None),
            ] } } }),
        ),
        (
            compute("global/firewalls"),
            json!({ "items": [
                held_firewall("dev-forge", ours),
                { "name": "gke-web-all", "allowed": [{ "IPProtocol": "tcp" }] },
            ] }),
        ),
        (
            compute("aggregated/instances"),
            json!({ "items": { "zones/us-central1-a": { "instances": [
                instance,
                held_named("ops-forge", theirs),
                held_named("locket-build", None),
                { "name": "pool-a1b2", "status": "RUNNING",
                  "metadata": { "items": [{ "key": "created-by", "value": "pool" }] } },
            ] } } }),
        ),
        (
            compute("aggregated/disks"),
            json!({ "items": { "zones/us-central1-a": { "disks": [
                held_disk("dev-forge", ours, &[], None),
                { "name": "old-data" },
                { "name": "ops-data", "description": theirs },
            ] } } }),
        ),
        (
            compute("global/images"),
            json!({ "items": [
                held_volume("old"),
                held_image(&format!("dev-{DIGEST}"), "ARM64"),
                { "name": format!("ops-{DIGEST}"), "description": theirs },
                { "name": "debian-custom" },
                { "name": "dataproc-image", "labels": { "goog-dataproc-version": "2" } },
            ] }),
        ),
        (
            compute("aggregated/resourcePolicies"),
            json!({ "items": { "regions/us-central1": { "resourcePolicies": [
                schedule("dev-forge", ours),
                schedule("dev-gone", ours),
                schedule("dev-old", ours),
                schedule("ops-forge", theirs),
                schedule("nightly", None),
                { "name": "spread", "region": "us-central1",
                  "groupPlacementPolicy": { "availabilityDomainCount": 2 } },
            ] } } }),
        ),
        (
            compute("global/snapshots"),
            json!({ "items": [
                snapshot("dev-forge-us-central1-a-20261203000000-a1", Some("dev-forge"), "2026-12-02T16:00:00.000-08:00"),
                snapshot("dev-forge-us-central1-a-20261203040000-b2", Some("dev-forge"), "2026-12-02T20:00:00.000-08:00"),
                snapshot("dev-gone-us-central1-a-20261201000000-c3", Some("dev-gone"), "2026-11-30T16:00:00.000-08:00"),
                snapshot("by-hand", None, "2026-11-01T00:00:00.000-08:00"),
            ] }),
        ),
    ];
    for (at, body) in lists {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(answer(body))
            .mount(server)
            .await;
    }
}

/// Returns the link of the snapshot schedule `name` in `us-central1`.
fn policy_link(name: &str) -> String {
    format!(
        "https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1/resourcePolicies/{name}"
    )
}

/// The snapshot schedule `name` in `us-central1` of the locket of `mark`, or of none: every 4
/// hours, each snapshot kept 14 days.
fn schedule(name: &str, mark: Option<&str>) -> Json {
    json!({
        "name": name, "description": mark, "region": "us-central1", "selfLink": policy_link(name),
        "snapshotSchedulePolicy": {
            "schedule": { "hourlySchedule": { "hoursInCycle": 4, "startTime": "00:00" } },
            "retentionPolicy": { "maxRetentionDays": 14, "onSourceDiskDelete": "APPLY_RETENTION_POLICY" },
        },
    })
}

/// The snapshot `name` of `dev-forge`'s disk, made by the schedule `policy` or by hand, at `time`.
fn snapshot(name: &str, policy: Option<&str>, time: &str) -> Json {
    json!({
        "name": name, "creationTimestamp": time, "sourceDisk": disk_link("dev-forge"),
        "sourceSnapshotSchedulePolicy": policy.map(policy_link),
    })
}

/// The path of IAM's pools of the project, or of the pool `pool`'s providers.
fn pools(pool: Option<&str>) -> String {
    let pools = format!("/v1/projects/{PROJECT}/locations/global/workloadIdentityPools");
    match pool {
        Some(pool) => format!("{pools}/{pool}/providers"),
        None => pools,
    }
}

/// Mounts the project's pools, `dev`'s and `ops`'s, and `dev`'s providers: its host `forge`'s
/// of the bucket `backup`, another locket's, and one of no mark.
async fn serve_pools(server: &MockServer) {
    let pool = |id: &str, locket: &Locket| {
        json!({ "name": format!("projects/{NUMBER}/locations/global/workloadIdentityPools/{id}"),
                "description": mark(locket), "state": "ACTIVE" })
    };
    Mock::given(method("GET"))
        .and(path(pools(None)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "workloadIdentityPools": [pool("locket-dev", &dev()), pool("locket-ops", &ops())],
        })))
        .mount(server)
        .await;
    let provider = |id: &str, description: Option<String>| {
        json!({ "name": format!("projects/{NUMBER}/locations/global/workloadIdentityPools/locket-dev/providers/{id}"),
                "description": description, "state": "ACTIVE", "disabled": false,
                "attributeCondition": format!("assertion.sub == '{id}'"),
                "oidc": { "issuerUri": "https://locket.invalid", "jwksJson": "{}" } })
    };
    Mock::given(method("GET"))
        .and(path(pools(Some("locket-dev"))))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "workloadIdentityPoolProviders": [
                provider("forge-backup", Some(mark::host(&dev().id, "forge"))),
                provider("forge-other", Some(mark::host(&ops().id, "forge"))),
                provider("github", None),
            ],
        })))
        .mount(server)
        .await;
}

/// Returns each key `listing` holds, and its notes.
fn keys<K: Kind>(listing: &Listing<K>) -> Vec<String> {
    let held = listing.held.iter().map(|held| held.key.to_string());
    held.chain(listing.notes.iter().map(|note| format!("note {note}")))
        .collect()
}

// What nothing declares lists by its mark: a custom-mode network's subnet, a disk no instance
// uses and an image of no mark are held, `dev`'s and `ops`'s are not, and what Google made is a
// note; what an interrupted creation staged is held by its host, an image and a bucket as one;
// `dev`'s bucket is noted while it declares none, so the plan never removes it; a service
// account is held only marked `dev`'s.
#[tokio::test(flavor = "multi_thread")]
async fn what_nothing_declares_is_listed_by_its_mark() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let c = reaching(&server, &holding()).await;
    let lines = [
        keys(&Subnetwork::list(&c, &[]).await.expect("subnetworks")),
        keys(&Disk::list(&c, &[]).await.expect("disks")),
        keys(&Image::list(&c, &[]).await.expect("images")),
        keys(&Bucket::list(&c, &[]).await.expect("buckets")),
        keys(&Staging::list(&c, &[]).await.expect("stagings")),
        keys(
            &ServiceAccount::list(&c, &[])
                .await
                .expect("service accounts"),
        ),
    ];
    expect![[r#"
        [
            [
                "undeclared/us-central1/legacy-a",
            ],
            [
                "undeclared/us-central1-a/old-data",
            ],
            [
                "undeclared/debian-custom",
                "note `dataproc-image` is made by Google",
            ],
            [
                "undeclared/acme-infra-locket-mail",
            ],
            [
                "old",
            ],
            [],
        ]
    "#]]
    .assert_debug_eq(&lines);
    let staged = Staging::list(&c, &[]).await.expect("stagings");
    assert_eq!(
        staged.held[0].state,
        StagingState {
            image: Some(String::from("dev-old")),
            bucket: Some(String::from("acme-infra-dev-old")),
        }
    );
}

// What nothing declares is deleted: a subnet from its region, a disk from its zone, an image, a
// bucket after each version of each of its objects, and a staging's image, upload and bucket.
#[tokio::test(flavor = "multi_thread")]
async fn what_nothing_declares_is_deleted() {
    let server = MockServer::start().await;
    for at in [
        compute("regions/us-central1/subnetworks/legacy-a"),
        compute("zones/us-central1-a/disks/old-data"),
        compute("global/images/debian-custom"),
        compute("global/images/dev-old"),
    ] {
        Mock::given(method("DELETE"))
            .and(path(at))
            .respond_with(done())
            .expect(1)
            .mount(&server)
            .await;
    }
    serve(
        &server,
        &compute("global/images"),
        json!({ "items": [held_volume("old")] }),
    )
    .await;
    let project = fake::Project::default();
    let created = jiff::Timestamp::now();
    let mail = bucket("acme-infra-locket-mail", "US-CENTRAL1", &[], None);
    let versions = vec![
        object("disk.raw", 6, created),
        object("disk.raw", 7, created),
    ];
    hold(&project, mail, policy(&[]), versions);
    let cluster = dev().id;
    let labels = [("locket-cluster", cluster.as_str()), ("locket-host", "old")];
    let old = bucket("acme-infra-dev-old", "US-CENTRAL1", &labels, None);
    hold(
        &project,
        old,
        policy(&[]),
        vec![object("disk.tar.gz", 1, created)],
    );
    let c = reaching(&server, &project).await;
    let unmarked = |location: Option<&str>, name: &str| Key::Unmarked {
        location: location.map(str::to_owned),
        name: name.to_owned(),
    };
    let subnetwork = Held::<Subnetwork> {
        key: unmarked(Some("us-central1"), "legacy-a"),
        id: String::from("us-central1/legacy-a"),
        state: (),
    };
    Subnetwork::delete(&c, &subnetwork).await.expect("deleted");
    let disk = Held::<Disk> {
        key: unmarked(Some("us-central1-a"), "old-data"),
        id: String::from("us-central1-a/old-data"),
        state: (),
    };
    Disk::delete(&c, &disk).await.expect("deleted");
    let image = Held::<Image> {
        key: unmarked(None, "debian-custom"),
        id: String::from("debian-custom"),
        state: (),
    };
    Image::delete(&c, &image).await.expect("deleted");
    let bucket = Held::<Bucket> {
        key: unmarked(None, "acme-infra-locket-mail"),
        id: String::from("acme-infra-locket-mail"),
        state: (),
    };
    Bucket::delete(&c, &bucket).await.expect("deleted");
    let staging = Held::<Staging> {
        key: Key::Marked(String::from("old")),
        id: String::from("old"),
        state: StagingState::default(),
    };
    Staging::delete(&c, &staging).await.expect("deleted");
    let held = project.held();
    assert!(held.buckets.is_empty(), "{:?}", held.buckets);
    assert!(
        held.objects.values().all(Vec::is_empty),
        "{:?}",
        held.objects
    );
}

/// The bucket of `dev` in the project, as it is declared with the store host `forge`.
fn declared_bucket() -> BucketState {
    BucketState {
        location: String::from("US-CENTRAL1"),
        soft_delete: Some(90 * 24 * 60 * 60),
        members: vec![format!("serviceAccount:{}", store_email())],
    }
}

// The service account is created marked the locket's; the bucket is created in its region,
// marked the locket's, private, with soft delete of 90 days and aborting incomplete uploads,
// and its role is set to its members beside the policy's other bindings.
#[tokio::test(flavor = "multi_thread")]
async fn the_bucket_and_its_service_account_are_created() {
    let server = MockServer::start().await;
    let project = fake::Project::default();
    let c = reaching(&server, &project).await;
    let account = ServiceAccount::create(&c, &Key::Marked(String::from("dev-store")), &())
        .await
        .expect("created");
    assert_eq!(account.id, store_email());
    let bucket = StoreBucket::create(
        &c,
        &Key::Marked(String::from("acme-infra-dev")),
        &declared_bucket(),
    )
    .await
    .expect("created");
    assert_eq!(bucket.state, declared_bucket());

    let held = project.held();
    let account = &held.accounts[..];
    assert!(
        matches!(account, [account] if account.email == store_email()
            && account.description == mark(&dev())),
        "{account:?}"
    );
    let bucket = &held.buckets["acme-infra-dev"];
    assert_eq!(
        (
            bucket.location.as_str(),
            bucket.labels.get("locket-cluster")
        ),
        ("US-CENTRAL1", Some(&dev().id))
    );
    assert_eq!(bucket.project, format!("projects/{PROJECT}"));
    let iam = bucket.iam_config.as_ref().expect("its access");
    assert!(
        iam.uniform_bucket_level_access
            .as_ref()
            .is_some_and(|uniform| uniform.enabled)
    );
    assert_eq!(iam.public_access_prevention, "enforced");
    assert_eq!(
        crate::google_cloud::storage::retention(bucket),
        Some(7_776_000)
    );
    let rules = &bucket.lifecycle.as_ref().expect("its lifecycle").rule;
    assert!(
        matches!(&rules[..], [rule] if rule.action.as_ref()
            .is_some_and(|action| action.r#type == "AbortIncompleteMultipartUpload")),
        "{rules:?}"
    );
    let member = format!("serviceAccount:{}", store_email());
    let bindings: Vec<(&str, &[String])> = (held.policies["acme-infra-dev"].bindings.iter())
        .map(|binding| (binding.role.as_str(), &binding.members[..]))
        .collect();
    assert_eq!(
        bindings,
        [
            (
                "roles/storage.legacyBucketOwner",
                &[format!("projectOwner:{PROJECT}")][..]
            ),
            ("roles/storage.objectUser", &[member][..]),
        ]
    );
}

// A bucket whose soft delete differs is updated to the declared retention, and its role is left
// as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_buckets_soft_delete_is_patched_alone() {
    let server = MockServer::start().await;
    let project = fake::Project::default();
    let member = format!("serviceAccount:{}", store_email());
    let cluster = dev().id;
    hold(
        &project,
        bucket(
            "acme-infra-dev",
            "US-CENTRAL1",
            &[("locket-cluster", &cluster)],
            Some(604_800),
        ),
        policy(&[("roles/storage.objectUser", &[&member])]),
        Vec::new(),
    );
    let held = Held::<StoreBucket> {
        key: Key::Marked(String::from("acme-infra-dev")),
        id: String::from("acme-infra-dev"),
        state: BucketState {
            soft_delete: Some(604_800),
            ..declared_bucket()
        },
    };
    let c = reaching(&server, &project).await;
    let updated = StoreBucket::update(&c, &held, &declared_bucket())
        .await
        .expect("updated");
    assert_eq!(updated.state, declared_bucket());
    assert_eq!(project.held().calls, ["update_bucket acme-infra-dev"]);
    let retention =
        crate::google_cloud::storage::retention(&project.held().buckets["acme-infra-dev"]);
    assert_eq!(retention, Some(7_776_000));
}

// A firewall rule's allowed entries are each port's `<protocol>:<ports>`, sorted.
#[test]
fn ports_are_allowed_as_compute_reads_them() {
    let range = Port {
        protocol: Protocol::Udp,
        ports: 60000..=61000,
    };
    let tcp = Port {
        protocol: Protocol::Tcp,
        ports: 443..=443,
    };
    assert_eq!(
        crate::google_cloud::firewall::allowed([&range, &tcp]),
        ["tcp:443", "udp:60000-61000"]
    );
}

// A locket's name starts with a lower-case letter, as a Compute name does; each name of a
// host's objects, the longest its volume's disk, its kept image and its staging bucket, fits in
// 63 characters; a host's boot disk is no other host's volume's disk; and the service account of
// its store hosts fits in IAM's 30 characters.
#[test]
fn names_google_cloud_refuses_are_refused() {
    let named = |locket: &str, host: &str| {
        let locket = Locket {
            name: locket.to_owned(),
            ..dev()
        };
        locket.refused(PROJECT, host)
    };
    let longest = "h".repeat(49);
    assert_eq!(named("dev", &longest[1..]), None);
    assert_eq!(
        named("dev", &longest),
        Some(format!(
            "invalid cloud host `{longest}` of locket `dev` in project `acme-infra`: its \
             staging bucket `acme-infra-dev-{longest}` is longer than 63 characters"
        ))
    );
    expect!["invalid cloud host `forge-volume` of locket `dev`: its boot disk `dev-forge-volume` is the name of the volume's disk of a host `forge`"]
        .assert_eq(&named("dev", "forge-volume").expect("refused"));
    assert!(
        named(&"c".repeat(31), "forge").is_some(),
        "a locket of 31 characters keeps no image of a 63-character name"
    );
    expect!["invalid locket `012` of cloud host `forge`: Compute Engine names its objects `012-…`, and a name starts with a lower-case letter"]
        .assert_eq(&named("012", "forge").expect("refused"));
    let long = Locket {
        name: String::from("a-locket-named-at-lengths"),
        ..dev()
    };
    expect!["invalid locket `a-locket-named-at-lengths` of store hosts in Google Cloud: its service account `a-locket-named-at-lengths-store` is longer than 30 characters"]
        .assert_eq(&long.refused_account().expect("refused"));
    assert_eq!(dev().refused_account(), None);
}

/// The public key of the P-256 key `forge` signs its bucket `backup`'s tokens with.
fn bucket_key() -> p256::ecdsa::VerifyingKey {
    let forge = root()
        .child(&test_utils::name("dev"))
        .child(&test_utils::name("forge"));
    *forge.p256_key("backup").verifying_key()
}

/// The machine of `forge`: aarch64 in `us-central1-a`, a C4A machine with a 100 GiB disk, its
/// disk snapshotted daily and kept a week.
const FORGE: &str = r#"
project = "acme-infra"
zone = "us-central1-a"
machine-type = "c4a-standard-4"
disk = "100GiB"
snapshots = { every = "1d", keep = "7d" }
"#;

/// What the locket `dev` requires: its bucket in the project, held by its store host `forge`,
/// whose machine is `machine`, which answers to `names`, admits HTTPS and the daemon's port, and
/// whose service `restic` writes its bucket `backup`.
pub(crate) fn forge_required(names: &[&str], machine: &str) -> ::provider::Required {
    let root = root();
    let bucket = test_utils::table("google-cloud", "project = \"acme-infra\"");
    let mut required = test_utils::required(&root, "dev", Some(bucket), &["forge"]);
    let requirements = test_utils::requirements(json!({
        "names": names,
        "ports": { "tcp": [{ "start": 443, "end": 443 }],
                   "udp": [{ "start": 23566, "end": 23566 }, { "start": 443, "end": 443 }] },
        "buckets": { "backup": { "service": "restic" } },
    }));
    let machine = test_utils::table("google-cloud", machine);
    test_utils::host(
        &root,
        &mut required,
        "forge",
        "aarch64-linux",
        Some(machine),
        requirements,
    );
    required
}

/// The account files of the tests: the project, which states its number, and the zone
/// `012.dev`.
pub(crate) fn files() -> crate::files::Files {
    test_utils::files(&[
        ("google-cloud", PROJECT, &format!("number = {NUMBER}")),
        ("cloudflare", "012.dev", ""),
    ])
}

/// The mapping of what `dev` requires of `forge` ([`forge_required`]), which answers to `names`.
fn forge_locket(names: &[&str]) -> crate::locket::Locket {
    crate::locket::Locket::new(&forge_required(names, FORGE), &files(), &root()).expect("mapped")
}

/// The client of `dev`'s objects in the project against `server` and `project`.
async fn stating(server: &MockServer, project: &fake::Project) -> Client {
    reaching(server, project).await
}

// The project's plan against what it holds, with `forge` a store host snapshotted daily that
// writes to its bucket `backup`: the service account is created; the store hosts' bucket's soft
// delete is updated and its location, which only its creation sets, agrees; `forge`'s provider
// admits its key, and its bucket its principal; its schedule is set daily and its disk put under
// it; the instance's machine type and service account are set, stopping it; what agrees is
// unchanged; and every object of no mark, the staging, and a schedule of the locket's that holds
// no snapshot are deleted, in the reverse of the kinds' order, while one that holds a snapshot
// is kept. Google's objects, and the objects of `ops`, are left. The project's buckets, images,
// disks and pools are each read once, whichever kinds list them.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_plans_against_what_it_holds() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let held = holding();
    let mut accounts = Accounts::new(forge_locket(&[]));
    accounts.add::<GoogleCloud>(PROJECT, project(), Ok(stating(&server, &held).await));
    let plan = plan(&accounts, &observe(&accounts).await);
    expect![[r#"
        google-cloud/acme-infra/service_account/dev-store create
        google-cloud/acme-infra/provider/forge/backup update jwks: none -> {"keys":[{"alg":"ES256","crv":"P-256","kid":"forge-backup","kty":"EC","use":"sig","x":"MEPasofW7hQkeeHalUZFLZNYSeyOmqTcJNdaUXb1ctU","y":"2nrGbt4cyNzTHMEg_2fnw7VRyzUROf27z9nFJ48MiaE"}]}
        google-cloud/acme-infra/store_bucket/acme-infra-dev update softDelete: 604800 -> 7776000
        google-cloud/acme-infra/host_bucket/forge/backup update members: ["principal://p/subject/forge-backup"] -> ["principal://iam.googleapis.com/projects/123456789012/locations/global/workloadIdentityPools/locket-dev/subject/forge-backup"]
        google-cloud/acme-infra/snapshots/forge update hoursInCycle: 4 -> 24, maxRetentionDays: 14 -> 7
        google-cloud/acme-infra/instance/forge update machineType: c4a-standard-2 -> c4a-standard-4, resourcePolicies: [] -> ["dev-forge"], serviceAccount: none -> dev-store@acme-infra.iam.gserviceaccount.com (stops and starts the instance)
        google-cloud/acme-infra/staging/old delete
        google-cloud/acme-infra/image/undeclared/debian-custom delete
        google-cloud/acme-infra/disk/undeclared/us-central1-a/old-data delete
        google-cloud/acme-infra/instance/undeclared/us-central1-a/locket-build delete (deletes its disks)
        google-cloud/acme-infra/snapshots/old delete
        google-cloud/acme-infra/snapshots/undeclared/us-central1/nightly delete
        google-cloud/acme-infra/bucket/undeclared/acme-infra-locket-mail delete
        google-cloud/acme-infra/address/undeclared/us-central1/locket-forge delete
        google-cloud/acme-infra/subnetwork/undeclared/us-central1/legacy-a delete
        google-cloud/acme-infra/network/undeclared/default delete
        google-cloud/acme-infra/network/undeclared/legacy delete
        note google-cloud/acme-infra firewall: `gke-web-all` is made by Google
        note google-cloud/acme-infra snapshots: `forge` holds 2 snapshots, the newest `dev-forge-us-central1-a-20261203040000-b2` of 2026-12-02T20:00:00.000-08:00
        note google-cloud/acme-infra snapshots: `gone` is declared by no host and kept until its last snapshot expires; it holds 1 snapshot, the newest `dev-gone-us-central1-a-20261201000000-c3` of 2026-11-30T16:00:00.000-08:00
        note google-cloud/acme-infra instance: `pool-a1b2` is made by Google
        note google-cloud/acme-infra image: `dataproc-image` is made by Google
    "#]].assert_eq(&render(&plan));
    assert_eq!(
        calls(&held, "list_buckets").len(),
        1,
        "buckets are read once by an observe"
    );
    let requests = requests(&server).await;
    for read in [
        compute("global/images"),
        compute("aggregated/disks"),
        pools(None),
    ] {
        let reads = (requests.iter())
            .filter(|request| **request == format!("GET {read}"))
            .count();
        assert_eq!(reads, 1, "{read} is read once by an observe");
    }
}

/// Returns what kind `K` declares in the project of `locket`'s hosts, one to a line: key, then
/// the state.
fn desired_of<K: Kind<Provider = GoogleCloud, Key = Key>>(
    locket: crate::locket::Locket,
) -> Result<String, Refused> {
    let mut accounts = Accounts::new(locket);
    accounts.add::<GoogleCloud>(
        PROJECT,
        project(),
        Err(Failure::Refused(String::from("unread"))),
    );
    let file = project();
    let observed = Observed::default();
    let cx = Context {
        account: PROJECT,
        file: &file,
        accounts: &accounts,
        observed: &observed,
    };
    Ok(K::desired(&cx)?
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

// A host's bucket declares the locket's pool, enabled; the bucket's provider, admitting the
// tokens of its subject `<host>-<name>` its key signs; and the bucket in its host's region,
// whose role's one member is the subject's principal, which names the project by its number. A
// host's snapshot schedule is declared in its region, and its instance's disk under it.
#[test]
fn a_hosts_bucket_declares_its_pool_provider_and_bucket() {
    let lines = [
        desired_of::<Pool>(forge_locket(&[])),
        desired_of::<PoolProvider>(forge_locket(&[])),
        desired_of::<HostBucket>(forge_locket(&[])),
        desired_of::<SnapshotSchedule>(forge_locket(&[])),
    ]
    .map(|desired| desired.expect("declared"));
    expect![[r#"
        locket-dev {"disabled":false}
        forge/backup {"disabled":false,"issuer":"https://locket.invalid","jwks":{"keys":[{"alg":"ES256","crv":"P-256","kid":"forge-backup","kty":"EC","use":"sig","x":"MEPasofW7hQkeeHalUZFLZNYSeyOmqTcJNdaUXb1ctU","y":"2nrGbt4cyNzTHMEg_2fnw7VRyzUROf27z9nFJ48MiaE"}]},"condition":"assertion.sub == 'forge-backup'"}
        forge/backup {"location":"US-CENTRAL1","softDelete":7776000,"members":["principal://iam.googleapis.com/projects/123456789012/locations/global/workloadIdentityPools/locket-dev/subject/forge-backup"]}
        forge {"region":"us-central1","hoursInCycle":24,"maxRetentionDays":7}
    "#]].assert_eq(&lines.concat());
}

// A schedule the locket declares is listed with what it holds of the snapshots it made; one it
// no longer declares is kept while a snapshot it made remains, and listed for deletion once none
// does; one of no mark is listed for deletion, `ops`'s is left, and a resource policy of no
// snapshot schedule is not read.
#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_is_kept_while_its_snapshots_last() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let declared = [(
        Key::Marked(String::from("forge")),
        Known::Now(ScheduleState {
            region: String::from("us-central1"),
            hours_in_cycle: Some(4),
            max_retention_days: Some(14),
        }),
    )];
    let listing = SnapshotSchedule::list(&client(&server), &declared)
        .await
        .expect("a list");
    expect![[r#"
        [
            "forge",
            "old",
            "undeclared/us-central1/nightly",
            "note `forge` holds 2 snapshots, the newest `dev-forge-us-central1-a-20261203040000-b2` of 2026-12-02T20:00:00.000-08:00",
            "note `gone` is declared by no host and kept until its last snapshot expires; it holds 1 snapshot, the newest `dev-gone-us-central1-a-20261201000000-c3` of 2026-11-30T16:00:00.000-08:00",
        ]
    "#]].assert_debug_eq(&keys(&listing));
}

// A schedule is created in its host's region, marked the locket's, its snapshots labelled the
// locket's and its host's and kept after the disk is deleted for their retention; a change of
// its interval or retention is made in place; a deletion deletes it from its region.
#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_is_created_changed_in_place_and_deleted() {
    let server = MockServer::start().await;
    let policies = compute("regions/us-central1/resourcePolicies");
    Mock::given(method("POST"))
        .and(path(policies.as_str()))
        .and(body_partial_json(json!({
            "name": "dev-forge", "description": mark(&dev()),
            "snapshotSchedulePolicy": {
                "schedule": { "hourlySchedule": { "hoursInCycle": 4, "startTime": "00:00" } },
                "retentionPolicy": {
                    "maxRetentionDays": 14, "onSourceDiskDelete": "APPLY_RETENTION_POLICY",
                },
                "snapshotProperties": {
                    "labels": { "locket-cluster": dev().id, "locket-host": "forge" },
                },
            },
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PATCH"))
        .and(path(format!("{policies}/dev-forge")))
        .and(body_partial_json(json!({
            "name": "dev-forge",
            "snapshotSchedulePolicy": {
                "schedule": { "dailySchedule": { "daysInCycle": 1, "startTime": "00:00" } },
                "retentionPolicy": { "maxRetentionDays": 14 },
            },
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{policies}/dev-forge")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(schedule("dev-forge", Some(&mark(&dev())))),
        )
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(format!("{policies}/dev-forge")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server);
    let key = Key::Marked(String::from("forge"));
    let desired = ScheduleState {
        region: String::from("us-central1"),
        hours_in_cycle: Some(4),
        max_retention_days: Some(14),
    };
    let created = SnapshotSchedule::create(&c, &key, &desired)
        .await
        .expect("a schedule");
    assert_eq!(created.state, desired);
    assert_eq!(created.id, "us-central1/dev-forge");
    let daily = ScheduleState {
        hours_in_cycle: Some(24),
        ..desired.clone()
    };
    SnapshotSchedule::update(&c, &created, &daily)
        .await
        .expect("a daily schedule");
    SnapshotSchedule::delete(&c, &created)
        .await
        .expect("deleted");
    assert!(SnapshotSchedule::replaces(
        &desired,
        &ScheduleState {
            region: String::from("europe-west4"),
            ..desired.clone()
        }
    ));
}

// An instance whose host names a snapshot is made from it: no image is evaluated, built or
// imported, and its disk is under its schedule. An instance whose disk was not made from the
// snapshot its host names is replaced; one made from a snapshot its host no longer names keeps
// it as declared.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_restored_from_its_snapshot() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let volume = held_volume("forge");
    serve_held(&server, &[(json!([]), 1), (json!([volume]), 1)]).await;
    serve_unstage(&server, 1).await;
    serve_upload(&server, 1).await;
    let boot = json!({
        "sourceSnapshot": "global/snapshots/dev-forge-1",
        "resourcePolicies": ["regions/us-central1/resourcePolicies/dev-forge"],
    });
    let disk = held_disk(
        "dev-forge",
        Some(&mark(&dev())),
        &["dev-forge"],
        Some("dev-forge-1"),
    );
    serve_instance_from(&server, boot, disk).await;
    let storage = fake::Project::default();
    let restore = format!(
        "{NEW}snapshots = {{ every = \"1d\", keep = \"7d\" }}\nrestore = \"dev-forge-1\"\n"
    );
    let created = create(&server, &storage, &new_forge(&restore))
        .await
        .expect("created");
    assert!(created.differences.is_empty(), "{:?}", created.differences);
    assert_staged(&storage, 1);
    let imported: Vec<Json> = imports(&server).await;
    assert_eq!(imported.len(), 1, "{imported:?}");
    assert_eq!(imported[0]["name"], "dev-forge");

    let made = |snapshot: Option<&str>| InstanceState {
        source_snapshot: snapshot.map(str::to_owned),
        ..instance_state("c4a-standard-4", 100)
    };
    assert!(Instance::replaces(&made(None), &made(Some("dev-forge-1"))));
    assert!(!Instance::replaces(
        &made(Some("dev-forge-1")),
        &made(Some("dev-forge-1"))
    ));
    let held = Held::<Instance> {
        key: Key::Marked(String::from("forge")),
        id: String::from("us-central1-a/dev-forge"),
        state: made(Some("dev-forge-1")),
    };
    let locket = crate::locket::Locket::new(&new_forge(NEW), &files(), &root()).expect("mapped");
    let mut accounts = Accounts::new(locket);
    accounts.add::<GoogleCloud>(
        PROJECT,
        project(),
        Err(Failure::Refused(String::from("unread"))),
    );
    let observed = Observed::default().with(PROJECT, vec![held]);
    let file = project();
    let cx = Context {
        account: PROJECT,
        file: &file,
        accounts: &accounts,
        observed: &observed,
    };
    let declared = Instance::desired(&cx).expect("declared");
    assert!(matches!(
        &declared[..],
        [(_, Known::Now(state))] if state.source_snapshot.as_deref() == Some("dev-forge-1")
    ));
}

// A host's bucket is listed with its location, its soft delete and its role's members; each
// fails, named, while the project's file states a number other than the one its pool's name holds.
#[tokio::test(flavor = "multi_thread")]
async fn a_hosts_bucket_is_listed_and_its_number_checked() {
    let mut rendered = String::new();
    for number in [NUMBER, 456] {
        let server = MockServer::start().await;
        serve_pools(&server).await;
        let project = fake::Project::default();
        hold(
            &project,
            backup("laptop"),
            policy(&[(
                "roles/storage.objectUser",
                &["principal://p/subject/laptop-backup"],
            )]),
            Vec::new(),
        );
        let clients = project.clients(&server.uri()).await;
        let unused = Failure::Refused(String::from("no key"));
        let endpoints = endpoints(&server, Some(clients));
        let c = Client::new(PROJECT, dev(), number, Err(&unused), &endpoints).expect("a client");
        let declared = [(
            Key::Marked(String::from("laptop/backup")),
            Known::Now(declared_bucket()),
        )];
        let listing = HostBucket::list(&c, &declared).await.expect("a list");
        for held in &listing.held {
            let state = serde_json::to_string(&held.state).expect("a state");
            rendered.push_str(&format!("{} {} {state}\n", held.key, held.id));
        }
        for (key, failure) in &listing.failed {
            rendered.push_str(&format!("failed: {key}: {failure}\n"));
        }
    }
    expect![[r#"
        laptop/backup acme-infra-dev-laptop-backup {"location":"US-CENTRAL1","softDelete":7776000,"members":["principal://p/subject/laptop-backup"]}
        failed: laptop/backup: refused: project `acme-infra` has the number 123456789012, not 456, which its file states
    "#]].assert_eq(&rendered);
}

// The pool is created marked as the locket's, its operation read until done; a provider marked
// as its host's, admitting the subject's tokens of the issuer by the JWKS, and disabled in place
// once retired; and a host's bucket labelled with the locket, the host and its name, its role's
// members set beside the policy's other bindings. Each lists as the locket's by its mark: the
// pool `dev`'s, and of its providers the one marked as `forge`'s.
#[tokio::test(flavor = "multi_thread")]
async fn a_pool_provider_and_bucket_are_listed_and_created() {
    let server = MockServer::start().await;
    serve_pools(&server).await;
    let c = client(&server);
    let lines = [
        keys(&Pool::list(&c, &[]).await.expect("pools")),
        keys(&PoolProvider::list(&c, &[]).await.expect("providers")),
    ];
    expect![[r#"
        [
            [
                "locket-dev",
            ],
            [
                "forge/backup",
            ],
        ]
    "#]]
    .assert_debug_eq(&lines);

    let server = MockServer::start().await;
    let pools = pools(None);
    Mock::given(method("POST"))
        .and(path(pools.as_str()))
        .and(query_param("workloadIdentityPoolId", "locket-dev"))
        .and(body_partial_json(json!({ "description": mark(&dev()) })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "name": "operations/pool" })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/operations/pool"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "name": "operations/pool", "done": true })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{pools}/locket-dev")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": format!("projects/{NUMBER}/locations/global/workloadIdentityPools/locket-dev"),
            "description": mark(&dev()), "state": "ACTIVE",
        })))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server);
    let key = Key::Marked(String::from("locket-dev"));
    let created = Pool::create(&c, &key, &PoolState { disabled: false })
        .await
        .expect("the pool");
    assert_eq!(created.id, "locket-dev");
    assert_eq!(created.state, PoolState { disabled: false });

    let settings = ProviderState {
        disabled: false,
        issuer: Some(String::from(federation::ISSUER)),
        jwks: Some(federation::Jwks { keys: Vec::new() }),
        condition: Some(String::from("assertion.sub == 'laptop-backup'")),
    };
    let providers = format!("{pools}/locket-dev/providers");
    Mock::given(method("POST"))
        .and(path(providers.as_str()))
        .and(query_param(
            "workloadIdentityPoolProviderId",
            "laptop-backup",
        ))
        .and(body_partial_json(json!({
            "description": mark::host(&dev().id, "laptop"),
            "attributeMapping": { "google.subject": "assertion.sub" },
            "attributeCondition": "assertion.sub == 'laptop-backup'",
            "oidc": { "issuerUri": federation::ISSUER,
                      "jwksJson": "{\"keys\":[]}" },
        })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "name": "operations/provider", "done": true })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let provider = |disabled: bool| {
        json!({
            "name": format!("projects/{NUMBER}/locations/global/workloadIdentityPools/locket-dev/providers/laptop-backup"),
            "description": mark::host(&dev().id, "laptop"), "disabled": disabled,
            "attributeCondition": "assertion.sub == 'laptop-backup'",
            "oidc": { "issuerUri": federation::ISSUER,
                      "jwksJson": "{\"keys\":[]}" },
        })
    };
    Mock::given(method("GET"))
        .and(path(format!("{providers}/laptop-backup")))
        .respond_with(ResponseTemplate::new(200).set_body_json(provider(false)))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let key = Key::Marked(String::from("laptop/backup"));
    let created = PoolProvider::create(&c, &key, &settings)
        .await
        .expect("the provider");
    assert_eq!(
        (created.key.clone(), &created.state),
        (key.clone(), &settings)
    );
    Mock::given(method("PATCH"))
        .and(path(format!("{providers}/laptop-backup")))
        .and(query_param(
            "updateMask",
            "disabled,attributeCondition,oidc.issuerUri,oidc.jwksJson",
        ))
        .and(body_partial_json(json!({ "disabled": true })))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(json!({ "name": "operations/retire", "done": true })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{providers}/laptop-backup")))
        .respond_with(ResponseTemplate::new(200).set_body_json(provider(true)))
        .expect(1)
        .mount(&server)
        .await;
    let crate::engine::Undeclared::Retire(retire) = PoolProvider::UNDECLARED else {
        panic!("a provider is retired")
    };
    let retired = PoolProvider::update(&c, &created, &retire(&created.state))
        .await
        .expect("retired");
    assert!(retired.state.disabled);

    let project = fake::Project::default();
    let c = reaching(&server, &project).await;
    let member = federation::principal(NUMBER, "locket-dev", "laptop-backup");
    let desired = BucketState {
        location: String::from("US-CENTRAL1"),
        soft_delete: Some(7_776_000),
        members: vec![member.clone()],
    };
    let created = HostBucket::create(&c, &Key::Marked(String::from("laptop/backup")), &desired)
        .await
        .expect("the bucket");
    assert_eq!(created.state, desired);
    let held = project.held();
    let labels = &held.buckets["acme-infra-dev-laptop-backup"].labels;
    assert_eq!(labels, &backup("laptop").labels);
    let bindings: Vec<&str> = (held.policies["acme-infra-dev-laptop-backup"]
        .bindings
        .iter())
    .map(|binding| binding.role.as_str())
    .collect();
    assert_eq!(
        bindings,
        [
            "roles/storage.legacyBucketOwner",
            "roles/storage.objectUser"
        ]
    );
}

// A provider's JWK Set is the keys it holds, not its text: Google's text of the declared set,
// spaced and its members reordered, is held as the declared set; a set of another key differs.
#[tokio::test(flavor = "multi_thread")]
async fn a_providers_jwks_is_its_keys_not_its_text() {
    let declared = federation::jwks(&bucket_key(), "forge-backup");
    let key = &declared.keys[0];
    let google = format!(
        "{{\n  \"keys\": [\n    {{\n      \"kty\": \"EC\",\n      \"alg\": \"ES256\",\n      \
         \"use\": \"sig\",\n      \"kid\": \"{}\",\n      \"x\": \"{}\",\n      \"y\": \"{}\",\n      \
         \"crv\": \"P-256\"\n    }}\n  ]\n}}",
        key.kid, key.x, key.y
    );
    let server = MockServer::start().await;
    serve(
        &server,
        &pools(None),
        json!({ "workloadIdentityPools": [{
            "name": format!("projects/{NUMBER}/locations/global/workloadIdentityPools/locket-dev"),
            "description": mark(&dev()), "state": "ACTIVE",
        }] }),
    )
    .await;
    serve(
        &server,
        &pools(Some("locket-dev")),
        json!({ "workloadIdentityPoolProviders": [{
            "name": format!("projects/{NUMBER}/locations/global/workloadIdentityPools/locket-dev/providers/forge-backup"),
            "description": mark::host(&dev().id, "forge"), "state": "ACTIVE", "disabled": false,
            "oidc": { "issuerUri": federation::ISSUER, "jwksJson": google },
        }] }),
    )
    .await;
    let listing = PoolProvider::list(&client(&server), &[])
        .await
        .expect("a list");
    let held = listing.held[0].state.jwks.as_ref();
    assert_eq!(held, Some(&declared));
    let other = p256::ecdsa::SigningKey::from_slice(&[8; 32]).expect("a key");
    assert_ne!(
        held,
        Some(&federation::jwks(other.verifying_key(), "forge-backup"))
    );
}

// A bucket's member that IAM made seconds before is refused once as not existing, which the
// other Google APIs do not yet show; the write is sent again and accepted. Only an answer that
// a service account the change names does not exist is waited out.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_just_made_is_set_once_the_bucket_api_shows_it() {
    let server = MockServer::start().await;
    let project = fake::Project::default();
    let cluster = dev().id;
    hold(
        &project,
        bucket(
            "acme-infra-dev",
            "US-CENTRAL1",
            &[("locket-cluster", &cluster)],
            Some(7_776_000),
        ),
        policy(&[]),
        Vec::new(),
    );
    project.held().unseen = 1;
    let held = Held::<StoreBucket> {
        key: Key::Marked(String::from("acme-infra-dev")),
        id: String::from("acme-infra-dev"),
        state: BucketState {
            members: Vec::new(),
            ..declared_bucket()
        },
    };
    let c = reaching(&server, &project).await;
    let updated = StoreBucket::update(&c, &held, &declared_bucket())
        .await
        .expect("updated once the account shows");
    assert_eq!(updated.state, declared_bucket());
    assert_eq!(calls(&project, "set_iam_policy").len(), 2);

    let unseen = crate::google_cloud::unseen_account;
    let email = store_email();
    let emails = [email.clone()];
    let refused = |message: String| Failure::Refused(message);
    assert!(unseen(
        &refused(format!("Service account {email} does not exist.")),
        &emails
    ));
    assert!(!unseen(
        &refused(String::from(
            "Service account other@x.iam.gserviceaccount.com does not exist."
        )),
        &emails
    ));
    assert!(!unseen(&refused(format!("{email} is denied")), &emails));
    assert!(!unseen(
        &Failure::Absent(format!("Service account {email} does not exist.")),
        &emails
    ));
}

// A project whose pools the deploy identity may not list fails its pool and what comes after
// it, the providers and the hosts' buckets, alone: its network, address, firewall rule, store
// hosts' bucket, schedule and instance plan as they would, and so does a zone's record of the
// host's name, which reads the address.
#[tokio::test(flavor = "multi_thread")]
async fn a_pool_list_refused_fails_what_comes_after_it_alone() {
    let server = MockServer::start().await;
    serve_project(&server).await;
    let held = holding();
    Mock::given(method("GET"))
        .and(path(pools(None)))
        .respond_with(error(
            403,
            "Permission 'iam.workloadIdentityPools.list' denied on resource",
        ))
        .mount(&server)
        .await;
    let zone = MockServer::start().await;
    let cloudflare = |result: Json| {
        ResponseTemplate::new(200).set_body_json(json!({
            "success": true, "errors": [], "messages": [], "result": result,
            "result_info": { "page": 1, "per_page": 100, "count": 0, "total_count": 0,
                             "total_pages": 1 },
        }))
    };
    Mock::given(method("GET"))
        .and(path("/zones"))
        .and(query_param("name", "012.dev"))
        .respond_with(cloudflare(json!([{ "id": "z1", "name": "012.dev" }])))
        .mount(&zone)
        .await;
    Mock::given(method("GET"))
        .and(path("/zones/z1/dns_records"))
        .respond_with(cloudflare(json!([])))
        .mount(&zone)
        .await;
    let mut accounts = Accounts::new(forge_locket(&["forge.012.dev"]));
    accounts.add::<GoogleCloud>(PROJECT, project(), Ok(stating(&server, &held).await));
    let file = crate::cloudflare::kinds::File::default();
    let access = crate::cloudflare::kinds::Access::new(
        "012.dev",
        &file,
        secrecy::SecretString::from("token"),
        &format!("{}/", zone.uri()),
        Some(&dev().id),
    );
    accounts.add::<crate::cloudflare::Cloudflare>("012.dev", file, Ok(access));
    let plan = plan(&accounts, &observe(&accounts).await);
    expect![[r#"
        cloudflare/012.dev/dns_record/A/forge.012.dev create
        google-cloud/acme-infra/service_account/dev-store create
        google-cloud/acme-infra/pool/locket-dev failed refused: pool: 403: Permission 'iam.workloadIdentityPools.list' denied on resource
        google-cloud/acme-infra/provider/forge/backup failed refused: pool: 403: Permission 'iam.workloadIdentityPools.list' denied on resource
        google-cloud/acme-infra/store_bucket/acme-infra-dev update softDelete: 604800 -> 7776000
        google-cloud/acme-infra/host_bucket/forge/backup failed refused: pool: 403: Permission 'iam.workloadIdentityPools.list' denied on resource
        google-cloud/acme-infra/snapshots/forge update hoursInCycle: 4 -> 24, maxRetentionDays: 14 -> 7
        google-cloud/acme-infra/instance/forge update machineType: c4a-standard-2 -> c4a-standard-4, resourcePolicies: [] -> ["dev-forge"], serviceAccount: none -> dev-store@acme-infra.iam.gserviceaccount.com (stops and starts the instance)
        google-cloud/acme-infra/staging/old delete
        google-cloud/acme-infra/image/undeclared/debian-custom delete
        google-cloud/acme-infra/disk/undeclared/us-central1-a/old-data delete
        google-cloud/acme-infra/instance/undeclared/us-central1-a/locket-build delete (deletes its disks)
        google-cloud/acme-infra/snapshots/old delete
        google-cloud/acme-infra/snapshots/undeclared/us-central1/nightly delete
        google-cloud/acme-infra/bucket/undeclared/acme-infra-locket-mail delete
        google-cloud/acme-infra/address/undeclared/us-central1/locket-forge delete
        google-cloud/acme-infra/subnetwork/undeclared/us-central1/legacy-a delete
        google-cloud/acme-infra/network/undeclared/default delete
        google-cloud/acme-infra/network/undeclared/legacy delete
        note google-cloud/acme-infra firewall: `gke-web-all` is made by Google
        note google-cloud/acme-infra snapshots: `forge` holds 2 snapshots, the newest `dev-forge-us-central1-a-20261203040000-b2` of 2026-12-02T20:00:00.000-08:00
        note google-cloud/acme-infra snapshots: `gone` is declared by no host and kept until its last snapshot expires; it holds 1 snapshot, the newest `dev-gone-us-central1-a-20261201000000-c3` of 2026-11-30T16:00:00.000-08:00
        note google-cloud/acme-infra instance: `pool-a1b2` is made by Google
        note google-cloud/acme-infra image: `dataproc-image` is made by Google
    "#]].assert_eq(&render(&plan));
}
