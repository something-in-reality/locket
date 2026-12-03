//! The Google Cloud kinds against Compute Engine, Cloud Storage and IAM served on loopback, each
//! exchange as the APIs' references state it: each kind's list read into `Held`, its create,
//! update and delete as requests, the mark's filtering, and the plan of a project.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::File;
use std::io::Write as _;

use declaration::google_cloud::{Architecture, Port, Protocol};
use expect_test::expect;
use futures_util::future::LocalBoxFuture;
use google_cloud_auth::credentials::anonymous;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::engine::{Accounts, Held, Kind, Known, Listing, observe, plan, render};
use crate::google_cloud::{BootImage, Images};
use crate::locket;

/// The Google Cloud project of the tests.
const PROJECT: &str = "acme-infra";

/// The digest of the image every host boots in the tests.
const DIGEST: &str = "0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb";

/// The digest of an image of the same architecture the project kept before.
const OLDER: &str = "1b2n8wqpamqvbxd2fbm1nh0yzynvl2fc";

/// The digest of an image of another architecture the project keeps.
const OTHER: &str = "9x2n8wqpamqvbxd2fbm1nh0yzynvl2fd";

/// The locket of the tests' cloud hosts, `dev`, of a chain with `ops`.
fn dev() -> Locket {
    Locket {
        name: String::from("dev"),
        id: String::from("8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34"),
        chain: BTreeSet::from([ops().id]),
    }
}

/// Another locket of `dev`'s chain in the tests' project, `ops`.
fn ops() -> Locket {
    Locket {
        name: String::from("ops"),
        id: String::from("ybndrfg8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1u"),
        chain: BTreeSet::from([String::from(
            "8ejkmcpqxot1uwisza345h769ybndrfg8ejkmcpqxot1uwisza34",
        )]),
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

/// The source of every host's disks: the image of `digest`, which this machine gives unless
/// `unavailable` says why not, or which fails to evaluate with `failed`; its disk and the
/// credential's volume, each written to a new temporary file on each call; and the count of the
/// disks it gave.
struct Disks {
    digest: &'static str,
    unavailable: Option<&'static str>,
    failed: Option<Failure>,
    given: std::cell::Cell<u32>,
}

impl Disks {
    /// The source of an image of `digest` this machine gives.
    fn of(digest: &'static str) -> Disks {
        Disks {
            digest,
            unavailable: None,
            failed: None,
            given: std::cell::Cell::new(0),
        }
    }
}

/// Returns a new temporary file holding `bytes`.
fn file(bytes: &[u8]) -> Call<File> {
    let mut file = tempfile::tempfile().expect("a temporary file");
    file.write_all(bytes).expect("its bytes");
    Ok(file)
}

impl Images for Disks {
    fn image<'a>(&'a self, _: &'a str) -> LocalBoxFuture<'a, Call<BootImage>> {
        Box::pin(async move {
            if let Some(failed) = &self.failed {
                return Err(failed.clone());
            }
            Ok(BootImage {
                digest: self.digest.to_owned(),
                unavailable: self.unavailable.map(str::to_owned),
            })
        })
    }

    fn disk<'a>(&'a self, _: &'a str) -> LocalBoxFuture<'a, Call<File>> {
        self.given.set(self.given.get() + 1);
        Box::pin(async move { file(b"a GPT disk") })
    }

    fn volume<'a>(&'a self, _: &'a str) -> LocalBoxFuture<'a, Call<File>> {
        Box::pin(async move { file(b"a FAT volume") })
    }
}

/// The client of `dev`'s objects in the project against `server`, with no credentials.
fn client<'a>(server: &MockServer, images: Option<&'a dyn Images>) -> Client<'a> {
    client_of(server, dev(), images)
}

/// The client of `locket`'s objects in the project against `server`, with no credentials.
fn client_of<'a>(
    server: &MockServer,
    locket: Locket,
    images: Option<&'a dyn Images>,
) -> Client<'a> {
    let storage = format!("{}/", server.uri());
    Client::at(
        PROJECT,
        locket,
        anonymous::Builder::new().build(),
        (&server.uri(), &storage, &storage),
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
        store: false,
    }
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
        "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64", "autoDelete": true }],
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
    instance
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

