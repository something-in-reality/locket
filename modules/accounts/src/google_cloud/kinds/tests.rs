//! The Google Cloud kinds against Compute Engine, IAM's workload identity pools and Cloud
//! Storage's uploads served on loopback, each exchange as the APIs' references state it, and
//! Cloud Storage's buckets held in memory behind the SDK's stub
//! ([`fake`](crate::google_cloud::fake)): each kind's list read into `Held`, its create, update
//! and delete as requests, the mark's filtering, and the plan of a project.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Write as _;

use crate::google_cloud::{Architecture, Port, Protocol};
use google_cloud_auth::credentials::anonymous;
use google_cloud_iam_v1::model::{Binding, Policy};
use google_cloud_storage::model::{Bucket as Stored, Object};
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::address::AddressState;
use super::firewall::FirewallState;
use super::host_bucket::BucketState;
use super::network::NetworkState;
use super::pool::PoolState;
use super::provider::ProviderState;
use super::schedule::ScheduleState;
use super::staging::StagingState;
use super::*;
use crate::Error;
use crate::engine::{
    Accounts, Change, Context, Held, Kind, Known, Listing, Observed, Refused, changes, difference,
    entry, held, observe, plan,
};
use crate::google_cloud::federation;
use crate::google_cloud::{Clients, Endpoints, fake};
use crate::http::{Failure, Refusal};
use crate::test_utils::{self, answered, root};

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

/// Returns Compute, IAM and BigQuery at `server`, with no credentials, and Cloud Storage at
/// `clients`.
pub(crate) fn endpoints(server: &MockServer, clients: Option<Clients>) -> Endpoints {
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
    let unused = answered("no key");
    Client::new(
        PROJECT,
        locket,
        NUMBER,
        Err(&unused),
        &endpoints(server, None),
    )
    .expect("a client")
}

