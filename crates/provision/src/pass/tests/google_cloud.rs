//! A Google Cloud project's resources, which the cluster's cloud hosts declare, planned and
//! changed against Compute Engine and Cloud Storage served on loopback, in the pass's order.

use std::collections::BTreeMap;

use google_cloud_auth::credentials::anonymous;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Accounts, Clients, pass, words};
use crate::Declaration;
use crate::fixtures::{PROJECT, compute, declared, dev, done, mark, ops};
use crate::google_cloud::{self, Architecture, Client, Cluster, Host};
use crate::resource::Provider;

/// The project's account of `declaration`, against Compute and Cloud Storage at `server`.
fn accounts(declaration: &Declaration, server: &MockServer) -> Accounts<'static> {
    let storage = format!("{}/", server.uri());
    let client = Client::at(
        PROJECT,
        dev(),
        anonymous::Builder::new().build(),
        (&server.uri(), &storage),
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
/// one of no cluster's; of `dev`'s host `forge` the instance alone, or with its address and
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
    let instance = |name: &str, description: Option<&str>| {
        json!({ "name": name, "description": description, "status": "RUNNING", "zone": zone,
                "machineType": "zones/us-central1-a/machineTypes/c4a-standard-4",
                "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64" }] })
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
                { "name": "locket", "autoCreateSubnetworks": true, "mtu": 1500 },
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
                instance("locket-build", None),
            ] } } }),
        ),
        ("global/images", json!({ "items": [kept(&ops())] })),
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
}

/// Returns the image `cluster` keeps, as Compute lists it.
fn kept(cluster: &Cluster) -> Json {
    json!({ "name": format!("{}-0c1n8wqpamqvbxd2fbm1nh0yzynvl2fb", cluster.name),
            "description": mark(cluster), "architecture": "ARM64", "status": "READY" })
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

// A project whose hosts of the cluster were all removed holds each of their objects undeclared,
// each removed: the instance is deleted first, then its firewall rule and address, then the
// cluster's network, with the images the cluster keeps. Another cluster's network, instance,
// address, firewall rule and kept image in the same project, and an object of no cluster, are
// neither listed nor deleted.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_clusters_objects_are_deleted_and_no_others() {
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