/// The bucket the creation of `forge` stages in, labelled `dev`'s and `forge`'s.
fn held_bucket() -> Json {
    json!([{ "name": "acme-infra-dev-forge",
             "labels": { "locket-cluster": dev().id, "locket-host": "forge" } }])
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

/// Mounts what the project answers to each read of its images and of its buckets during a
/// creation: each of `images` answered as many times as it states, in order, and likewise each
/// of `buckets`; the last of each answers every read after.
async fn serve_held(server: &MockServer, images: &[(Json, u64)], buckets: &[(Json, u64)]) {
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
    for (index, (held, times)) in buckets.iter().enumerate() {
        let mock = Mock::given(method("GET"))
            .and(path("/storage/v1/b"))
            .and(query_param("prefix", "acme-infra-dev-"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": held })));
        let mock = if index + 1 < buckets.len() {
            mock.up_to_n_times(*times)
        } else {
            mock
        };
        mock.expect(*times).mount(server).await;
    }
}

/// Mounts the deletion of what the creation of `forge` staged: its volume's image `dev-forge`,
/// expected `images` times, and its upload and bucket, expected `buckets` times.
async fn serve_unstage(server: &MockServer, images: u64, buckets: u64) {
    Mock::given(method("DELETE"))
        .and(path(compute("global/images/dev-forge")))
        .respond_with(done())
        .expect(images)
        .mount(server)
        .await;
    for deleted in [
        "/storage/v1/b/acme-infra-dev-forge/o/disk.tar.gz",
        "/storage/v1/b/acme-infra-dev-forge",
    ] {
        Mock::given(method("DELETE"))
            .and(path(deleted))
            .respond_with(ResponseTemplate::new(204))
            .expect(buckets)
            .mount(server)
            .await;
    }
}

/// Mounts the creation of a bucket `acme-infra-dev-forge`, labelled `dev`'s and `forge`'s, and
/// an upload to it, each expected `times`.
async fn serve_upload(server: &MockServer, times: u64) {
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(body_partial_json(json!({
            "name": "acme-infra-dev-forge", "location": "us-central1",
            "labels": { "locket-cluster": dev().id, "locket-host": "forge" },
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true } },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "acme-infra-dev-forge",
        })))
        .expect(times)
        .mount(server)
        .await;
    let session = format!("{}/upload/session/1", server.uri());
    Mock::given(method("POST"))
        .and(path("/upload/storage/v1/b/acme-infra-dev-forge/o"))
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

/// Mounts the import of the volume `dev-forge`, the creation of the instance from the image of
/// [`DIGEST`] and the volume, each marked `dev`'s, and the instance's read.
async fn serve_instance(server: &MockServer) {
    let ours = mark(&dev());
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
                {
                    "boot": true, "autoDelete": true,
                    "initializeParams": {
                        "diskName": "dev-forge", "description": ours, "diskSizeGb": "100",
                        "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
                        "sourceImage": format!("projects/acme-infra/global/images/dev-{DIGEST}"),
                    },
                },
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
    let c = client(&server, None);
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
    let c = client(&server, None);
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
    let c = client(&server, None);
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
    }
}

// An instance lists with its zone, machine type, boot disk, architecture, status and account,
// a starting one as running; an instance group's is a note; a zone, an architecture or a smaller
// disk needs a new instance, a larger one only grows it.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_listed_and_replaced_as_compute_allows() {
    let server = MockServer::start().await;
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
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
    let c = client(&server, None);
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
        Some("deletes its disks")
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
        effect(|state| state.status = String::from("TERMINATED")),
        None
    );
}

// A creation of an instance of an image the project keeps stages the host's volume alone and
// creates the instance on the locket's network and the host's address.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_created_from_the_kept_image() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let kept = held_image(&format!("dev-{DIGEST}"), "ARM64");
    serve_held(
        &server,
        &[(json!([kept]), 2), (json!([kept, held_volume("forge")]), 1)],
        &[(json!([]), 1), (held_bucket(), 1)],
    )
    .await;
    serve_unstage(&server, 1, 1).await;
    serve_upload(&server, 1).await;
    serve_instance(&server).await;
    let disks: &'static Disks = Box::leak(Box::new(Disks::of(DIGEST)));
    let c = client(&server, Some(disks));
    let desired = instance_state("c4a-standard-4", 100);
    let created = Instance::create(&c, &Key::Marked(String::from("forge")), &desired)
        .await
        .expect("created");
    assert_eq!(created.id, "us-central1-a/dev-forge");
    assert_eq!(created.state, desired);
    assert_eq!(disks.given.get(), 0);
}