/// Returns the client of `dev`'s objects against `server`, reaching Cloud Storage in
/// `project`, its uploads going to `server`.
async fn reaching(server: &MockServer, project: &fake::Project) -> Client {
    let clients = project.clients(&server.uri()).await;
    let unused = answered("no key");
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

/// The key of the locket's object `name`.
fn marked(name: &str) -> Key {
    Key::Marked(name.to_owned())
}

/// The key of the object `name` of no mark, in `location`.
fn unmarked(location: Option<&str>, name: &str) -> Key {
    Key::Unmarked {
        location: location.map(str::to_owned),
        name: name.to_owned(),
    }
}

/// What a listing holds, its notes, and what another locket holds.
type Listed<K> = (
    Vec<(<K as Kind>::Key, String, <K as Kind>::State)>,
    Vec<String>,
    Vec<(<K as Kind>::Key, String)>,
);

/// Returns what `listing` holds, its notes and what another locket holds, asserting that
/// nothing failed to read.
fn listed<K: Kind>(listing: &Listing<K>) -> Listed<K> {
    assert!(listing.failed.is_empty(), "nothing fails to read");
    let (notes, foreign) = (listing.notes.clone(), listing.foreign.clone());
    (held(&listing.held), notes, foreign)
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
    let state = |mtu| NetworkState {
        auto_create_subnetworks: true,
        mtu,
    };
    assert_eq!(
        listed(&listing),
        (
            vec![
                (
                    unmarked(None, "default"),
                    String::from("default"),
                    state(1460)
                ),
                (marked("dev"), String::from("dev"), state(1500)),
            ],
            vec![],
            vec![(marked("ops"), ops().id)],
        )
    );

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
    let address = AddressState {
        address_type: String::from("EXTERNAL"),
        network_tier: String::from("PREMIUM"),
        address: Some(String::from("203.0.113.7")),
    };
    assert_eq!(
        listed(&listing),
        (
            vec![
                (
                    marked("us-central1/forge"),
                    String::from("us-central1/dev-forge"),
                    address.clone()
                ),
                (
                    unmarked(Some("us-central1"), "locket-forge"),
                    String::from("us-central1/locket-forge"),
                    address
                ),
            ],
            vec![String::from("`dataproc` is made by Google")],
            vec![],
        )
    );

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
    let firewall = |name: &str| FirewallState {
        allowed: ["tcp:443", "udp:23566", "udp:443"].map(String::from).into(),
        source_ranges: vec![String::from("0.0.0.0/0")],
        target_tags: vec![name.to_owned()],
    };
    assert_eq!(
        listed(&listing),
        (
            vec![
                (
                    marked("forge"),
                    String::from("dev-forge"),
                    firewall("dev-forge")
                ),
                (
                    unmarked(None, "locket-forge"),
                    String::from("locket-forge"),
                    firewall("locket-forge")
                ),
            ],
            vec![String::from("`gke-web-all` is made by Google")],
            vec![],
        )
    );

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
        resource_policies: Vec::new(),
        source_snapshot: None,
        reported: false,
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
    let forge = InstanceState {
        resource_policies: vec![String::from("dev-forge")],
        source_snapshot: Some(String::from("dev-forge-0901")),
        ..instance_state("c4a-standard-4", 100)
    };
    let id = |name: &str| format!("us-central1-a/{name}");
    assert_eq!(
        listed(&listing),
        (
            vec![
                (marked("forge"), id("dev-forge"), forge),
                (
                    marked("gone"),
                    id("dev-gone"),
                    instance_state("c4a-standard-4", 100)
                ),
                (
                    unmarked(Some("us-central1-a"), "locket-build"),
                    id("locket-build"),
                    instance_state("c4a-standard-4", 100)
                ),
            ],
            vec![String::from("`pool-a1b2` is made by Google")],
            vec![(marked("ops-forge"), ops().id)],
        )
    );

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
        effect(|state| state.machine_type = String::from("c4a-standard-8")),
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
    let mut required = test_utils::required(&root, "dev");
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

/// The creation of `forge`'s instance.
fn create_forge() -> ::provider::Change {
    ::provider::Change {
        action: ::provider::Action::Create,
        object: String::from("google-cloud/acme-infra/instance/forge"),
        differences: Vec::new(),
    }
}

/// Makes the machine of `forge` of `required` through the driver against `server`, reaching
/// Cloud Storage in `storage`, from an image of [`DISK`] and with its credential; returns the
/// instance's id, or the driver's error the creation failed with.
async fn create(
    server: &MockServer,
    storage: &fake::Project,
    required: &::provider::Required,
) -> ::provider::Result<String> {
    reported(server, storage, required, &mut |_| {}).await
}

/// Makes the machine of `forge` as [`create`] does, calling `report` with each stage.
async fn reported(
    server: &MockServer,
    storage: &fake::Project,
    required: &::provider::Required,
    report: &mut (dyn FnMut(::provider::Stage) + Send),
) -> ::provider::Result<String> {
    use ::provider::Driver as _;
    let compute = driver(server, storage, required).await;
    let mut disk = tempfile::NamedTempFile::new().expect("a disk");
    disk.write_all(DISK).expect("its bytes");
    let image = ::provider::Image {
        path: disk.path().to_owned(),
        system: "aarch64-linux".parse().expect("a platform"),
        esp: 0..0,
    };
    let names = identity::Names {
        locket: test_utils::name("dev"),
        host: test_utils::name("forge"),
    };
    let credential = identity::Credential::new(&root(), names, &[], None);
    let boot = ::provider::Boot {
        image: &image,
        credential: &credential,
    };
    let forge = test_utils::name("forge");
    let applied = compute
        .apply(required, &forge, &create_forge(), Some(boot), report)
        .await?;
    match applied {
        ::provider::Outcome::Done(Some(id)) => Ok(id),
        ::provider::Outcome::Failed(error) => Err(*error
            .downcast::<::provider::Error>()
            .expect("the driver's error")),
        outcome => panic!("expected a creation, found {outcome}"),
    }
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

// An instance's console is the output of its first serial port.
#[tokio::test]
async fn an_instances_console_is_its_first_serial_port() {
    use ::provider::Driver as _;
    let server = MockServer::start().await;
    let output = json!({ "contents": "[  OK  ] Started locket.service.\n", "next": "34" });
    Mock::given(method("GET"))
        .and(path(compute(
            "zones/us-central1-a/instances/dev-forge/serialPort",
        )))
        .and(query_param("port", "1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(output))
        .expect(1)
        .mount(&server)
        .await;
    let required = new_forge(NEW);
    let compute = driver(&server, &fake::Project::default(), &required).await;
    let forge = &required.hosts[&test_utils::name("forge")];
    let console = compute.console(forge).await.expect("the console");
    assert_eq!(console, "[  OK  ] Started locket.service.\n");
}

/// The driver of `dev`'s machines against `server`, reaching Cloud Storage in `storage`.
async fn driver(
    server: &MockServer,
    storage: &fake::Project,
    required: &::provider::Required,
) -> crate::Compute {
    let clients = storage.clients(&server.uri()).await;
    let projects = BTreeMap::from([(PROJECT.to_owned(), project())]);
    let unused = Err(answered("no key"));
    crate::Compute::new(
        &required.locket,
        projects,
        unused,
        endpoints(server, Some(clients)),
    )
}

/// Mounts the lists of the project's instances, `instances`, and its disks, `disks`.
async fn serve_instances(server: &MockServer, instances: Json, disks: Json) {
    let zone =
        |key: &str, items: Json| json!({ "items": { "zones/us-central1-a": { key: items } } });
    Mock::given(method("GET"))
        .and(path(compute("aggregated/instances")))
        .respond_with(ResponseTemplate::new(200).set_body_json(zone("instances", instances)))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("aggregated/disks")))
        .respond_with(ResponseTemplate::new(200).set_body_json(zone("disks", disks)))
        .mount(server)
        .await;
}

// The driver plans a host's instance against its table: set in place where it differs as
// Compute sets in place, created where the project holds none; and the instance of a host the
// locket no longer has deleted, another locket's and an unmarked one left.
#[tokio::test(flavor = "multi_thread")]
async fn the_driver_plans_an_instance_against_its_table() {
    use ::provider::Driver as _;
    let server = MockServer::start().await;
    let ours = mark(&dev());
    let mut forge = held_named("dev-forge", Some(&ours));
    forge["machineType"] = json!(format!(
        "https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a/machineTypes/c4a-standard-2"
    ));
    serve_instances(
        &server,
        json!([
            forge,
            held_named("dev-gone", Some(&ours)),
            held_named("ops-gone", Some(&mark(&ops()))),
            held_named("locket-build", None),
        ]),
        json!([
            held_disk("dev-forge", Some(&ours), &[], None),
            held_disk("dev-gone", Some(&ours), &[], None),
        ]),
    )
    .await;
    let required = new_forge(NEW);
    let planned = driver(&server, &fake::Project::default(), &required)
        .await
        .plan(&required)
        .await
        .expect("a plan");
    let instance = |action, host: &str, differences: &[&str]| {
        let change = ::provider::Change {
            action,
            object: format!("google-cloud/acme-infra/instance/{host}"),
            differences: differences.iter().copied().map(String::from).collect(),
        };
        (test_utils::name(host), change)
    };
    assert_eq!(
        planned.changes.into_iter().collect::<Vec<_>>(),
        [
            instance(
                ::provider::Action::Update,
                "forge",
                &[
                    "machineType: c4a-standard-2 -> c4a-standard-4",
                    "stops and starts the instance"
                ]
            ),
            instance(::provider::Action::Delete, "gone", &["deletes its disks"]),
        ]
    );

    let empty = MockServer::start().await;
    serve_instances(&empty, json!([]), json!([])).await;
    let planned = driver(&empty, &fake::Project::default(), &required)
        .await
        .plan(&required)
        .await
        .expect("a plan");
    assert_eq!(
        planned.changes.into_iter().collect::<Vec<_>>(),
        [(test_utils::name("forge"), create_forge())]
    );
}

// An unlabelled instance whose host has not reported is replaced, though it is as its table
// states; one whose host has reported is labelled in place; a labelled one is never replaced so,
// and one of a host not known to have reported or not is left.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_replaced_as_never_reported_only_while_unlabelled() {
    use ::provider::Driver as _;
    let ours = mark(&dev());
    let forge = test_utils::name("forge");
    let planned = |labelled: bool, reported: Option<bool>| {
        let forge = forge.clone();
        let ours = ours.clone();
        async move {
            let server = MockServer::start().await;
            let mut instance = held_named("dev-forge", Some(&ours));
            if labelled {
                instance["labels"] = json!({ REPORTED: "true" });
            }
            let disk = held_disk("dev-forge", Some(&ours), &[], None);
            serve_instances(&server, json!([instance]), json!([disk])).await;
            let mut required = new_forge(NEW);
            required.hosts.get_mut(&forge).expect("forge").reported = reported;
            let compute = driver(&server, &fake::Project::default(), &required).await;
            let plan = compute.plan(&required).await.expect("a plan");
            (plan.changes.get(&forge).cloned()).map(|change| (change.action, change.differences))
        }
    };
    assert_eq!(planned(false, None).await, None);
    assert_eq!(planned(true, Some(false)).await, None);
    assert_eq!(
        planned(false, Some(true)).await,
        Some((
            ::provider::Action::Update,
            vec![String::from("reported: false -> true")]
        ))
    );
    assert_eq!(
        planned(false, Some(false)).await,
        Some((
            ::provider::Action::Replace,
            vec![
                String::from("its host has never reported on the log"),
                String::from("deletes its disks; the driver makes it again"),
            ]
        ))
    );
}

// An instance is labelled reported in place beside its other labels, with their fingerprint.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_labelled_reported_in_place() {
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/dev-forge");
    let mut held_ = held_instance("RUNNING", "c4a-standard-4");
    held_["labels"] = json!({ "team": "ops" });
    held_["labelFingerprint"] = json!("Zm9v");
    Mock::given(method("GET"))
        .and(path(instance.as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_json(held_))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/disks/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(held_disk(
            "dev-forge",
            Some(&mark(&dev())),
            &[],
            None,
        )))
        .expect(2)
        .mount(&server)
        .await;
    operation(
        &server,
        "POST",
        &format!("{instance}/setLabels"),
        json!({ "labels": { "team": "ops", REPORTED: "true" }, "labelFingerprint": "Zm9v" }),
    )
    .await;
    let held = Held::<Instance> {
        key: Key::Marked(String::from("forge")),
        id: String::from("us-central1-a/dev-forge"),
        state: instance_state("c4a-standard-4", 100),
    };
    let desired = InstanceState {
        reported: true,
        ..held.state.clone()
    };
    Instance::update(&client(&server), &held, &desired)
        .await
        .expect("labelled");
}

// The driver makes an instance of an image the project keeps by staging the host's volume alone
// and creating the instance on the locket's network and the host's address.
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
    assert_eq!(created, "us-central1-a/dev-forge");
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
    let mut stages = Vec::new();
    let mut report = |stage| stages.push(stage);
    let created = reported(&server, &project, &new_forge(NEW), &mut report).await;
    let created = created.expect("created");
    assert_eq!(created, "us-central1-a/dev-forge");
    assert_staged(&project, 2);
    let entered = |text: &str| stages.contains(&::provider::Stage::Enters(text.to_owned()));
    assert!(entered(&format!(
        "waiting on Compute Engine to import image `dev-{DIGEST}`"
    )));
    assert!(entered(
        "waiting on Compute Engine to create instance `dev-forge`"
    ));
    assert!(stages.iter().any(
        |stage| matches!(stage, ::provider::Stage::Sent { sent, total } if sent == total && *total > 0)
    ));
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
    assert!(
        matches!(
            failure(&refused),
            Some(Failure::Refused(Refusal::Architecture { held, architecture, .. }))
                if held == "X86_64" && architecture == "ARM64"
        ),
        "{refused:?}"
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
        Err(answered(
            "403: QUOTA_EXCEEDED: Quota 'CPUS_ALL_REGIONS' exceeded. Limit: 12.0 globally."
        ))
    );
}

