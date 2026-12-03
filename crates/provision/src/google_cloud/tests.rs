//! The Google Cloud provider against Compute Engine and Cloud Storage served on loopback, each
//! exchange as the APIs' references state it: a request the client repeats, skips or changes
//! fails its mock's expectation.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::Write as _;

use expect_test::expect;
use futures_util::future::LocalBoxFuture;
use google_cloud_auth::credentials::anonymous;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, header, method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::bucket::unseen_account;
use super::*;
use crate::fixtures::{PROJECT, compute, declared, dev, done, mark, ops};
use crate::plan::{Change, Held, Plan};
use crate::resource::{Provider as ResourceProvider, Resource};
use crate::{Declared, Source, Subject};

/// The digest of the image every host boots in the tests.
const DIGEST: &str = "0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb";

/// The digest of an image of the same architecture the project kept before.
const OLDER: &str = "1b2n8wqpamqvbxd2fbm1nh0yzynvl2fc";

/// The digest of an image of another architecture the project keeps.
const OTHER: &str = "9x2n8wqpamqvbxd2fbm1nh0yzynvl2fd";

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
        snapshots: None,
        restore: None,
    }
}

/// An error answer of Compute or Cloud Storage, of `status` with `message`.
fn error(status: u16, message: &str) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_json(json!({
        "error": { "code": status, "message": message, "errors": [{ "message": message }] },
    }))
}

/// The link Compute gives to the disk `name` in `us-central1-a`.
fn disk_link(name: &str) -> String {
    format!(
        "https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a/disks/{name}"
    )
}

/// The link Compute gives to the resource policy `name` in `us-central1`.
fn policy_link(name: &str) -> String {
    format!(
        "https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1/resourcePolicies/{name}"
    )
}

/// The disk `dev-forge` as Compute answers it, under the schedules `policies`, made from
/// `snapshot` when given.
fn held_disk(policies: &[&str], snapshot: Option<&str>) -> Json {
    let policies: Vec<String> = policies.iter().map(|name| policy_link(name)).collect();
    json!({
        "name": "dev-forge", "selfLink": disk_link("dev-forge"),
        "users": ["zones/us-central1-a/instances/dev-forge"],
        "resourcePolicies": policies,
        "sourceSnapshot": snapshot.map(|name| format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/global/snapshots/{name}")),
    })
}

/// Mounts the read of the disk `dev-forge` as `held`, expected once.
async fn serve_disk(server: &MockServer, held: Json) {
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/disks/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(held))
        .expect(1)
        .mount(server)
        .await;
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

// A host declares its address in its region, a firewall rule of its ports sorted, tagged with
// its instance's name `<locket>-<host>`, and its instance; the locket's network goes with its
// hosts. Each is keyed by the host it is of.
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
            "google-cloud/acme-infra/network {\"autoCreateSubnetworks\":true,\"mtu\":1500}",
            "google-cloud/acme-infra/address/us-central1/forge \
             {\"addressType\":\"EXTERNAL\",\"networkTier\":\"PREMIUM\"}",
            "google-cloud/acme-infra/firewall/forge \
             {\"allowed\":[\"tcp:443\",\"udp:23566\",\"udp:443\"],\"sourceRanges\":[\"0.0.0.0/0\"],\
             \"targetTags\":[\"dev-forge\"]}",
            "google-cloud/acme-infra/instance/forge \
             {\"architecture\":\"ARM64\",\"diskSizeGb\":100,\"machineType\":\"c4a-standard-4\",\
             \"resourcePolicies\":[],\"serviceAccount\":null,\"status\":\"RUNNING\",\
             \"zone\":\"us-central1-a\"}",
        ]
    );
    assert!(declared(Vec::new()).resources().is_empty());
}

// A host names a declared project; its locket's name starts with a lower-case letter, as a
// Compute name does; and each name of its objects, the longest its volume's disk, its kept image
// and its staging bucket, fits in 63 characters.
#[test]
fn a_host_names_a_declared_project_and_names_compute_takes() {
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        text: "number = 123456789012",
    };
    let other = Host {
        project: String::from("other-project"),
        ..forge()
    };
    let refused = Declared::new([project.clone()])
        .expect("the project")
        .with_hosts(&dev(), [other])
        .expect_err("an unknown project");
    assert_eq!(
        refused.to_string(),
        "unknown project `other-project` of host `forge`"
    );
    let named = |locket: &str, host: &str| {
        let locket = Locket {
            name: locket.to_owned(),
            ..dev()
        };
        let host = Host {
            name: host.to_owned(),
            ..forge()
        };
        Declared::new([project.clone()])
            .expect("the project")
            .with_hosts(&locket, [host])
            .map(drop)
            .map_err(|refused| refused.to_string())
    };
    // The staging bucket `acme-infra-dev-<host>` is the longest name of a host of 48
    // characters, 63, and one longer is refused.
    let longest = "h".repeat(49);
    assert_eq!(named("dev", &longest[1..]), Ok(()));
    assert_eq!(
        named("dev", &longest),
        Err(format!(
            "invalid cloud host `{longest}` of locket `dev` in project `acme-infra`: its \
             staging bucket `acme-infra-dev-{longest}` is longer than 63 characters"
        ))
    );
    assert_eq!(
        named("dev", "forge-volume"),
        Err(String::from(
            "invalid cloud host `forge-volume` of locket `dev`: its boot disk \
             `dev-forge-volume` is the name of the volume's disk of a host `forge`"
        ))
    );
    let locket = "c".repeat(31);
    assert!(
        named(&locket, "forge").is_err(),
        "a locket of 31 characters keeps no image of a 63-character name"
    );
    assert_eq!(
        named("012", "forge"),
        Err(String::from(
            "invalid locket `012` of cloud host `forge`: Compute Engine names its objects \
             `012-…`, and a name starts with a lower-case letter"
        ))
    );
    let file = Source {
        text: "extra = true",
        ..project
    };
    assert!(Declared::new([file]).is_err());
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
            host: String::from("forge"),
        }),
    };
    let mut fields = declaration.resources()[&resource].clone();
    fields.extend(serde_json::from_value::<Fields<Json>>(changed).expect("fields"));
    let held = Listed {
        kind: resource.kind.clone(),
        id: String::from("us-central1-a/dev-forge"),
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

// Without the locket's hosts, a project is not read; with them, its token is opened.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_is_read_only_with_the_lockets_hosts() {
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        text: "number = 123456789012",
    };
    let token = |_| Ok::<_, std::io::Error>(String::from("{}").into());
    let unread = Declared::new([project]).expect("the project");
    let plan = unread.open(token, None).plan().await;
    assert_eq!(
        plan.unread(),
        [(
            Subject::Provider(ResourceProvider::GoogleCloud),
            Failure::Refused(String::from(
                "not read: its resources derive from the locket's hosts"
            ))
        )]
    );
    let plan = declared(vec![forge()]).open(token, None).plan().await;
    assert!(
        matches!(
            plan.unread(),
            [(provider, Failure::Refused(_))]
                if *provider == Subject::Provider(ResourceProvider::GoogleCloud)
        ),
        "{plan:?}"
    );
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