// A machine type is set with the instance stopped, then it is started; a larger disk is resized
// in place first; a held instance not running is started; a deletion of one Compute does not
// hold is absent.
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
    let c = client(&server, None);
    let held = Held::<Instance> {
        key: Key::Marked(String::from("forge")),
        id: String::from("us-central1-a/dev-forge"),
        state: instance_state("c4a-standard-4", 100),
    };
    let desired = InstanceState {
        machine_type: String::from("c4a-standard-8"),
        disk_gb: 200,
        ..held.state.clone()
    };
    let updated = Instance::update(&c, &held, &desired)
        .await
        .expect("updated");
    assert_eq!(updated.state.machine_type, "c4a-standard-8");
    let order: Vec<String> = requests(&server)
        .await
        .iter()
        .map(|request| request.rsplit('/').next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(
        order,
        ["resize", "stop", "setMachineType", "start", "dev-forge"]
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

// An object marked by a locket outside the chain fails the list, naming it, so nothing in the
// project changes.
#[tokio::test(flavor = "multi_thread")]
async fn another_lockets_object_fails_the_list() {
    let server = MockServer::start().await;
    serve(
        &server,
        &compute("global/firewalls"),
        json!({ "items": [held_firewall("x-forge", Some("locket someone-else"))] }),
    )
    .await;
    let failure = Firewall::list(&client(&server, None), &[]).await;
    assert!(
        matches!(failure, Err(Failure::Refused(ref why)) if why.contains("someone-else")),
        "{failure:?}"
    );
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
// address read, no leftover staging found, the image's disk archived into a new bucket of its
// region, labelled the locket's, by a resumable upload and imported as an ARM64, UEFI and gVNIC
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
        &[(json!([]), 1), (held_bucket(), 2)],
    )
    .await;
    serve_unstage(&server, 1, 2).await;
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

    let disks = Disks::of(DIGEST);
    let c = client(&server, Some(&disks));
    let created = Instance::create(
        &c,
        &Key::Marked(String::from("forge")),
        &instance_state("c4a-standard-4", 100),
    )
    .await
    .expect("created");
    assert_eq!(created.id, "us-central1-a/dev-forge");
    assert_eq!(disks.given.get(), 1);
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
        paths[creating + 1..].contains(&format!("DELETE {}", compute("global/images/dev-forge")))
            && paths[creating + 1..]
                .contains(&String::from("DELETE /storage/v1/b/acme-infra-dev-forge")),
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
    let disks = Disks::of(DIGEST);
    let refused = Instance::create(
        &client(&server, Some(&disks)),
        &Key::Marked(String::from("forge")),
        &instance_state("c4a-standard-4", 100),
    )
    .await;
    assert_eq!(
        refused.map(|held| held.id),
        Err(Failure::Refused(String::from(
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
    serve_held(&server, &[(json!([]), 4)], &[(json!([]), 3)]).await;
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .respond_with(error(
            409,
            "Your previous request to create the named bucket succeeded",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let disks = Disks::of(DIGEST);
    let failed = Instance::create(
        &client(&server, Some(&disks)),
        &Key::Marked(String::from("forge")),
        &instance_state("c4a-standard-4", 100),
    )
    .await;
    assert_eq!(
        failed.map(|held| held.id),
        Err(Failure::Refused(String::from(
            "failed to create bucket `acme-infra-dev-forge`: 409: Your previous request to \
             create the named bucket succeeded"
        )))
    );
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
    let held = Held::<Instance> {
        key: Key::Marked(String::from("forge")),
        id: String::from("us-central1-a/dev-forge"),
        state: instance_state("c4a-standard-4", 100),
    };
    let desired = InstanceState {
        service_account: Some(store_email()),
        ..held.state.clone()
    };
    Instance::update(&client(&server, None), &held, &desired)
        .await
        .expect("updated");
    let order: Vec<String> = requests(&server)
        .await
        .iter()
        .map(|request| request.rsplit('/').next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(order, ["stop", "setServiceAccount", "start", "dev-forge"]);
}

// A list fails each declared instance the project does not hold when this machine cannot give
// its image and the locket keeps none of it, so the plan refuses it before anything is made; an
// image the locket keeps, or one this machine gives, fails nothing, and an image that fails to
// evaluate fails the instance with the source's failure. Another locket's image of the same
// digest is not the locket's.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_whose_image_cannot_be_given_fails_the_list() {
    let why = "nix on this machine builds no aarch64-linux; run `deploy` on a machine that builds \
               aarch64-linux, or give this one a builder for it";
    let evaluation = Failure::Unknown(String::from("failed to connect to the local nix daemon"));
    let refused = Failure::Refused(format!(
        "cannot give the image of host `new`: project `acme-infra` keeps no `dev-{OTHER}` of \
         locket `dev`, and {why}"
    ));
    let declared: Vec<(Key, Known<InstanceState>)> = ["new", "forge"]
        .into_iter()
        .map(|host| {
            let state = instance_state("c4a-standard-4", 100);
            (Key::Marked(host.to_owned()), Known::Now(state))
        })
        .collect();
    for (digest, unavailable, failed, expected) in [
        (OTHER, Some(why), None, Some(&refused)),
        (DIGEST, Some(why), None, None),
        (OTHER, None, None, None),
        (DIGEST, None, Some(evaluation.clone()), Some(&evaluation)),
    ] {
        let server = MockServer::start().await;
        serve(
            &server,
            &compute("aggregated/instances"),
            json!({ "items": { "zones/us-central1-a": { "instances": [
                held_named("dev-forge", Some(&mark(&dev()))),
            ] } } }),
        )
        .await;
        serve(
            &server,
            &compute("global/images"),
            json!({ "items": [
                held_image(&format!("dev-{DIGEST}"), "ARM64"),
                { "name": format!("ops-{OTHER}"), "description": mark(&ops()) },
            ] }),
        )
        .await;
        let disks = Disks {
            unavailable,
            failed,
            ..Disks::of(digest)
        };
        let listing = Instance::list(&client(&server, Some(&disks)), &declared)
            .await
            .expect("a list");
        let expected: Vec<(Key, Failure)> = expected
            .map(|failure| (Key::Marked(String::from("new")), failure.clone()))
            .into_iter()
            .collect();
        assert_eq!(listing.failed, expected, "{digest} {unavailable:?}");
    }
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
        &client(&server, None),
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

// An upload resumes from where Cloud Storage says it holds the bytes to.
#[tokio::test(flavor = "multi_thread")]
async fn an_upload_resumes_from_what_storage_holds() {
    const CHUNK: u64 = 8 << 20;
    let server = MockServer::start().await;
    let session = format!("{}/upload/session/2", server.uri());
    Mock::given(method("POST"))
        .and(path("/upload/storage/v1/b/bucket/o"))
        .respond_with(ResponseTemplate::new(200).insert_header("location", session.as_str()))
        .expect(1)
        .mount(&server)
        .await;
    let length = CHUNK + 10;
    let first = format!("bytes 0-{}/{length}", CHUNK - 1);
    Mock::given(method("PUT"))
        .and(path("/upload/session/2"))
        .and(header("content-range", first.as_str()))
        .respond_with(
            ResponseTemplate::new(308).insert_header("range", format!("bytes=0-{}", CHUNK - 1)),
        )
        .expect(1)
        .mount(&server)
        .await;
    let last = format!("bytes {CHUNK}-{}/{length}", length - 1);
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

/// Mounts the lists of the project, which holds the objects of two lockets, `dev` and `ops`, of
/// one chain, and of none: networks, of which `legacy` is custom-mode with a subnet; `dev`'s
/// host `forge`'s address, firewall rule and instance, of the machine type
/// `c4a-standard-2`; disks, one used and one not; images, `dev`'s kept image and what an
/// interrupted creation of its host `old` staged; buckets, `dev`'s in `EUROPE-WEST4` with soft
/// delete of 7 days, `ops`'s, and the staging of `old`; service accounts, `ops`'s and the
/// project's own; and what Google made for itself.
async fn serve_lists(server: &MockServer) {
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
                { "name": "dev-forge", "description": ours,
                  "users": ["zones/us-central1-a/instances/dev-forge"] },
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
            String::from("/storage/v1/b"),
            json!({ "items": [
                { "name": "acme-infra-dev", "location": "EUROPE-WEST4",
                  "labels": { "locket-cluster": dev().id },
                  "softDeletePolicy": { "retentionDurationSeconds": "604800" } },
                { "name": "acme-infra-dev-old",
                  "labels": { "locket-cluster": dev().id, "locket-host": "old" } },
                { "name": "acme-infra-ops", "labels": { "locket-cluster": ops().id } },
                { "name": "acme-infra-locket-mail" },
            ] }),
        ),
        (
            format!("/v1/projects/{PROJECT}/serviceAccounts"),
            json!({ "accounts": [
                { "email": format!("ops-store@{PROJECT}.iam.gserviceaccount.com"),
                  "description": theirs },
                { "email": format!("deploy@{PROJECT}.iam.gserviceaccount.com") },
            ] }),
        ),
        (
            String::from("/storage/v1/b/acme-infra-dev/iam"),
            json!({ "bindings": [{ "role": "roles/storage.objectUser",
                                   "members": [format!("serviceAccount:{}", store_email())] }] }),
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
    let c = client(&server, None);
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
                "note `acme-infra-dev` is the locket's bucket, which deploy never removes",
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
        "/storage/v1/b/acme-infra-locket-mail/o",
        json!({ "items": [{ "name": "disk.raw", "generation": "7" }] }),
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path("/storage/v1/b/acme-infra-locket-mail/o/disk.raw"))
        .and(query_param("generation", "7"))
        .respond_with(ResponseTemplate::new(204))
        .expect(1)
        .mount(&server)
        .await;
    for at in [
        "/storage/v1/b/acme-infra-locket-mail",
        "/storage/v1/b/acme-infra-dev-old/o/disk.tar.gz",
        "/storage/v1/b/acme-infra-dev-old",
    ] {
        Mock::given(method("DELETE"))
            .and(path(at))
            .respond_with(ResponseTemplate::new(204))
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
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .and(query_param("prefix", "acme-infra-dev-"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": [
            { "name": "acme-infra-dev-old",
              "labels": { "locket-cluster": dev().id, "locket-host": "old" } },
        ] })))
        .expect(1)
        .mount(&server)
        .await;
    let c = client(&server, None);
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
        state: BucketState {
            location: String::from("US"),
            soft_delete: None,
            members: Vec::new(),
        },
    };
    Bucket::delete(&c, &bucket).await.expect("deleted");
    let staging = Held::<Staging> {
        key: Key::Marked(String::from("old")),
        id: String::from("old"),
        state: StagingState::default(),
    };
    Staging::delete(&c, &staging).await.expect("deleted");
}

/// The bucket of `dev` in the project, as it is declared with the store host `forge`.
fn declared_bucket() -> BucketState {
    BucketState {
        location: String::from("US-CENTRAL1"),
        soft_delete: Some(90 * 24 * 60 * 60),
        members: vec![format!("serviceAccount:{}", store_email())],
    }
}

/// Mounts the bucket `acme-infra-dev` as Cloud Storage answers it, with soft delete of
/// `retention` seconds.
async fn serve_bucket(server: &MockServer, retention: &str) {
    serve(
        server,
        "/storage/v1/b/acme-infra-dev",
        json!({
            "kind": "storage#bucket", "name": "acme-infra-dev", "location": "US-CENTRAL1",
            "labels": { "locket-cluster": dev().id },
            "softDeletePolicy": { "retentionDurationSeconds": retention },
        }),
    )
    .await;
}

// The service account is created marked the locket's; the bucket is created in its region,
// marked the locket's, private, with soft delete of 90 days and aborting incomplete uploads,
// and its role is set to its members beside the policy's other bindings.
#[tokio::test(flavor = "multi_thread")]
async fn the_bucket_and_its_service_account_are_created() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(format!("/v1/projects/{PROJECT}/serviceAccounts")))
        .and(body_partial_json(json!({
            "accountId": "dev-store",
            "serviceAccount": { "description": mark(&dev()) },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "email": store_email() })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(body_partial_json(json!({
            "name": "acme-infra-dev", "location": "US-CENTRAL1",
            "labels": { "locket-cluster": dev().id },
            "iamConfiguration": {
                "uniformBucketLevelAccess": { "enabled": true },
                "publicAccessPrevention": "enforced",
            },
            "softDeletePolicy": { "retentionDurationSeconds": "7776000" },
            "lifecycle": { "rule": [{ "action": { "type": "AbortIncompleteMultipartUpload" } }] },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": "acme-infra-dev" })))
        .expect(1)
        .mount(&server)
        .await;
    let owner = json!({ "role": "roles/storage.legacyBucketOwner",
                        "members": ["projectOwner:acme-infra"] });
    let member = format!("serviceAccount:{}", store_email());
    let role = json!({ "role": "roles/storage.objectUser", "members": [member] });
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "storage#policy", "etag": "CAE=", "bindings": [owner],
        })))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .and(body_partial_json(
            json!({ "etag": "CAE=", "bindings": [owner, role] }),
        ))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "bindings": [owner, role] })),
        )
        .expect(1)
        .mount(&server)
        .await;
    serve(
        &server,
        "/storage/v1/b/acme-infra-dev/iam",
        json!({ "kind": "storage#policy", "etag": "CAF=", "bindings": [owner, role] }),
    )
    .await;
    serve_bucket(&server, "7776000").await;
    let c = client(&server, None);
    let account = ServiceAccount::create(&c, &Key::Marked(String::from("dev-store")), &())
        .await
        .expect("created");
    assert_eq!(account.id, store_email());
    let bucket = Bucket::create(
        &c,
        &Key::Marked(String::from("acme-infra-dev")),
        &declared_bucket(),
    )
    .await
    .expect("created");
    assert_eq!(bucket.state, declared_bucket());
}

// A bucket whose soft delete differs is patched to the declared retention, and its role is left
// as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_buckets_soft_delete_is_patched_alone() {
    let server = MockServer::start().await;
    operation(
        &server,
        "PATCH",
        "/storage/v1/b/acme-infra-dev",
        json!({ "softDeletePolicy": { "retentionDurationSeconds": "7776000" } }),
    )
    .await;
    serve_bucket(&server, "7776000").await;
    serve(
        &server,
        "/storage/v1/b/acme-infra-dev/iam",
        json!({ "bindings": [{ "role": "roles/storage.objectUser",
                               "members": [format!("serviceAccount:{}", store_email())] }] }),
    )
    .await;
    let held = Held::<Bucket> {
        key: Key::Marked(String::from("acme-infra-dev")),
        id: String::from("acme-infra-dev"),
        state: BucketState {
            soft_delete: Some(604_800),
            ..declared_bucket()
        },
    };
    let updated = Bucket::update(&client(&server, None), &held, &declared_bucket())
        .await
        .expect("updated");
    assert_eq!(updated.state, declared_bucket());
    assert_eq!(
        requests(&server).await,
        [
            "PATCH /storage/v1/b/acme-infra-dev",
            "GET /storage/v1/b/acme-infra-dev",
            "GET /storage/v1/b/acme-infra-dev/iam",
        ]
    );
}