/// Mounts the lists of the project ([`serve_project`]) and its pools ([`serve_pools`]).
async fn serve_lists(server: &MockServer) {
    serve_project(server).await;
    serve_pools(server).await;
}

/// Returns the project's Cloud Storage: buckets, `ops`'s, one of no mark, `forge`'s bucket
/// `backup`, with a snapshot written an hour ago, and the staging of `old`.
fn holding() -> fake::Project {
    let project = fake::Project::default();
    let (cluster, host) = (("locket-cluster", dev().id), "locket-host");
    let role = |members: &[&str]| policy(&[("roles/storage.objectUser", members)]);
    let labelled = [(cluster.0, cluster.1.as_str())];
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

/// Mounts the lists of the project but its pools and Cloud Storage ([`holding`]), which holds
/// the objects of two lockets, `dev` and `ops`, and of none: networks, of which `legacy` is custom-mode with a subnet; `dev`'s host `forge`'s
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
fn keys<K: Kind>(listing: &Listing<K>) -> (Vec<K::Key>, Vec<String>) {
    let held = listing.held.iter().map(|held| held.key.clone());
    (held.collect(), listing.notes.clone())
}

// What nothing declares lists by its mark: a custom-mode network's subnet, a disk no instance
// uses and an image of no mark are held, `dev`'s and `ops`'s are not, and what Google made is a
// note; what an interrupted creation staged is held by its host, an image and a bucket as one;
// another locket's bucket is not held.
#[tokio::test(flavor = "multi_thread")]
async fn what_nothing_declares_is_listed_by_its_mark() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let c = reaching(&server, &holding()).await;
    let subnetworks = Subnetwork::list(&c, &[]).await.expect("subnetworks");
    let disks = Disk::list(&c, &[]).await.expect("disks");
    let images = Image::list(&c, &[]).await.expect("images");
    let buckets = Bucket::list(&c, &[]).await.expect("buckets");
    let none = Vec::new;
    assert_eq!(
        keys(&subnetworks),
        (vec![unmarked(Some("us-central1"), "legacy-a")], none())
    );
    assert_eq!(
        keys(&disks),
        (vec![unmarked(Some("us-central1-a"), "old-data")], none())
    );
    assert_eq!(
        keys(&images),
        (
            vec![unmarked(None, "debian-custom")],
            vec![String::from("`dataproc-image` is made by Google")]
        )
    );
    assert_eq!(
        keys(&buckets),
        (vec![unmarked(None, "acme-infra-locket-mail")], none())
    );
    assert_eq!(
        keys(&Staging::list(&c, &[]).await.expect("stagings")),
        (vec![marked("old")], none())
    );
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

/// The bucket `backup` of `dev`'s host `forge`, as it is declared.
fn declared_bucket() -> BucketState {
    BucketState {
        location: String::from("US-CENTRAL1"),
        soft_delete: Some(90 * 24 * 60 * 60),
        members: vec![String::from("principal://p/subject/forge-backup")],
    }
}

// A host's bucket is created in its region, labelled the locket's and its host's bucket,
// private, with soft delete of 90 days and aborting incomplete uploads, and its role is set to
// its members beside the policy's other bindings.
#[tokio::test(flavor = "multi_thread")]
async fn a_hosts_bucket_is_created_private_and_labelled() {
    let server = MockServer::start().await;
    let project = fake::Project::default();
    let c = reaching(&server, &project).await;
    let created = HostBucket::create(
        &c,
        &Key::Marked(String::from("forge/backup")),
        &declared_bucket(),
    )
    .await
    .expect("created");
    assert_eq!(created.state, declared_bucket());

    let held = project.held();
    let name = "acme-infra-dev-forge-backup";
    let bucket = &held.buckets[name];
    let labels: Vec<(&str, &str)> = (bucket.labels.iter())
        .map(|(key, value)| (key.as_str(), value.as_str()))
        .collect();
    let cluster = dev().id;
    let mut expected = vec![
        ("locket-bucket", "backup"),
        ("locket-cluster", cluster.as_str()),
        ("locket-host", "forge"),
    ];
    let mut labels = labels;
    labels.sort_unstable();
    expected.sort_unstable();
    assert_eq!(
        (bucket.location.as_str(), labels),
        ("US-CENTRAL1", expected)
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
    let bindings: Vec<(&str, &[String])> = (held.policies[name].bindings.iter())
        .map(|binding| (binding.role.as_str(), &binding.members[..]))
        .collect();
    assert_eq!(
        bindings,
        [
            (
                "roles/storage.legacyBucketOwner",
                &[format!("projectOwner:{PROJECT}")][..]
            ),
            ("roles/storage.objectUser", &declared_bucket().members[..]),
        ]
    );
}

// A bucket whose soft delete differs is updated to the declared retention, and its role is left
// as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_buckets_soft_delete_is_patched_alone() {
    let server = MockServer::start().await;
    let project = fake::Project::default();
    let cluster = dev().id;
    let labels = [
        ("locket-cluster", cluster.as_str()),
        ("locket-host", "forge"),
        ("locket-bucket", "backup"),
    ];
    let held_bucket = bucket(
        "acme-infra-dev-forge-backup",
        "US-CENTRAL1",
        &labels,
        Some(604_800),
    );
    hold(
        &project,
        held_bucket,
        policy(&[(
            "roles/storage.objectUser",
            &["principal://p/subject/forge-backup"],
        )]),
        Vec::new(),
    );
    let name = "acme-infra-dev-forge-backup";
    let held = Held::<HostBucket> {
        key: Key::Marked(String::from("forge/backup")),
        id: String::from(name),
        state: BucketState {
            soft_delete: Some(604_800),
            ..declared_bucket()
        },
    };
    let c = reaching(&server, &project).await;
    let updated = HostBucket::update(&c, &held, &declared_bucket())
        .await
        .expect("updated");
    assert_eq!(updated.state, declared_bucket());
    assert_eq!(project.held().calls, [format!("update_bucket {name}")]);
    let retention = crate::google_cloud::storage::retention(&project.held().buckets[name]);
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
// 63 characters; and a host's boot disk is no other host's volume's disk.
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
    assert!(named("dev", &longest[1..]).is_none());
    assert!(matches!(
        named("dev", &longest),
        Some(Error::LongName { object: "staging bucket", name, .. })
            if name == format!("acme-infra-dev-{longest}")
    ));
    assert!(matches!(
        named("dev", "forge-volume"),
        Some(Error::VolumeName { other, .. }) if other == "forge"
    ));
    assert!(
        matches!(
            named(&"c".repeat(31), "forge"),
            Some(Error::LongName {
                object: "kept image",
                ..
            })
        ),
        "a locket of 31 characters keeps no image of a 63-character name"
    );
    assert!(matches!(
        named("012", "forge"),
        Some(Error::LocketName { .. })
    ));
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

/// What the locket `dev` requires of its host `forge`, whose machine is `machine`, which answers
/// to `names`, admits HTTPS and the daemon's port, and whose service `restic` writes its bucket
/// `backup` a snapshot daily.
pub(crate) fn forge_required(names: &[&str], machine: &str) -> ::provider::Required {
    let root = root();
    let mut required = test_utils::required(&root, "dev");
    let requirements = test_utils::requirements(json!({
        "names": names,
        "ports": { "tcp": [{ "start": 443, "end": 443 }],
                   "udp": [{ "start": 23566, "end": 23566 }, { "start": 443, "end": 443 }] },
        "buckets": { "backup": { "services": ["restic"], "every": "1d" } },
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

// A required bucket of an interval is noted when it holds no snapshot or its newest is older
// than twice the interval, and one written within it is not; a bucket another locket marks is
// held by no key and taken as foreign at its key, which a declared bucket is refused at.
#[tokio::test(flavor = "multi_thread")]
async fn a_hosts_bucket_late_to_snapshot_is_noted_and_another_lockets_is_foreign() {
    let server = MockServer::start().await;
    serve_pools(&server).await;
    let project = fake::Project::default();
    let now = jiff::Timestamp::now();
    let role = || policy(&[("roles/storage.objectUser", &["principal://p/subject/x"])]);
    hold(&project, backup("laptop"), role(), Vec::new());
    let late = vec![object(
        "snapshots/1",
        1,
        now - jiff::SignedDuration::from_hours(72),
    )];
    hold(&project, backup("forge"), role(), late);
    let fresh = vec![object(
        "snapshots/1",
        1,
        now - jiff::SignedDuration::from_hours(1),
    )];
    hold(&project, backup("web"), role(), fresh);
    let theirs = ops().id;
    let labels = [
        ("locket-cluster", theirs.as_str()),
        ("locket-host", "mail"),
        ("locket-bucket", "backup"),
    ];
    let other = bucket("acme-infra-dev-mail-backup", "US-CENTRAL1", &labels, None);
    hold(&project, other, role(), Vec::new());
    let clients = project.clients(&server.uri()).await;
    let unused = answered("no key");
    let endpoints = endpoints(&server, Some(clients));
    let daily = jiff::SignedDuration::from_hours(24);
    let intervals = ["laptop", "forge", "web"].map(|host| (format!("{host}/backup"), daily));
    let c = Client::new(PROJECT, dev(), NUMBER, Err(&unused), &endpoints)
        .expect("a client")
        .with_intervals(BTreeMap::from(intervals));
    let declared: Vec<(Key, Known<BucketState>)> = ["laptop", "forge", "web", "mail"]
        .map(|host| {
            let key = Key::Marked(format!("{host}/backup"));
            (key, Known::Now(declared_bucket()))
        })
        .into();
    let listing = HostBucket::list(&c, &declared).await.expect("a list");
    let notes: Vec<&str> = (listing.notes.iter())
        .map(|note| note.split(", over").next().unwrap_or_default())
        .collect();
    assert_eq!(
        notes,
        [
            "`forge/backup`: newest snapshot is 3d old",
            "`laptop/backup`: no snapshot",
        ]
    );
    assert_eq!(
        keys(&listing).0,
        ["forge/backup", "laptop/backup", "web/backup"].map(marked)
    );
    assert_eq!(listing.foreign, [(marked("mail/backup"), theirs)]);
}

/// The principal of the subject `forge-backup` of `dev`'s pool in the project.
fn principal() -> String {
    format!(
        "principal://iam.googleapis.com/projects/{NUMBER}/locations/global/\
         workloadIdentityPools/locket-dev/subject/forge-backup"
    )
}

/// Returns the address of the project's object `path`.
fn in_project(path: &str) -> String {
    format!("google-cloud/acme-infra/{path}")
}

/// The changes of the project's plan that no pool waits on: `forge`'s schedule set daily, then
/// each object of no mark, the staging and the schedule that holds no snapshot deleted.
fn planned_alone() -> Vec<(String, Change)> {
    let schedule = Change::Update(vec![
        difference("hoursInCycle", json!(4), json!(24)),
        difference("maxRetentionDays", json!(14), json!(7)),
    ]);
    let deleted = [
        "staging/old",
        "image/undeclared/debian-custom",
        "disk/undeclared/us-central1-a/old-data",
        "snapshots/old",
        "snapshots/undeclared/us-central1/nightly",
        "bucket/undeclared/acme-infra-locket-mail",
        "address/undeclared/us-central1/locket-forge",
        "subnetwork/undeclared/us-central1/legacy-a",
        "network/undeclared/default",
        "network/undeclared/legacy",
    ];
    let deleted = deleted.map(|path| entry(&in_project(path), Change::Delete));
    [entry(&in_project("snapshots/forge"), schedule)]
        .into_iter()
        .chain(deleted)
        .collect()
}

/// The notes of the project's plan, each with its kind.
const NOTES: [(&str, &str); 4] = [
    ("firewall", "`gke-web-all` is made by Google"),
    (
        "snapshots",
        "`forge` holds 2 snapshots, the newest `dev-forge-us-central1-a-20261203040000-b2` of \
         2026-12-02T20:00:00.000-08:00",
    ),
    (
        "snapshots",
        "`gone` is declared by no host and kept until its last snapshot expires; it holds 1 \
         snapshot, the newest `dev-gone-us-central1-a-20261201000000-c3` of \
         2026-11-30T16:00:00.000-08:00",
    ),
    ("image", "`dataproc-image` is made by Google"),
];

/// Returns the notes of `plan`, each with its kind.
fn notes(plan: &crate::engine::Plan) -> Vec<(&'static str, &str)> {
    let notes = plan.notes.iter();
    notes.map(|note| (note.kind, note.text.as_str())).collect()
}

/// The client of `dev`'s objects in the project against `server` and `project`.
async fn stating(server: &MockServer, project: &fake::Project) -> Client {
    reaching(server, project).await
}

// The project's plan against what it holds, with `forge` snapshotted daily, whose service writes
// its bucket `backup`: `forge`'s provider admits its key, and its bucket its principal; its
// schedule is set daily and its disk put under it; the instance's machine type is set, stopping
// it; what agrees is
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
    let jwks = federation::jwks(&bucket_key(), "forge-backup");
    let jwks = serde_json::to_value(jwks).expect("a JWKS");
    let members = difference(
        "members",
        json!(["principal://p/subject/forge-backup"]),
        json!([principal()]),
    );
    let expected = [
        entry(
            &in_project("provider/forge/backup"),
            Change::Update(vec![difference("jwks", Json::Null, jwks)]),
        ),
        entry(
            &in_project("host_bucket/forge/backup"),
            Change::Update(vec![members]),
        ),
    ];
    let expected: Vec<_> = expected.into_iter().chain(planned_alone()).collect();
    assert_eq!(changes(&plan), expected);
    assert_eq!(notes(&plan), NOTES);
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

/// What a kind of state `S` declares: each object's key and its state.
type Desired<S> = Vec<(Key, Known<S>)>;

/// Returns what kind `K` declares in the project of `locket`'s hosts.
fn desired_of<K: Kind<Provider = GoogleCloud, Key = Key>>(
    locket: crate::locket::Locket,
) -> Result<Desired<K::State>, Refused> {
    let mut accounts = Accounts::new(locket);
    accounts.add::<GoogleCloud>(PROJECT, project(), Err(answered("unread")));
    let file = project();
    let observed = Observed::default();
    let cx = Context {
        account: PROJECT,
        file: &file,
        accounts: &accounts,
        observed: &observed,
    };
    K::desired(&cx)
}

// A host's bucket declares the locket's pool, enabled; the bucket's provider, admitting the
// tokens of its subject `<host>-<name>` its key signs; and the bucket in its host's region,
// whose role's one member is the subject's principal, which names the project by its number. A
// host's snapshot schedule is declared in its region, and its instance's disk under it.
#[test]
fn a_hosts_bucket_declares_its_pool_provider_and_bucket() {
    assert_eq!(
        desired_of::<Pool>(forge_locket(&[])).expect("declared"),
        [(
            marked("locket-dev"),
            Known::Now(PoolState { disabled: false })
        )]
    );
    assert_eq!(
        desired_of::<PoolProvider>(forge_locket(&[])).expect("declared"),
        [(
            marked("forge/backup"),
            Known::Now(ProviderState {
                disabled: false,
                issuer: Some(String::from("https://locket.invalid")),
                jwks: Some(federation::jwks(&bucket_key(), "forge-backup")),
                condition: Some(String::from("assertion.sub == 'forge-backup'")),
            })
        )]
    );
    assert_eq!(
        desired_of::<HostBucket>(forge_locket(&[])).expect("declared"),
        [(
            marked("forge/backup"),
            Known::Now(BucketState {
                members: vec![principal()],
                ..declared_bucket()
            })
        )]
    );
    assert_eq!(
        desired_of::<SnapshotSchedule>(forge_locket(&[])).expect("declared"),
        [(
            marked("forge"),
            Known::Now(ScheduleState {
                region: String::from("us-central1"),
                hours_in_cycle: Some(24),
                max_retention_days: Some(7),
            })
        )]
    );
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
    let held = vec![
        marked("forge"),
        marked("old"),
        unmarked(Some("us-central1"), "nightly"),
    ];
    let notes = NOTES[1..3].iter().map(|(_, note)| String::from(*note));
    assert_eq!(keys(&listing), (held, notes.collect()));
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
    assert_eq!(created, "us-central1-a/dev-forge");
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
    accounts.add::<GoogleCloud>(PROJECT, project(), Err(answered("unread")));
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
    let mut listings = Vec::new();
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
        let unused = answered("no key");
        let endpoints = endpoints(&server, Some(clients));
        let c = Client::new(PROJECT, dev(), number, Err(&unused), &endpoints).expect("a client");
        let declared = [(
            Key::Marked(String::from("laptop/backup")),
            Known::Now(declared_bucket()),
        )];
        let listing = HostBucket::list(&c, &declared).await.expect("a list");
        listings.push(listing);
    }
    let [stated, other] = &listings[..] else {
        unreachable!("a listing of each number")
    };
    let state = BucketState {
        members: vec![String::from("principal://p/subject/laptop-backup")],
        ..declared_bucket()
    };
    let id = String::from("acme-infra-dev-laptop-backup");
    assert_eq!(
        listed(stated),
        (vec![(marked("laptop/backup"), id, state)], vec![], vec![])
    );
    assert!(other.held.is_empty());
    assert!(matches!(
        &other.failed[..],
        [(key, Failure::Refused(Refusal::Number { stated: 456, .. }))] if *key == marked("laptop/backup")
    ));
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
    let listing = Pool::list(&c, &[]).await.expect("pools");
    assert_eq!(keys(&listing), (vec![marked("locket-dev")], vec![]));
    let listing = PoolProvider::list(&c, &[]).await.expect("providers");
    assert_eq!(keys(&listing), (vec![marked("forge/backup")], vec![]));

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

// A project whose pools the deploy identity may not list fails its pool and what comes after
// it, the providers and the hosts' buckets, alone: its network, address, firewall rule,
// schedule and instance plan as they would, and so does a zone's record of the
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
    let changes = changes(&plan);
    let refused =
        |(_, change): &&(String, Change)| matches!(change, Change::Failed(Failure::Refused(_)));
    let failed: Vec<&str> = (changes.iter().filter(refused))
        .map(|(address, _)| address.as_str())
        .collect();
    let after = [
        "pool/locket-dev",
        "provider/forge/backup",
        "host_bucket/forge/backup",
    ];
    assert_eq!(failed, after.map(in_project));
    let planned: Vec<_> = (changes.iter())
        .filter(|entry| !refused(entry))
        .cloned()
        .collect();
    let record = entry(
        "cloudflare/012.dev/dns_record/A/forge.012.dev",
        Change::Create,
    );
    let expected: Vec<_> = [record].into_iter().chain(planned_alone()).collect();
    assert_eq!(planned, expected);
    assert_eq!(notes(&plan), NOTES);
}