/// Mounts the lists of the project, which holds the objects of two lockets, `dev` and `ops`,
/// each with its network, its host `forge`'s address, firewall rule and instance, and a kept
/// image; what an interrupted creation of `dev`'s host `old` left, its volume's image and its
/// bucket, and of its host `gone` a bucket; a bucket an interrupted creation of `ops`'s host
/// `forge` left; an instance `dev-ops-forge` of `ops`, whose name `dev`'s own would also take;
/// the objects locket made before it marked them, `locket`, `locket-forge` and
/// `locket-build`; and the owner's own.
async fn serve_lists(server: &MockServer) {
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    let (ours, theirs) = (Some(ours.as_str()), Some(theirs.as_str()));
    Mock::given(method("GET"))
        .and(path(compute("global/networks")))
        .respond_with(answer(json!({
            "kind": "compute#networkList",
            "items": [
                { "name": "default", "autoCreateSubnetworks": true, "mtu": 1460 },
                { "name": "locket", "autoCreateSubnetworks": true, "mtu": 1500 },
                { "name": "dev", "description": ours, "autoCreateSubnetworks": true, "mtu": 1500 },
                { "name": "ops", "description": theirs, "autoCreateSubnetworks": true,
                  "mtu": 1500 },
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
                    held_address("dev-forge", ours),
                    held_address("ops-forge", theirs),
                    held_address("locket-forge", None),
                    held_address("website", None),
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
                held_firewall("dev-forge", ours),
                held_firewall("ops-forge", theirs),
                held_firewall("locket-forge", None),
                { "name": "default-allow-ssh", "allowed": [{ "IPProtocol": "tcp", "ports": ["22"] }] },
                { "name": "gke-web-all", "allowed": [{ "IPProtocol": "tcp" }] },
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
                    held_named("dev-forge", ours),
                    held_named("ops-forge", theirs),
                    held_named("dev-ops-forge", theirs),
                    held_named("locket-build", None),
                    { "name": "owners-vm", "status": "RUNNING" },
                    { "name": "pool-a1b2", "status": "RUNNING",
                      "metadata": { "items": [{ "key": "created-by", "value": "pool" }] } },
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
                { "name": "dev-old", "description": ours, "labels": { "locket-host": "old" } },
                { "name": format!("dev-{DIGEST}"), "description": ours, "architecture": "ARM64",
                  "status": "READY" },
                { "name": format!("ops-{DIGEST}"), "description": theirs, "architecture": "ARM64",
                  "status": "READY" },
                { "name": "locket-old" },
                { "name": "debian-custom" },
                { "name": "dataproc-image", "labels": { "goog-dataproc-version": "2" } },
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("aggregated/disks")))
        .respond_with(answer(json!({
            "items": {
                "zones/us-central1-a": { "disks": [
                    held_disk(&[], None),
                    { "name": "old-data", "zone": "us-central1-a" },
                ] },
            },
        })))
        .expect(1)
        .mount(server)
        .await;
    let schedule = |name: &str, mark: Option<&str>| {
        json!({
            "name": name, "description": mark, "region": "us-central1", "selfLink": policy_link(name),
            "snapshotSchedulePolicy": {
                "schedule": { "hourlySchedule": { "hoursInCycle": 4, "startTime": "00:00" } },
                "retentionPolicy": { "maxRetentionDays": 14, "onSourceDiskDelete": "APPLY_RETENTION_POLICY" },
            },
        })
    };
    Mock::given(method("GET"))
        .and(path(compute("aggregated/resourcePolicies")))
        .respond_with(answer(json!({
            "items": {
                "regions/us-central1": { "resourcePolicies": [
                    schedule("dev-forge", ours),
                    schedule("dev-gone", ours),
                    schedule("dev-old", ours),
                    schedule("ops-forge", theirs),
                    schedule("nightly", None),
                    { "name": "spread", "region": "us-central1",
                      "groupPlacementPolicy": { "availabilityDomainCount": 2 } },
                ] },
            },
        })))
        .expect(1)
        .mount(server)
        .await;
    let snapshot = |name: &str, policy: Option<&str>, time: &str| {
        json!({
            "name": name, "creationTimestamp": time, "sourceDisk": disk_link("dev-forge"),
            "sourceSnapshotSchedulePolicy": policy.map(policy_link),
        })
    };
    Mock::given(method("GET"))
        .and(path(compute("global/snapshots")))
        .respond_with(answer(json!({
            "items": [
                snapshot("dev-forge-us-central1-a-20261203000000-a1", Some("dev-forge"), "2026-12-02T16:00:00.000-08:00"),
                snapshot("dev-forge-us-central1-a-20261203040000-b2", Some("dev-forge"), "2026-12-02T20:00:00.000-08:00"),
                snapshot("dev-gone-us-central1-a-20261201000000-c3", Some("dev-gone"), "2026-11-30T16:00:00.000-08:00"),
                snapshot("by-hand", None, "2026-11-01T00:00:00.000-08:00"),
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    let bucket = |name: &str, locket: &Locket, host: &str| json!({ "name": name, "labels": { "locket-cluster": locket.id, "locket-host": host } });
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .respond_with(answer(json!({
            "kind": "storage#buckets",
            "items": [
                bucket("acme-infra-dev-old", &dev(), "old"),
                bucket("acme-infra-dev-gone", &dev(), "gone"),
                bucket("acme-infra-ops-forge", &ops(), "forge"),
                { "name": "acme-infra-ops", "location": "US-CENTRAL1",
                  "labels": { "locket-cluster": ops().id } },
                { "name": "acme-infra-locket-mail" },
                { "name": "acme-infra-dev-forge-backup", "labels": { "locket-cluster": dev().id,
                  "locket-host": "forge", "locket-bucket": "backup" } },
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/projects/{PROJECT}/serviceAccounts")))
        .respond_with(answer(json!({
            "accounts": [
                { "email": format!("ops-store@{PROJECT}.iam.gserviceaccount.com"),
                  "description": theirs },
                { "email": format!("deploy@{PROJECT}.iam.gserviceaccount.com") },
                { "email": format!("dev-store@{PROJECT}.iam.gserviceaccount.com") },
            ],
        })))
        .expect(1)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-ops/iam"))
        .respond_with(answer(json!({
            "bindings": [{ "role": "roles/storage.objectUser",
                           "members": [format!("serviceAccount:ops-store@{PROJECT}.iam.gserviceaccount.com")] }],
        })))
        .mount(server)
        .await;
    serve_pools(server).await;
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
        json!({ "name": format!("projects/123456789012/locations/global/workloadIdentityPools/{id}"),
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
        json!({ "name": format!("projects/123456789012/locations/global/workloadIdentityPools/locket-dev/providers/{id}"),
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
    Mock::given(method("GET"))
        .and(path(pools(Some("locket-ops"))))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(server)
        .await;
}

/// Returns the lines of what `locket`'s read of the project lists, each listed object's kind,
/// id and fields, and its notes.
async fn listed_by(locket: Locket, scope: &[&Kind]) -> (Vec<String>, Vec<String>) {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let listing = client_of(&server, locket, None)
        .read(scope)
        .await
        .expect("a read");
    let listed = listing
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
    let notes = listing.notes.into_iter().map(|note| note.text).collect();
    (listed, notes)
}

// Two lockets of one chain in one project each read their own objects by the mark each
// carries, not by its name, and leave the other's: `dev` lists its network and its host's
// address, firewall rule and instance, each as the plan compares it, and what its interrupted
// creations staged, an image and a bucket of one host as one; its kept image is not staging.
// Every object of no mark, a disk no instance uses among them, is undeclared, as both lockets
// read it; an object Google made for a service of its own is a note.
#[tokio::test(flavor = "multi_thread")]
async fn each_locket_reads_its_own_objects() {
    let undeclared = [
        "undeclared network default default {}",
        "undeclared network locket locket {}",
        "undeclared address us-central1/locket-forge locket-forge {}",
        "undeclared address us-central1/website website {}",
        "undeclared firewall locket-forge locket-forge {}",
        "undeclared firewall default-allow-ssh default-allow-ssh {}",
        "undeclared resource_policy us-central1/nightly nightly {}",
        "undeclared instance us-central1-a/locket-build locket-build {}",
        "undeclared instance us-central1-a/owners-vm owners-vm {}",
        "undeclared disk us-central1-a/old-data old-data {}",
        "undeclared image locket-old locket-old {}",
        "undeclared image debian-custom debian-custom {}",
        "undeclared bucket acme-infra-locket-mail acme-infra-locket-mail {}",
    ];
    let (listed, notes) = listed_by(dev(), &[]).await;
    let (own, rest): (Vec<String>, Vec<String>) = listed
        .into_iter()
        .partition(|line| !line.starts_with("undeclared "));
    assert_eq!(
        own,
        [
            "network dev {\"autoCreateSubnetworks\":true,\"mtu\":1500}",
            "address/us-central1/forge us-central1/dev-forge \
             {\"address\":\"203.0.113.7\",\"addressType\":\"EXTERNAL\",\"networkTier\":\"PREMIUM\"}",
            "firewall/forge dev-forge \
             {\"allowed\":[\"tcp:443\",\"udp:23566\",\"udp:443\"],\"sourceRanges\":[\"0.0.0.0/0\"],\
             \"targetTags\":[\"dev-forge\"]}",
            "snapshots/old us-central1/dev-old \
             {\"hoursInCycle\":4,\"maxRetentionDays\":14,\"region\":\"us-central1\"}",
            "instance/forge us-central1-a/dev-forge \
             {\"architecture\":\"ARM64\",\"diskSizeGb\":100,\"machineType\":\"c4a-standard-4\",\
             \"resourcePolicies\":[],\"serviceAccount\":null,\"sourceSnapshot\":null,\
             \"status\":\"RUNNING\",\"zone\":\"us-central1-a\"}",
            "pool locket-dev {\"disabled\":false}",
            "provider/forge/backup forge-backup {\"condition\":\"assertion.sub == 'forge-backup'\",\
             \"disabled\":false,\"issuer\":\"https://locket.invalid\",\"jwks\":\"{}\"}",
            "staging/gone gone {\"bucket\":\"acme-infra-dev-gone\",\"image\":null}",
            "staging/old old {\"bucket\":\"acme-infra-dev-old\",\"image\":\"dev-old\"}",
        ]
    );
    assert_eq!(rest, undeclared);
    assert_eq!(
        notes,
        [
            "project `acme-infra` holds `undeclared firewall gke-web-all`, made by Google",
            "project `acme-infra` holds `undeclared image dataproc-image`, made by Google",
            "project `acme-infra` holds `undeclared instance us-central1-a/pool-a1b2`, made by \
             Google",
            "project `acme-infra` holds bucket `acme-infra-dev-forge-backup` of host `forge`, \
             which deploy never removes",
            "project `acme-infra` keeps `snapshots/forge`, which no host declares, until its \
             last snapshot expires; it holds 2 snapshots, the newest \
             `dev-forge-us-central1-a-20261203040000-b2` of 2026-12-02T20:00:00.000-08:00",
            "project `acme-infra` keeps `snapshots/gone`, which no host declares, until its last \
             snapshot expires; it holds 1 snapshot, the newest \
             `dev-gone-us-central1-a-20261201000000-c3` of 2026-11-30T16:00:00.000-08:00",
        ]
    );
    let (listed, _) = listed_by(ops(), &[&Kind::Bucket]).await;
    let (theirs, rest): (Vec<String>, Vec<String>) = listed
        .into_iter()
        .partition(|line| !line.starts_with("undeclared "));
    let theirs: Vec<String> = theirs
        .into_iter()
        .map(|line| line.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(
        theirs,
        [
            "network ops",
            "address/us-central1/forge us-central1/ops-forge",
            "firewall/forge ops-forge",
            "snapshots/forge us-central1/ops-forge",
            "instance/forge us-central1-a/ops-forge",
            "service_account ops-store@acme-infra.iam.gserviceaccount.com",
            "bucket acme-infra-ops",
            "pool locket-ops",
            "staging/forge forge",
        ]
    );
    assert_eq!(rest, undeclared);
}

// An object marked by a locket outside the chain fails the read, named with that locket's id,
// so nothing in the project is changed.
#[tokio::test(flavor = "multi_thread")]
async fn another_lockets_object_fails_the_read() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let stranger = Locket {
        chain: BTreeSet::new(),
        ..dev()
    };
    let refused = client_of(&server, stranger, None)
        .read(&[])
        .await
        .expect_err("a foreign object");
    let Failure::Refused(message) = refused else {
        panic!("not refused: {refused:?}");
    };
    assert!(
        message.starts_with("project `acme-infra` holds objects of lockets outside this chain:"),
        "{message}"
    );
    assert!(
        message.contains(&format!("`network ops` of locket `{}`", ops().id)),
        "{message}"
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
// staging and every undeclared object are removed, each on its own line, in the order they are
// deleted: images and buckets, instances and disks, firewall rules, addresses, then networks.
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
            "google-cloud/acme-infra/network unchanged",
            "google-cloud/acme-infra/address/us-central1/forge unchanged",
            "google-cloud/acme-infra/firewall/forge unchanged",
            "google-cloud/acme-infra/instance/forge unchanged",
            "google-cloud/acme-infra/staging/gone removed",
            "google-cloud/acme-infra/staging/old removed",
            "google-cloud/acme-infra/undeclared image debian-custom removed",
            "google-cloud/acme-infra/undeclared image locket-old removed",
            "google-cloud/acme-infra/undeclared bucket acme-infra-locket-mail removed",
            "google-cloud/acme-infra/undeclared instance us-central1-a/locket-build removed",
            "google-cloud/acme-infra/undeclared instance us-central1-a/owners-vm removed",
            "google-cloud/acme-infra/undeclared disk us-central1-a/old-data removed",
            "google-cloud/acme-infra/snapshots/old removed",
            "google-cloud/acme-infra/undeclared resource_policy us-central1/nightly removed",
            "google-cloud/acme-infra/provider/forge/backup removed",
            "google-cloud/acme-infra/pool removed",
            "google-cloud/acme-infra/undeclared firewall default-allow-ssh removed",
            "google-cloud/acme-infra/undeclared firewall locket-forge removed",
            "google-cloud/acme-infra/undeclared address us-central1/locket-forge removed",
            "google-cloud/acme-infra/undeclared address us-central1/website removed",
            "google-cloud/acme-infra/undeclared network default removed",
            "google-cloud/acme-infra/undeclared network locket removed",
        ]
    );
}

/// Mounts the machine type `c4a-standard-4` of `architecture`, and the address
/// `dev-forge`.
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

/// The declared fields of the instance of `forge`.
fn instance_fields() -> Fields<Json> {
    resources(&dev(), PROJECT, &[forge()])
        .expect("the resources")
        .into_iter()
        .find(|(kind, _)| matches!(kind, Kind::Instance { .. }))
        .expect("the instance")
        .1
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
    serve_pools(server).await;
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
/// [`DIGEST`] and the volume, each marked `dev`'s, and the instance's read with its disk's.
async fn serve_instance(server: &MockServer) {
    let image = json!({ "sourceImage": format!("projects/acme-infra/global/images/dev-{DIGEST}") });
    serve_instance_from(server, image, held_disk(&[], None)).await;
}

/// Mounts what [`serve_instance`] does, the boot disk made from `boot`, the source it states,
/// and read as `disk`.
async fn serve_instance_from(server: &MockServer, boot: Json, disk: Json) {
    let ours = mark(&dev());
    let mut params = json!({
        "diskName": "dev-forge", "description": ours, "diskSizeGb": "100",
        "diskType": "zones/us-central1-a/diskTypes/hyperdisk-balanced",
    });
    let boot = boot.as_object().expect("an object").clone();
    params.as_object_mut().expect("an object").extend(boot);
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
                    "initializeParams": params,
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
    serve_disk(server, disk).await;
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
    let created = client(&server, Some(&disks))
        .create(
            &Kind::Instance {
                host: String::from("forge"),
            },
            &instance_fields(),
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
    let requests = server.received_requests().await.expect("requests");
    let paths: Vec<String> = requests
        .iter()
        .map(|request| request.url.path().to_owned())
        .collect();
    assert!(
        !paths.contains(&compute(&format!("global/images/dev-{OTHER}"))),
        "another architecture's image is kept: {paths:?}"
    );
    let creating = paths
        .iter()
        .position(|path| *path == compute("zones/us-central1-a/instances"))
        .expect("the instance's creation");
    assert!(
        paths[creating + 1..].contains(&compute("global/images/dev-forge"))
            && paths[creating + 1..].contains(&String::from("/storage/v1/b/acme-infra-dev-forge")),
        "the staging is deleted after the creation: {paths:?}"
    );
}

// An instance of an image the locket keeps takes it: nothing of the image is built, uploaded or
// imported, and the host's volume alone is staged.
#[tokio::test(flavor = "multi_thread")]
async fn a_second_instance_takes_the_kept_image() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let kept = held_image(&format!("dev-{DIGEST}"), "ARM64");
    let volume = held_volume("forge");
    serve_held(
        &server,
        &[(json!([kept]), 2), (json!([kept, volume]), 1)],
        &[(json!([]), 1), (held_bucket(), 1)],
    )
    .await;
    serve_unstage(&server, 1, 1).await;
    serve_upload(&server, 1).await;
    serve_instance(&server).await;

    let disks = Disks {
        unavailable: Some("nix on this machine builds no aarch64-linux"),
        ..Disks::of(DIGEST)
    };
    client(&server, Some(&disks))
        .create(
            &Kind::Instance {
                host: String::from("forge"),
            },
            &instance_fields(),
        )
        .await
        .expect("created");
    assert_eq!(disks.given.get(), 0, "no disk of the image is built");
    let imported: Vec<Json> = imports(&server).await;
    assert_eq!(imported.len(), 1, "{imported:?}");
    assert_eq!(imported[0]["name"], "dev-forge");
}

// A read fails the instance of a host the project does not hold when this machine cannot give
// its image and the locket keeps none of it, so the plan refuses it before anything is made;
// an image the locket keeps, or one this machine gives, fails nothing, and the instance whose
// image this machine gives is the one that imports it. Another locket's image of the same digest
// is not the locket's.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_fails_an_instance_whose_image_cannot_be_given() {
    let new = Kind::Instance {
        host: String::from("new"),
    };
    let held = Kind::Instance {
        host: String::from("forge"),
    };
    let why = "nix on this machine builds no aarch64-linux; run `deploy` on a machine that builds \
               aarch64-linux, or give this one a builder for it";
    for (locket, digest, unavailable, fails, imports) in [
        (dev(), OTHER, Some(why), true, false),
        (dev(), DIGEST, Some(why), false, false),
        (dev(), OTHER, None, false, true),
        (dev(), DIGEST, None, false, false),
        (ops(), DIGEST, Some(why), false, false),
    ] {
        let server = MockServer::start().await;
        serve_lists(&server).await;
        let disks = Disks {
            unavailable,
            ..Disks::of(digest)
        };
        let name = locket.name.clone();
        let listing = client_of(&server, locket, Some(&disks))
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
             `dev-{OTHER}` of locket `dev`, and {why}"
        );
        let expected = if fails {
            vec![(String::from("instance/new"), refused)]
        } else {
            Vec::new()
        };
        assert_eq!(failed, expected, "{name} {digest} {unavailable:?}");
        let imported = imports.then(|| ResourceKind::GoogleCloud(new.clone()));
        assert_eq!(
            listing.imports,
            imported.into_iter().collect(),
            "{name} {digest} {unavailable:?}"
        );
    }
}

// A host whose image fails to evaluate fails its instance alone, with the source's failure, and
// the read lists the rest of the project.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_fails_the_instance_whose_image_fails_to_evaluate() {
    let new = Kind::Instance {
        host: String::from("new"),
    };
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let failure = Failure::Unknown(String::from("failed to connect to the local nix daemon"));
    let disks = Disks {
        failed: Some(failure.clone()),
        ..Disks::of(DIGEST)
    };
    let listing = client_of(&server, dev(), Some(&disks))
        .read(&[&new])
        .await
        .expect("a read");
    let instance = ResourceKind::GoogleCloud(new);
    assert_eq!(listing.failed, [(instance, failure)]);
    assert!(!listing.listed.is_empty());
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

// The locket's network's deletion deletes the images the locket keeps for new instances, and
// no other: not another locket's, nor one of no locket's, nor the locket's volume's.
#[tokio::test(flavor = "multi_thread")]
async fn the_networks_deletion_deletes_the_lockets_kept_images() {
    let server = MockServer::start().await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/dev")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    let theirs = json!({ "name": format!("ops-{DIGEST}"), "description": mark(&ops()),
                         "architecture": "ARM64" });
    serve_held(
        &server,
        &[(
            json!([
                held_image(&format!("dev-{DIGEST}"), "ARM64"),
                held_volume("old"),
                theirs,
                { "name": "locket-old", "architecture": "ARM64" },
            ]),
            1,
        )],
        &[],
    )
    .await;
    Mock::given(method("DELETE"))
        .and(path(compute(&format!("global/images/dev-{DIGEST}"))))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    client(&server, None)
        .delete(&Kind::Network, "dev")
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
    let refused = client(&server, Some(&Disks::of(DIGEST)))
        .create(
            &Kind::Instance {
                host: String::from("forge"),
            },
            &instance_fields(),
        )
        .await;
    assert_eq!(
        refused,
        Err(Failure::Refused(String::from(
            "machine type `c4a-standard-4` is X86_64, not ARM64 of host `forge`"
        )))
    );
    assert_eq!(server.received_requests().await.expect("requests").len(), 1);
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
    let failed = client(&server, Some(&Disks::of(DIGEST)))
        .create(
            &Kind::Instance {
                host: String::from("forge"),
            },
            &instance_fields(),
        )
        .await;
    assert_eq!(
        failed,
        Err(Failure::Refused(String::from(
            "failed to create bucket `acme-infra-dev-forge`: 409: Your previous request to \
             create the named bucket succeeded"
        )))
    );
}

// A machine type is set with the instance stopped, then it is started; a larger disk is
// resized in place.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_resized_with_its_machine_stopped() {
    let server = MockServer::start().await;
    let instance = compute("zones/us-central1-a/instances/dev-forge");
    Mock::given(method("POST"))
        .and(path(compute("zones/us-central1-a/disks/dev-forge/resize")))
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
    serve_disk(&server, held_disk(&[], None)).await;
    let held = Listed {
        kind: ResourceKind::GoogleCloud(Kind::Instance {
            host: String::from("forge"),
        }),
        id: String::from("us-central1-a/dev-forge"),
        fields: Fields::new(),
    };
    let fields = Fields::from([
        (String::from(DISK), json!(200)),
        (String::from(MACHINE_TYPE), json!("c4a-standard-8")),
    ]);
    let updated = client(&server, None)
        .update(
            &Kind::Instance {
                host: String::from("forge"),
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
        [
            "resize",
            "stop",
            "setMachineType",
            "start",
            "dev-forge",
            "dev-forge"
        ]
    );
}

// The locket's network is created as declared and marked the locket's; a firewall rule's
// ports are sent grouped by protocol; an object Compute does not hold is absent, and its other
// errors keep their status.
#[tokio::test(flavor = "multi_thread")]
async fn objects_are_created_and_errors_classified() {
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(compute("global/networks")))
        .and(body_partial_json(json!({
            "name": "dev", "description": mark(&dev()), "autoCreateSubnetworks": true,
            "mtu": 1500,
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/networks/dev")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev", "description": mark(&dev()), "autoCreateSubnetworks": true,
            "mtu": 1500,
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("global/firewalls")))
        .and(body_partial_json(json!({
            "name": "dev-forge", "description": mark(&dev()), "network": "global/networks/dev",
            "direction": "INGRESS",
            "allowed": [
                { "IPProtocol": "tcp", "ports": ["443"] },
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["dev-forge"],
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev-forge", "description": mark(&dev()),
            "allowed": [
                { "IPProtocol": "tcp", "ports": ["443"] },
                { "IPProtocol": "udp", "ports": ["23566", "443"] },
            ],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["dev-forge"],
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("zones/us-central1-a/instances/dev-gone")))
        .respond_with(error(404, "The resource 'dev-gone' was not found"))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("DELETE"))
        .and(path(compute("global/networks/dev")))
        .respond_with(error(
            400,
            "The network resource 'dev' is already being used",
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
    let declared = resources(&dev(), PROJECT, &[forge()]).expect("the resources");
    let (kind, fields) = declared
        .iter()
        .find(|(kind, _)| matches!(kind, Kind::Firewall { .. }))
        .expect("the rule");
    let rule = client.create(kind, fields).await.expect("a rule");
    assert_eq!(rule.fields, *fields);
    let gone = Kind::Instance {
        host: String::from("gone"),
    };
    assert!(matches!(
        client.delete(&gone, "us-central1-a/dev-gone").await,
        Err(Failure::Absent(_))
    ));
    assert!(matches!(
        client.delete(&Kind::Network, "dev").await,
        Err(Failure::Refused(_))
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
/// The email of `dev`'s store hosts' service account in the project.
fn store_email() -> String {
    format!("dev-store@{PROJECT}.iam.gserviceaccount.com")
}

/// The host `forge` as a store host of `dev`.
fn store() -> Host {
    Host {
        store: true,
        ..forge()
    }
}

// A store host declares the project's bucket, in its region, whose role names the service
// account the store host runs as; a host of no store runs as none. A locket whose service
// account IAM would refuse is refused with a store host alone.
#[test]
fn a_store_host_declares_the_bucket_and_its_service_account() {
    let declaration = declared(vec![store()]);
    let lines: Vec<String> = declaration
        .resources()
        .iter()
        .filter(|(resource, _)| {
            matches!(
                resource.kind,
                ResourceKind::GoogleCloud(
                    Kind::ServiceAccount | Kind::Bucket | Kind::Instance { .. }
                )
            )
        })
        .map(|(resource, fields)| format!("{resource} {}", Json::from_iter(fields.clone())))
        .collect();
    assert_eq!(
        lines,
        [
            "google-cloud/acme-infra/service_account {}".to_owned(),
            format!(
                "google-cloud/acme-infra/bucket {{\"location\":\"US-CENTRAL1\",\
                 \"members\":[\"serviceAccount:{}\"],\"softDelete\":7776000}}",
                store_email()
            ),
            format!(
                "google-cloud/acme-infra/instance/forge \
                 {{\"architecture\":\"ARM64\",\"diskSizeGb\":100,\"machineType\":\"c4a-standard-4\",\
                 \"resourcePolicies\":[],\"serviceAccount\":\"{}\",\"status\":\"RUNNING\",\
                 \"zone\":\"us-central1-a\"}}",
                store_email()
            ),
        ]
    );
    let long = Locket {
        name: String::from("a-locket-named-at-lengths"),
        ..dev()
    };
    let project = Source {
        provider: "google-cloud",
        account: PROJECT,
        text: "number = 123456789012",
    };
    let declared = || Declared::new([project.clone()]).expect("the project");
    assert!(declared().with_hosts(&long, [forge()]).is_ok());
    let refused = declared()
        .with_hosts(&long, [store()])
        .expect_err("a long service account");
    assert!(matches!(refused, Error::Declared(_)), "{refused:?}");
    expect![[r#"invalid locket `a-locket-named-at-lengths` of store hosts in Google Cloud: its service account `a-locket-named-at-lengths-store` is longer than 30 characters"#]]
    .assert_eq(&refused.to_string());
}

// An instance whose service account changes is updated, which its plan line says restarts it;
// the bucket's location agrees whatever it holds, as its creation alone reads it.
#[test]
fn a_service_account_restarts_its_instance_and_the_location_is_kept() {
    let change = instance_change(json!({ "serviceAccount": store_email() }));
    assert!(matches!(change, Change::Update { .. }), "{change:?}");
    let effect = kind::Kind::info(&Kind::Instance {
        host: String::from("forge"),
    })
    .effects
    .update;
    expect!["restart for a machine type or a service account, grow at next boot for a disk"]
        .assert_eq(effect.expect("an instance's update effect"));
    assert!(kind::Kind::agrees(
        &Kind::Bucket,
        LOCATION,
        Some(&json!("EUROPE-WEST4")),
        &json!("US-CENTRAL1"),
    ));
}

/// Mounts each of the project's Compute lists empty, and its buckets as `buckets`.
async fn serve_empty(server: &MockServer, buckets: Json) {
    for list in [
        "global/networks",
        "aggregated/addresses",
        "global/firewalls",
        "aggregated/instances",
        "global/images",
        "aggregated/disks",
        "aggregated/resourcePolicies",
        "global/snapshots",
    ] {
        Mock::given(method("GET"))
            .and(path(compute(list)))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": buckets })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(pools(None)))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .mount(server)
        .await;
}

// A read lists the locket's service account by its mark and, when the locket declares it, its
// bucket by its label, with the members of the bucket's role; another locket's bucket and an
// unmarked service account are left. A bucket the locket does not declare is a note, so no
// plan removes it.
#[tokio::test(flavor = "multi_thread")]
async fn a_read_lists_the_bucket_and_its_service_account() {
    let server = MockServer::start().await;
    serve_empty(
        &server,
        json!([
            { "name": "acme-infra-dev", "location": "US-CENTRAL1",
              "labels": { "locket-cluster": dev().id },
              "softDeletePolicy": { "retentionDurationSeconds": "604800",
                                    "effectiveTime": "2026-01-01T00:00:00Z" } },
            { "name": "acme-infra-ops", "location": "US-CENTRAL1",
              "labels": { "locket-cluster": ops().id } },
        ]),
    )
    .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/projects/{PROJECT}/serviceAccounts")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "accounts": [
                { "email": store_email(), "description": mark(&dev()) },
                { "email": format!("deploy@{PROJECT}.iam.gserviceaccount.com") },
            ],
        })))
        .expect(2)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "storage#policy", "etag": "CAE=", "version": 1,
            "bindings": [
                { "role": "roles/storage.legacyBucketOwner",
                  "members": ["projectOwner:acme-infra"] },
                { "role": "roles/storage.objectUser",
                  "members": [format!("serviceAccount:{}", store_email())] },
            ],
        })))
        .expect(1)
        .mount(&server)
        .await;
    let client = client(&server, None);
    let listing = client.read(&[&Kind::Bucket]).await.expect("a read");
    assert!(listing.notes.is_empty(), "{:?}", listing.notes);
    let lines: Vec<String> = listing
        .listed
        .iter()
        .map(|listed| {
            let fields = Json::from_iter(listed.fields.clone());
            format!("{} {} {fields}", kind_of(listed), listed.id)
        })
        .collect();
    assert_eq!(
        lines,
        [
            format!("service_account {} {{}}", store_email()),
            format!(
                "bucket acme-infra-dev {{\"location\":\"US-CENTRAL1\",\
                 \"members\":[\"serviceAccount:{}\"],\"softDelete\":604800}}",
                store_email()
            ),
        ]
    );
    let listing = client.read(&[]).await.expect("a read");
    let kinds: Vec<String> = listing.listed.iter().map(kind_of).collect();
    assert_eq!(kinds, ["service_account"]);
    let notes: Vec<String> = listing.notes.into_iter().map(|note| note.text).collect();
    assert_eq!(
        notes,
        ["project `acme-infra` holds bucket `acme-infra-dev`, which deploy never removes"]
    );
}

// The bucket is created in its region, marked the locket's, private, with soft delete of 90
// days and aborting incomplete uploads, and its role is set to its members beside the policy's
// other bindings; the service account is created marked the locket's.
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
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "storage#policy", "etag": "CAF=", "bindings": [owner, role],
        })))
        .expect(1)
        .mount(&server)
        .await;
    serve_bucket(&server, "7776000").await;
    let client = client(&server, None);
    let account = client
        .create(&Kind::ServiceAccount, &Fields::new())
        .await
        .expect("created");
    assert_eq!(account.id, store_email());
    let resources = resources(&dev(), PROJECT, &[store()]).expect("the resources");
    let fields = &resources
        .iter()
        .find(|(kind, _)| *kind == Kind::Bucket)
        .expect("the bucket")
        .1;
    let bucket = client.create(&Kind::Bucket, fields).await.expect("created");
    assert_eq!(bucket.fields[MEMBERS], json!([member]));
    assert_eq!(bucket.fields[SOFT_DELETE], json!(RETENTION));
}

// A bucket's member that IAM made seconds before is refused once as not existing, which the
// other Google APIs do not yet show; the write is sent again and accepted, and a refusal that
// does not name a declared account is answered at once.
#[tokio::test(flavor = "multi_thread")]
async fn a_member_just_made_is_set_once_the_bucket_api_shows_it() {
    let server = MockServer::start().await;
    let member = format!("serviceAccount:{}", store_email());
    let role = json!({ "role": "roles/storage.objectUser", "members": [member] });
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "etag": "CAE=", "bindings": [],
        })))
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .respond_with(ResponseTemplate::new(400).set_body_json(json!({ "error": {
            "code": 400,
            "message": format!("Service account {} does not exist.", store_email()),
        } })))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("PUT"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .and(body_partial_json(json!({ "bindings": [role] })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "bindings": [role] })))
        .expect(1)
        .mount(&server)
        .await;
    serve_bucket(&server, "7776000").await;
    let held = Listed {
        kind: ResourceKind::GoogleCloud(Kind::Bucket),
        id: String::from("acme-infra-dev"),
        fields: Fields::new(),
    };
    let fields = Fields::from([(String::from(MEMBERS), json!([member]))]);
    client(&server, None)
        .update(&Kind::Bucket, &held, &fields)
        .await
        .expect("updated once the account shows");
}

// Only an answer that a service account the change names does not exist is waited out.
#[test]
fn only_a_declared_service_account_not_yet_shown_is_waited_for() {
    let email = store_email();
    let emails = [email.clone()];
    let refused = |message: String| Failure::Refused(message);
    assert!(unseen_account(
        &refused(format!("400: Service account {email} does not exist.")),
        &emails
    ));
    assert!(!unseen_account(
        &refused(String::from(
            "400: Service account other@x.iam.gserviceaccount.com does not exist."
        )),
        &emails
    ));
    assert!(!unseen_account(
        &refused(format!("403: {email} is denied")),
        &emails
    ));
    assert!(!unseen_account(
        &Failure::Absent(format!("Service account {email} does not exist.")),
        &emails
    ));
}

/// Mounts the bucket `acme-infra-dev` as Cloud Storage answers it, with soft delete of
/// `retention` seconds.
async fn serve_bucket(server: &MockServer, retention: &str) {
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-dev"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "storage#bucket", "name": "acme-infra-dev", "location": "US-CENTRAL1",
            "labels": { "locket-cluster": dev().id },
            "softDeletePolicy": { "retentionDurationSeconds": retention },
        })))
        .expect(1)
        .mount(server)
        .await;
}

// A bucket whose soft delete differs is patched to the declared retention, and its role is
// left as it is.
#[tokio::test(flavor = "multi_thread")]
async fn a_buckets_soft_delete_is_patched_alone() {
    let server = MockServer::start().await;
    Mock::given(method("PATCH"))
        .and(path("/storage/v1/b/acme-infra-dev"))
        .and(body_partial_json(json!({
            "softDeletePolicy": { "retentionDurationSeconds": "7776000" },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": "acme-infra-dev" })))
        .expect(1)
        .mount(&server)
        .await;
    serve_bucket(&server, "7776000").await;
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/acme-infra-dev/iam"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bindings": [{ "role": "roles/storage.objectUser",
                           "members": [format!("serviceAccount:{}", store_email())] }],
        })))
        .expect(1)
        .mount(&server)
        .await;
    let held = Listed {
        kind: ResourceKind::GoogleCloud(Kind::Bucket),
        id: String::from("acme-infra-dev"),
        fields: Fields::new(),
    };
    let fields = Fields::from([(String::from(SOFT_DELETE), json!(RETENTION))]);
    let updated = client(&server, None)
        .update(&Kind::Bucket, &held, &fields)
        .await
        .expect("updated");
    assert_eq!(updated.fields[SOFT_DELETE], json!(RETENTION));
    let calls: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect();
    assert_eq!(
        calls,
        [
            "PATCH /storage/v1/b/acme-infra-dev",
            "GET /storage/v1/b/acme-infra-dev",
            "GET /storage/v1/b/acme-infra-dev/iam",
        ]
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
            json!({ "email": store_email(), "scopes": [bucket::SCOPE] }),
        ),
        ("start", json!({})),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("{instance}/{call}")))
            .and(body_partial_json(body))
            .respond_with(done())
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(instance.as_str()))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(held_instance("RUNNING", "c4a-standard-4")),
        )
        .expect(1)
        .mount(&server)
        .await;
    serve_disk(&server, held_disk(&[], None)).await;
    let kind = Kind::Instance {
        host: String::from("forge"),
    };
    let held = Listed {
        kind: ResourceKind::GoogleCloud(kind.clone()),
        id: String::from("us-central1-a/dev-forge"),
        fields: Fields::new(),
    };
    let fields = Fields::from([(String::from(SERVICE_ACCOUNT), json!(store_email()))]);
    client(&server, None)
        .update(&kind, &held, &fields)
        .await
        .expect("updated");
    let order: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .map(|request| {
            let path = request.url.path();
            path.rsplit('/').next().unwrap_or_default().to_owned()
        })
        .collect();
    assert_eq!(
        order,
        [
            "stop",
            "setServiceAccount",
            "start",
            "dev-forge",
            "dev-forge"
        ],
        "the instance's read, then its disk's"
    );
}

