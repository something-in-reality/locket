//! A Google Cloud project's resources, which the locket's cloud hosts declare, planned and
//! changed against Compute Engine and Cloud Storage served on loopback, in the pass's order.

use std::collections::BTreeMap;

use google_cloud_auth::credentials::anonymous;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Accounts, Clients, pass, words};
use crate::Declared;
use crate::fixtures::{PROJECT, compute, declared, dev, done, mark, ops};
use crate::google_cloud::{self, Architecture, Client, Host, Locket};
use crate::resource::Provider;

/// The project's account of `declaration`, against Compute and Cloud Storage at `server`.
fn accounts(declaration: &Declared, server: &MockServer) -> Accounts<'static> {
    let storage = format!("{}/", server.uri());
    let client = Client::at(
        PROJECT,
        dev(),
        anonymous::Builder::new().build(),
        (&server.uri(), &storage, &storage),
        None,
    );
    let clients: Clients<'static> = Ok(BTreeMap::from([(
        String::from(PROJECT),
        Box::new(client) as Box<dyn crate::provider::DynProvider>,
    )]));
    Accounts {
        clients: BTreeMap::from([(Provider::GoogleCloud, clients)]),
        declaration: declaration.clone(),
    }
}

/// Mounts what the project holds, read `reads` times: the networks of `dev` and of `ops`, and
/// one of no locket's; of `dev`'s host `forge` the instance alone, or with its address and
/// firewall rule when `whole`; of `ops`'s host `forge` its address, firewall rule, instance and
/// a kept image; and an instance locket made before it marked its objects.
async fn serve(server: &MockServer, whole: bool, reads: u64) {
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    let region =
        format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1");
    let zone =
        format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a");
    let address = |name: &str, description: &str| {
        json!({ "name": name, "description": description, "address": "203.0.113.7",
                "addressType": "EXTERNAL", "networkTier": "PREMIUM", "region": region })
    };
    let firewall = |name: &str, description: &str| {
        json!({ "name": name, "description": description,
                "allowed": [{ "IPProtocol": "udp", "ports": ["23566"] }],
                "sourceRanges": ["0.0.0.0/0"], "targetTags": [name] })
    };
    let disk = |name: &str| format!("{zone}/disks/{name}");
    let instance = |name: &str, description: Option<&str>| {
        json!({ "name": name, "description": description, "status": "RUNNING", "zone": zone,
                "machineType": "zones/us-central1-a/machineTypes/c4a-standard-4",
                "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64",
                            "source": disk(name) }] })
    };
    let held_disk = |name: &str| {
        json!({ "name": name, "selfLink": disk(name),
                "users": [format!("zones/us-central1-a/instances/{name}")] })
    };
    let (ours, theirs) = (mark(&dev()), mark(&ops()));
    let mut addresses = vec![address("ops-forge", &theirs)];
    let mut firewalls = vec![firewall("ops-forge", &theirs)];
    if whole {
        addresses.push(address("dev-forge", &ours));
        firewalls.push(firewall("dev-forge", &ours));
    }
    for (list, body) in [
        (
            "global/networks",
            json!({ "items": [
                { "name": "dev", "description": ours, "autoCreateSubnetworks": true, "mtu": 1500 },
                { "name": "ops", "description": theirs, "autoCreateSubnetworks": true, "mtu": 1500 },
            ] }),
        ),
        (
            "aggregated/addresses",
            json!({ "items": { "regions/us-central1": { "addresses": addresses } } }),
        ),
        ("global/firewalls", json!({ "items": firewalls })),
        (
            "aggregated/instances",
            json!({ "items": { "zones/us-central1-a": { "instances": [
                instance("dev-forge", Some(&ours)),
                instance("ops-forge", Some(&theirs)),
            ] } } }),
        ),
        ("global/images", json!({ "items": [kept(&ops())] })),
        (
            "aggregated/disks",
            json!({ "items": { "zones/us-central1-a": { "disks": [
                held_disk("dev-forge"),
                held_disk("ops-forge"),
            ] } } }),
        ),
        ("aggregated/resourcePolicies", json!({ "items": {} })),
        ("global/snapshots", json!({ "items": [] })),
    ] {
        Mock::given(method("GET"))
            .and(path(compute(list)))
            .respond_with(answer(body))
            .up_to_n_times(reads)
            .expect(reads)
            .mount(server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .respond_with(answer(json!({ "kind": "storage#buckets" })))
        .expect(reads)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/projects/{PROJECT}/serviceAccounts")))
        .respond_with(answer(json!({})))
        .expect(reads)
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v1/projects/{PROJECT}/locations/global/workloadIdentityPools"
        )))
        .respond_with(answer(json!({})))
        .expect(reads)
        .mount(server)
        .await;
}