// A firewall rule's allowed entries are each port's `<protocol>:<ports>`, sorted.
#[test]
fn ports_are_allowed_as_compute_reads_them() {
    let range: Port = "60000-61000/udp".parse().expect("a range");
    let tcp: Port = "443/tcp".parse().expect("a port");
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

// The project's plan against what it holds, with `forge` a store host: the service account is
// created; the bucket's soft delete is updated and its location, which only its creation sets,
// agrees; the instance's machine type and service account are set, stopping it; what agrees is
// unchanged; and every object of no mark and the staging are deleted, in the reverse of the
// kinds' order. Google's objects, and the objects of `ops`, are left.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_plans_against_what_it_holds() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let host = locket::Host {
        cloud: Some(Host {
            store: true,
            ..forge()
        }),
        ..locket::Host::default()
    };
    let locket = locket::Locket {
        owner: dev(),
        records: BTreeMap::new(),
        hosts: BTreeMap::from([("forge".parse().expect("a name"), host)]),
    };
    let mut accounts = Accounts::new(Some(locket));
    accounts
        .add::<GoogleCloud>(PROJECT, Project {}, Ok(client(&server, None)))
        .expect("the account");
    let plan = plan(&accounts, &observe(&accounts).await);
    expect![[r#"
        google-cloud/acme-infra/service_account/dev-store create
        google-cloud/acme-infra/bucket/acme-infra-dev update softDelete: 604800 -> 7776000
        google-cloud/acme-infra/instance/forge update machineType: c4a-standard-2 -> c4a-standard-4, serviceAccount: none -> dev-store@acme-infra.iam.gserviceaccount.com (stops and starts the instance)
        google-cloud/acme-infra/staging/old delete
        google-cloud/acme-infra/image/undeclared/debian-custom delete
        google-cloud/acme-infra/disk/undeclared/us-central1-a/old-data delete
        google-cloud/acme-infra/instance/undeclared/us-central1-a/locket-build delete (deletes its disks)
        google-cloud/acme-infra/bucket/undeclared/acme-infra-locket-mail delete
        google-cloud/acme-infra/address/undeclared/us-central1/locket-forge delete
        google-cloud/acme-infra/subnetwork/undeclared/us-central1/legacy-a delete
        google-cloud/acme-infra/network/undeclared/default delete
        google-cloud/acme-infra/network/undeclared/legacy delete
        note google-cloud/acme-infra firewall: `gke-web-all` is made by Google
        note google-cloud/acme-infra instance: `pool-a1b2` is made by Google
        note google-cloud/acme-infra image: `dataproc-image` is made by Google
    "#]].assert_eq(&render(&plan));
}