/// The host `forge`, its disk snapshotted every 4 hours and each snapshot kept 14 days.
fn snapshotted() -> Host {
    Host {
        snapshots: Some(Schedule { hours: 4, days: 14 }),
        ..forge()
    }
}

// A schedule is stated as `every`, hours dividing a day or one day, and `keep`, whole days; a
// snapshot's name is a Compute name.
#[test]
fn a_schedule_reads_its_interval_and_retention() {
    let read = |every: &str, keep: &str| {
        serde_json::from_value::<Schedule>(json!({ "every": every, "keep": keep }))
    };
    let schedules: Vec<Schedule> = [("4h", "14d"), ("1h", "1d"), ("12h", "7d"), ("1d", "30d")]
        .into_iter()
        .map(|(every, keep)| read(every, keep).expect(every))
        .collect();
    assert_eq!(
        schedules
            .iter()
            .map(|schedule| (schedule.hours, schedule.days))
            .collect::<Vec<_>>(),
        [(4, 14), (1, 1), (12, 7), (24, 30)]
    );
    let refusals: Vec<String> = [("5h", "14d"), ("24h", "14d"), ("0h", "1d"), ("4h", "2w")]
        .into_iter()
        .map(|(every, keep)| read(every, keep).expect_err(every).to_string())
        .collect();
    expect![[r#"
        invalid snapshot interval `5h`: expected `1h` to `12h` dividing a day, or `1d`
        invalid snapshot interval `24h`: expected `1h` to `12h` dividing a day, or `1d`
        invalid snapshot interval `0h`: expected `1h` to `12h` dividing a day, or `1d`
        invalid snapshot retention `2w`: expected whole days, as `14d`"#]]
    .assert_eq(&refusals.join("\n"));
    assert!("dev-forge-1".parse::<SnapshotName>().is_ok());
    for refused in ["Dev", "1dev", "dev-", &"d".repeat(64)] {
        let refusal = refused.parse::<SnapshotName>().expect_err(refused);
        assert!(matches!(refusal, Error::Declared(_)), "{refusal:?}");
    }
}

// A host with a schedule declares it in its zone's region, and its instance's disk under it; a
// host that names a snapshot declares its instance's disk made from it.
#[test]
fn a_host_declares_its_schedule_and_the_snapshot_it_restores() {
    let host = Host {
        restore: Some("dev-forge-1".parse().expect("a snapshot")),
        ..snapshotted()
    };
    let lines: Vec<String> = resources(&dev(), PROJECT, &[host])
        .expect("the resources")
        .into_iter()
        .filter(|(kind, _)| matches!(kind, Kind::Snapshots { .. } | Kind::Instance { .. }))
        .map(|(kind, fields)| format!("{kind} {}", Json::from_iter(fields)))
        .collect();
    expect![[r#"
        snapshots/forge {"hoursInCycle":4,"maxRetentionDays":14,"region":"us-central1"}
        instance/forge {"architecture":"ARM64","diskSizeGb":100,"machineType":"c4a-standard-4","resourcePolicies":["dev-forge"],"serviceAccount":null,"sourceSnapshot":"dev-forge-1","status":"RUNNING","zone":"us-central1-a"}"#]].assert_eq(&lines.join("\n"));
}

// An instance whose disk was not made from the snapshot its host names is replaced; one whose
// disk was is unchanged, as is one made from a snapshot its host no longer names.
#[test]
fn a_named_snapshot_replaces_an_instance_not_made_from_it() {
    let change = |host: Host, held: Json| {
        let declaration = declared(vec![host]);
        let resource = Resource {
            account: String::from(PROJECT),
            kind: ResourceKind::GoogleCloud(Kind::Instance {
                host: String::from("forge"),
            }),
        };
        let mut fields = declaration.resources()[&resource].clone();
        fields.remove(SOURCE_SNAPSHOT);
        fields.extend(serde_json::from_value::<Fields<Json>>(held).expect("fields"));
        let held = Listed {
            kind: resource.kind.clone(),
            id: String::from("us-central1-a/dev-forge"),
            fields,
        };
        let declared =
            BTreeMap::from([(resource.clone(), declaration.resources()[&resource].clone())]);
        let account = BTreeMap::from([(String::from(PROJECT), Ok(Listing::from(vec![held])))]);
        let plan = Plan::new(
            &declared,
            &Held::from([(ResourceProvider::GoogleCloud, Ok(account))]),
        );
        plan.entries()[0].change.clone()
    };
    let restoring = Host {
        restore: Some("dev-forge-1".parse().expect("a snapshot")),
        ..forge()
    };
    assert!(matches!(
        change(restoring.clone(), json!({ SOURCE_SNAPSHOT: null })),
        Change::Replace { .. }
    ));
    assert_eq!(
        change(restoring, json!({ SOURCE_SNAPSHOT: "dev-forge-1" })),
        Change::Unchanged
    );
    assert_eq!(
        change(forge(), json!({ SOURCE_SNAPSHOT: "dev-forge-1" })),
        Change::Unchanged
    );
}

// A schedule the locket declares is listed with what it holds of the snapshots it made; one it no
// longer declares is kept while a snapshot it made remains, and listed for removal once none
// does.
#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_is_kept_while_its_snapshots_last() {
    let server = MockServer::start().await;
    serve_lists(&server).await;
    let declared = Kind::Snapshots {
        host: String::from("forge"),
    };
    let listing = client(&server, None)
        .read(&[&declared])
        .await
        .expect("a read");
    let listed: Vec<String> = (listing.listed.iter())
        .filter(|listed| {
            matches!(
                listed.kind,
                ResourceKind::GoogleCloud(Kind::Snapshots { .. })
            )
        })
        .map(|listed| format!("{} {}", kind_of(listed), listed.id))
        .collect();
    let notes: Vec<String> = (listing.notes.iter())
        .filter(|note| note.text.contains("snapshot"))
        .map(|note| note.text.clone())
        .collect();
    expect![[r#"
        snapshots/forge us-central1/dev-forge
        snapshots/old us-central1/dev-old
        project `acme-infra` keeps `snapshots/gone`, which no host declares, until its last snapshot expires; it holds 1 snapshot, the newest `dev-gone-us-central1-a-20261201000000-c3` of 2026-11-30T16:00:00.000-08:00
        holds 2 snapshots, the newest `dev-forge-us-central1-a-20261203040000-b2` of 2026-12-02T20:00:00.000-08:00"#]].assert_eq(&[listed, notes].concat().join("\n"));
}

// A schedule is created in its host's region, marked the locket's, its snapshots labelled the
// locket's and its host's and kept after the disk is deleted for their retention; a change of
// its interval or retention is made in place.
#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_is_created_and_changed_in_place() {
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
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev-forge", "description": mark(&dev()), "region": "us-central1",
            "snapshotSchedulePolicy": {
                "schedule": { "hourlySchedule": { "hoursInCycle": 4 } },
                "retentionPolicy": { "maxRetentionDays": 14 },
            },
        })))
        .expect(2)
        .mount(&server)
        .await;
    let client = client(&server, None);
    let (kind, fields) = resources(&dev(), PROJECT, &[snapshotted()])
        .expect("the resources")
        .into_iter()
        .find(|(kind, _)| matches!(kind, Kind::Snapshots { .. }))
        .expect("the schedule");
    let created = client.create(&kind, &fields).await.expect("a schedule");
    assert_eq!(created.fields, fields);
    let daily = Fields::from([(String::from(snapshots::HOURS), json!(24))]);
    client
        .update(&kind, &created, &daily)
        .await
        .expect("a daily schedule");
}