/// Returns the image `locket` keeps, as Compute lists it.
fn kept(locket: &Locket) -> Json {
    json!({ "name": format!("{}-0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb", locket.name),
            "description": mark(locket), "architecture": "ARM64", "status": "READY" })
}

/// The host `forge`, as the instance the project holds.
fn forge() -> Host {
    Host {
        name: String::from("forge"),
        project: String::from(PROJECT),
        zone: "us-central1-a".parse().expect("a zone"),
        machine_type: String::from("c4a-standard-4"),
        disk: 100,
        architecture: Architecture::Arm64,
        ports: vec![google_cloud::Port::new(google_cloud::Protocol::Udp, 23566)],
        store: false,
        snapshots: None,
        restore: None,
    }
}

// A host's address and firewall rule are created before its instance would be, the network
// held as declared.
#[tokio::test(flavor = "multi_thread")]
async fn a_hosts_address_and_firewall_rule_are_created_in_order() {
    let server = MockServer::start().await;
    serve(&server, false, 2).await;
    Mock::given(method("POST"))
        .and(path(compute("regions/us-central1/addresses")))
        .and(body_partial_json(json!({
            "name": "dev-forge", "description": mark(&dev()), "addressType": "EXTERNAL",
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("regions/us-central1/addresses/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev-forge", "description": mark(&dev()), "addressType": "EXTERNAL",
            "networkTier": "PREMIUM",
            "region": "regions/us-central1", "address": "203.0.113.7",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("global/firewalls")))
        .and(body_partial_json(json!({
            "name": "dev-forge", "description": mark(&dev()), "network": "global/networks/dev",
        })))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls/dev-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "dev-forge", "description": mark(&dev()),
            "allowed": [{ "IPProtocol": "udp", "ports": ["23566"] }],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["dev-forge"],
        })))
        .expect(1)
        .mount(&server)
        .await;
    let declaration = declared(vec![forge()]);
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "google-cloud/acme-infra/address/us-central1/forge new",
            "google-cloud/acme-infra/firewall/forge new",
        ]
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    let made: Vec<String> = lines
        .iter()
        .map(|line| line.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(
        made,
        [
            "google-cloud/acme-infra/address/us-central1/forge created",
            "google-cloud/acme-infra/firewall/forge created",
        ]
    );
}

// A project whose hosts of the locket were all removed holds each of their objects undeclared,
// each removed: the instance is deleted first, then its firewall rule and address, then the
// locket's network, with the images the locket keeps. Another locket's network, instance,
// address, firewall rule and kept image in the same project, and an object of no locket, are
// neither listed nor deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_lockets_objects_are_deleted_and_no_others() {
    let server = MockServer::start().await;
    serve(&server, true, 2).await;
    for deleted in [
        "zones/us-central1-a/instances/dev-forge",
        "global/firewalls/dev-forge",
        "regions/us-central1/addresses/dev-forge",
        "global/networks/dev",
        "global/images/dev-0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb",
    ] {
        Mock::given(method("DELETE"))
            .and(path(compute(deleted)))
            .respond_with(done())
            .expect(1)
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path(compute("global/images")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "items": [kept(&dev()), kept(&ops()), { "name": "locket-image" }],
        })))
        .expect(1)
        .mount(&server)
        .await;
    let declaration = declared(Vec::new());
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "google-cloud/acme-infra/instance/forge removed",
            "google-cloud/acme-infra/firewall/forge removed",
            "google-cloud/acme-infra/address/us-central1/forge removed",
            "google-cloud/acme-infra/network removed",
        ]
    );
    let (passed, lines) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    let deleted: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.method.as_str() == "DELETE")
        .map(|request| request.url.path().to_owned())
        .collect();
    let names: Vec<&str> = deleted
        .iter()
        .map(|path| path.rsplit('/').next().unwrap_or_default())
        .collect();
    assert_eq!(
        names,
        [
            "dev-forge",
            "dev-forge",
            "dev-forge",
            "dev",
            "dev-0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb"
        ]
    );
    assert_eq!(lines.len(), 4, "{lines:?}");
}