// A schedule its host declares is attached to the instance's disk, and one it does not is
// detached first.
#[tokio::test(flavor = "multi_thread")]
async fn a_schedule_is_attached_to_the_disk_and_another_detached() {
    let server = MockServer::start().await;
    let disk = compute("zones/us-central1-a/disks/dev-forge");
    for (call, policy) in [
        ("removeResourcePolicies", "dev-old"),
        ("addResourcePolicies", "dev-forge"),
    ] {
        Mock::given(method("POST"))
            .and(path(format!("{disk}/{call}")))
            .and(body_partial_json(json!({
                "resourcePolicies": [format!("regions/us-central1/resourcePolicies/{policy}")],
            })))
            .respond_with(done())
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(compute("zones/us-central1-a/instances/dev-forge")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(held_instance("RUNNING", "c4a-standard-4")),
        )
        .expect(1)
        .mount(&server)
        .await;
    serve_disk(&server, held_disk(&["dev-forge"], None)).await;
    let kind = Kind::Instance {
        host: String::from("forge"),
    };
    let held = Listed {
        kind: ResourceKind::GoogleCloud(kind.clone()),
        id: String::from("us-central1-a/dev-forge"),
        fields: Fields::from([(String::from(RESOURCE_POLICIES), json!(["dev-old"]))]),
    };
    let fields = Fields::from([(String::from(RESOURCE_POLICIES), json!(["dev-forge"]))]);
    let updated = client(&server, None)
        .update(&kind, &held, &fields)
        .await
        .expect("updated");
    assert_eq!(updated.fields[RESOURCE_POLICIES], json!(["dev-forge"]));
    let calls: Vec<String> = (server.received_requests().await.expect("requests").iter())
        .filter(|request| request.method.as_str() == "POST")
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
    assert_eq!(calls, ["removeResourcePolicies", "addResourcePolicies"]);
}

// An instance whose host names a snapshot is made from it: no image is evaluated, built or
// imported, and its disk is under its schedule.
#[tokio::test(flavor = "multi_thread")]
async fn an_instance_is_restored_from_its_snapshot() {
    let server = MockServer::start().await;
    serve_machine(&server, "ARM64").await;
    let volume = held_volume("forge");
    serve_held(
        &server,
        &[(json!([]), 1), (json!([volume]), 1)],
        &[(json!([]), 1), (held_bucket(), 1)],
    )
    .await;
    serve_unstage(&server, 1, 1).await;
    serve_upload(&server, 1).await;
    let boot = json!({
        "sourceSnapshot": "global/snapshots/dev-forge-1",
        "resourcePolicies": ["regions/us-central1/resourcePolicies/dev-forge"],
    });
    serve_instance_from(
        &server,
        boot,
        held_disk(&["dev-forge"], Some("dev-forge-1")),
    )
    .await;
    let host = Host {
        restore: Some("dev-forge-1".parse().expect("a snapshot")),
        ..snapshotted()
    };
    let fields = resources(&dev(), PROJECT, &[host])
        .expect("the resources")
        .into_iter()
        .find(|(kind, _)| matches!(kind, Kind::Instance { .. }))
        .expect("the instance")
        .1;
    let disks = Disks {
        failed: Some(Failure::Refused(String::from("no image is evaluated"))),
        ..Disks::of(DIGEST)
    };
    let created = client(&server, Some(&disks))
        .create(
            &Kind::Instance {
                host: String::from("forge"),
            },
            &fields,
        )
        .await
        .expect("created");
    assert_eq!(created.fields[SOURCE_SNAPSHOT], json!("dev-forge-1"));
    assert_eq!(disks.given.get(), 0, "no disk of the image is built");
    let imported: Vec<Json> = imports(&server).await;
    assert_eq!(imported.len(), 1, "{imported:?}");
    assert_eq!(imported[0]["name"], "dev-forge");
}

/// The bucket `backup` of the host `laptop`, of [`PROJECT`], written to daily.
fn stated_backup() -> Stated {
    let bucket =
        serde_json::from_value(json!({ "project": PROJECT, "every": "1d" })).expect("a bucket");
    Stated::from([((String::from("laptop"), String::from("backup")), bucket)])
}

/// The kind of the bucket `backup` of the host `laptop`.
fn backup() -> Kind {
    Kind::HostBucket {
        host: String::from("laptop"),
        name: String::from("backup"),
    }
}

/// Mounts the bucket `backup` of `laptop` as Cloud Storage answers it: listed in the project,
/// with its policy, and with snapshots written at `snapshots`, each as RFC 3339.
async fn serve_backup(server: &MockServer, snapshots: &[String]) {
    let name = "acme-infra-dev-laptop-backup";
    Mock::given(method("GET"))
        .and(path(format!("/storage/v1/b/{name}/iam")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "kind": "storage#policy", "resourceId": "x", "version": 1, "etag": "e",
            "bindings": [{ "role": "roles/storage.objectUser",
                           "members": ["principal://p/subject/laptop-backup"] }],
        })))
        .mount(server)
        .await;
    let items: Vec<Json> = snapshots
        .iter()
        .map(|created| json!({ "timeCreated": created }))
        .collect();
    Mock::given(method("GET"))
        .and(path(format!("/storage/v1/b/{name}/o")))
        .and(query_param("prefix", "snapshots/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "items": items })))
        .mount(server)
        .await;
}

/// The bucket `backup` of `laptop` as the project's list holds it.
fn held_backup() -> undeclared::Bucket {
    serde_json::from_value(json!({
        "name": "acme-infra-dev-laptop-backup", "location": "US-CENTRAL1",
        "softDeletePolicy": { "retentionDurationSeconds": "7776000" },
        "labels": { "locket-cluster": dev().id, "locket-host": "laptop", "locket-bucket": "backup" },
    }))
    .expect("a bucket")
}

// A declared bucket is listed with its location, its soft delete and its role's members, and
// noted when it holds no snapshot or its newest is older than twice its interval; each fails,
// named, and is not listed while the project's account file states a number other than the
// project's.
#[tokio::test(flavor = "multi_thread")]
async fn a_declared_bucket_is_listed_and_its_snapshots_checked() {
    let at = |age: jiff::SignedDuration| (jiff::Timestamp::now() - age).to_string();
    let mut rendered = String::new();
    for (snapshots, number) in [
        (vec![at(jiff::SignedDuration::from_hours(3))], 123),
        (Vec::new(), 123),
        (
            vec![
                at(jiff::SignedDuration::from_hours(80)),
                at(jiff::SignedDuration::from_hours(49) + jiff::SignedDuration::from_mins(30)),
            ],
            123,
        ),
        (vec![at(jiff::SignedDuration::from_hours(3))], 456),
    ] {
        let server = MockServer::start().await;
        serve_backup(&server, &snapshots).await;
        let client = client(&server, None).with_buckets(stated_backup(), number);
        let (listed, notes, failed) = client
            .stored_buckets(&[held_backup()], &[&backup()], Some(123))
            .await
            .expect("a read");
        for listed in listed {
            let fields = Json::from_iter(listed.fields.clone());
            rendered.push_str(&format!("{} {} {fields}\n", kind_of(&listed), listed.id));
        }
        for note in notes {
            rendered.push_str(&format!("note: {}\n", note.text));
        }
        for (_, failure) in failed {
            assert!(matches!(failure, Failure::Refused(_)), "{failure:?}");
            rendered.push_str(&format!("failed: {}\n", failure.message()));
        }
    }
    expect_test::expect![[r#"
        bucket/laptop/backup acme-infra-dev-laptop-backup {"location":"US-CENTRAL1","members":["principal://p/subject/laptop-backup"],"softDelete":7776000}
        bucket/laptop/backup acme-infra-dev-laptop-backup {"location":"US-CENTRAL1","members":["principal://p/subject/laptop-backup"],"softDelete":7776000}
        note: no snapshot
        bucket/laptop/backup acme-infra-dev-laptop-backup {"location":"US-CENTRAL1","members":["principal://p/subject/laptop-backup"],"softDelete":7776000}
        note: newest snapshot is 2d 1h 30m old, over twice its interval of 1d
        failed: project `acme-infra` has the number 123, not 456, which its account file states
    "#]].assert_eq(&rendered);
}

// The pool is created marked as the locket's, its operation read until done; a provider marked
// as its host's, admitting the subject's tokens of the issuer by the JWKS; and a bucket labelled
// with the locket, the host and its name, its role's members set beside the policy's other
// bindings.
#[tokio::test(flavor = "multi_thread")]
async fn a_pool_provider_and_bucket_are_created() {
    let server = MockServer::start().await;
    let pools = format!("/v1/projects/{PROJECT}/locations/global/workloadIdentityPools");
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
            ResponseTemplate::new(200).set_body_json(json!({ "name": "operations/pool",
                                                             "done": true })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let created = client(&server, None)
        .create(&Kind::Pool, &Fields::new())
        .await
        .expect("the pool");
    assert_eq!(created.id, "locket-dev");

    let provider = Kind::Provider {
        host: String::from("laptop"),
        name: String::from("backup"),
    };
    let fields = Fields::from([
        (String::from("disabled"), json!(false)),
        (String::from("issuer"), json!(federation::ISSUER)),
        (String::from("jwks"), json!("{\"keys\":[]}")),
        (
            String::from("condition"),
            json!("assertion.sub == 'laptop-backup'"),
        ),
    ]);
    Mock::given(method("POST"))
        .and(path(format!("{pools}/locket-dev/providers")))
        .and(query_param(
            "workloadIdentityPoolProviderId",
            "laptop-backup",
        ))
        .and(body_partial_json(json!({
            "description": mark::host(&dev().id, "laptop"),
            "attributeMapping": { "google.subject": "assertion.sub" },
            "attributeCondition": "assertion.sub == 'laptop-backup'",
            "oidc": { "issuerUri": federation::ISSUER, "jwksJson": "{\"keys\":[]}" },
        })))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "name": "operations/provider",
                                                             "done": true })),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("{pools}/locket-dev/providers/laptop-backup")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "projects/123/locations/global/workloadIdentityPools/locket-dev/providers/laptop-backup",
            "description": mark::host(&dev().id, "laptop"), "disabled": false,
            "attributeCondition": "assertion.sub == 'laptop-backup'",
            "oidc": { "issuerUri": federation::ISSUER, "jwksJson": "{\"keys\":[]}" },
        })))
        .expect(1)
        .mount(&server)
        .await;
    let created = client(&server, None)
        .create(&provider, &fields)
        .await
        .expect("the provider");
    assert_eq!(created.fields, fields);

    let name = "acme-infra-dev-laptop-backup";
    Mock::given(method("POST"))
        .and(path("/storage/v1/b"))
        .and(query_param("project", PROJECT))
        .and(body_partial_json(json!({
            "name": name, "location": "US-CENTRAL1",
            "labels": { "locket-cluster": dev().id, "locket-host": "laptop",
                        "locket-bucket": "backup" },
            "iamConfiguration": { "uniformBucketLevelAccess": { "enabled": true },
                                  "publicAccessPrevention": "enforced" },
            "softDeletePolicy": { "retentionDurationSeconds": "7776000" },
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({ "name": name })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/storage/v1/b/{name}/iam")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "bindings": [{ "role": "roles/storage.admin", "members": ["user:owner@example.com"] }],
        })))
        .up_to_n_times(1)
        .expect(1)
        .mount(&server)
        .await;
    let member = "principal://iam.googleapis.com/projects/123/locations/global/workloadIdentityPools/locket-dev/subject/laptop-backup";
    Mock::given(method("PUT"))
        .and(path(format!("/storage/v1/b/{name}/iam")))
        .and(body_partial_json(json!({ "bindings": [
            { "role": "roles/storage.admin", "members": ["user:owner@example.com"] },
            { "role": "roles/storage.objectUser", "members": [member] },
        ] })))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({})))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/storage/v1/b/{name}")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                serde_json::to_value(json!({
                    "name": name, "location": "US-CENTRAL1",
                    "softDeletePolicy": { "retentionDurationSeconds": "7776000" },
                }))
                .expect("JSON"),
            ),
        )
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/storage/v1/b/{name}/iam")))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({ "bindings": [
            { "role": "roles/storage.objectUser", "members": [member] },
        ] })),
        )
        .expect(1)
        .mount(&server)
        .await;
    let fields = Fields::from([
        (String::from("location"), json!("US-CENTRAL1")),
        (String::from("softDelete"), json!(7_776_000)),
        (String::from("members"), json!([member])),
    ]);
    let created = client(&server, None)
        .create(
            &Kind::HostBucket {
                host: String::from("laptop"),
                name: String::from("backup"),
            },
            &fields,
        )
        .await
        .expect("the bucket");
    assert_eq!(created.fields, fields);
}