// A project's objects of no locket are removed in the order Compute takes them: the image and
// the bucket, emptied of each object's version first; the instance and the disk no instance
// uses; the snapshot schedule; the firewall rule; the address; the subnet of the custom-mode network; the network.
#[tokio::test(flavor = "multi_thread")]
async fn undeclared_objects_are_deleted_in_dependency_order() {
    let server = MockServer::start().await;
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    let subnet = format!(
        "https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1/subnetworks/old-a"
    );
    for (list, body) in [
        (
            "global/networks",
            json!({ "items": [
                { "name": "old", "autoCreateSubnetworks": false, "subnetworks": [subnet] },
            ] }),
        ),
        (
            "aggregated/addresses",
            json!({ "items": { "regions/us-central1": { "addresses": [{ "name": "old-mail" }] } } }),
        ),
        (
            "global/firewalls",
            json!({ "items": [{ "name": "old-ssh" }] }),
        ),
        (
            "aggregated/instances",
            json!({ "items": { "zones/us-central1-a": { "instances": [{ "name": "old-mail" }] } } }),
        ),
        (
            "aggregated/disks",
            json!({ "items": { "zones/us-central1-a": { "disks": [{ "name": "old-data" }] } } }),
        ),
        (
            "global/images",
            json!({ "items": [{ "name": "old-image" }] }),
        ),
        (
            "aggregated/resourcePolicies",
            json!({ "items": { "regions/us-central1": { "resourcePolicies": [{
                "name": "old-nightly",
                "snapshotSchedulePolicy": { "schedule": { "dailySchedule": { "daysInCycle": 1 } } },
            }] } } }),
        ),
        ("global/snapshots", json!({ "items": [] })),
    ] {
        Mock::given(method("GET"))
            .and(path(compute(list)))
            .respond_with(answer(body))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/storage/v1/b"))
        .respond_with(answer(json!({ "items": [{ "name": "old-bucket" }] })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/v1/projects/{PROJECT}/serviceAccounts")))
        .respond_with(answer(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/v1/projects/{PROJECT}/locations/global/workloadIdentityPools"
        )))
        .respond_with(answer(json!({})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/storage/v1/b/old-bucket/o"))
        .respond_with(answer(
            json!({ "items": [{ "name": "a/b", "generation": "7" }] }),
        ))
        .expect(1)
        .mount(&server)
        .await;
    for deleted in [
        "/storage/v1/b/old-bucket/o/a%2Fb",
        "/storage/v1/b/old-bucket",
    ] {
        Mock::given(method("DELETE"))
            .and(path(deleted))
            .respond_with(ResponseTemplate::new(204))
            .expect(1)
            .mount(&server)
            .await;
    }
    for deleted in [
        "global/images/old-image",
        "zones/us-central1-a/instances/old-mail",
        "zones/us-central1-a/disks/old-data",
        "regions/us-central1/resourcePolicies/old-nightly",
        "global/firewalls/old-ssh",
        "regions/us-central1/addresses/old-mail",
        "regions/us-central1/subnetworks/old-a",
        "global/networks/old",
    ] {
        Mock::given(method("DELETE"))
            .and(path(compute(deleted)))
            .respond_with(done())
            .expect(1)
            .mount(&server)
            .await;
    }
    let declaration = declared(Vec::new());
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "google-cloud/acme-infra/undeclared image old-image removed",
            "google-cloud/acme-infra/undeclared bucket old-bucket removed",
            "google-cloud/acme-infra/undeclared instance us-central1-a/old-mail removed",
            "google-cloud/acme-infra/undeclared disk us-central1-a/old-data removed",
            "google-cloud/acme-infra/undeclared resource_policy us-central1/old-nightly removed",
            "google-cloud/acme-infra/undeclared firewall old-ssh removed",
            "google-cloud/acme-infra/undeclared address us-central1/old-mail removed",
            "google-cloud/acme-infra/undeclared subnetwork us-central1/old-a removed",
            "google-cloud/acme-infra/undeclared network old removed",
        ]
    );
    let (passed, _) = pass(&accounts, &plan).await;
    passed.expect("the pass");
    let deleted: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.method.as_str() == "DELETE")
        .map(|request| request.url.path().to_owned())
        .collect();
    assert_eq!(
        deleted,
        [
            compute("global/images/old-image"),
            String::from("/storage/v1/b/old-bucket/o/a%2Fb"),
            String::from("/storage/v1/b/old-bucket"),
            compute("zones/us-central1-a/instances/old-mail"),
            compute("zones/us-central1-a/disks/old-data"),
            compute("regions/us-central1/resourcePolicies/old-nightly"),
            compute("global/firewalls/old-ssh"),
            compute("regions/us-central1/addresses/old-mail"),
            compute("regions/us-central1/subnetworks/old-a"),
            compute("global/networks/old"),
        ]
    );
}
