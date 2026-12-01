//! A Google Cloud project's resources, which the cluster's cloud hosts declare, planned and
//! changed against Compute Engine and Cloud Storage served on loopback, in the pass's order.

use std::collections::BTreeMap;

use google_cloud_auth::credentials::anonymous;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{Accounts, Clients, pass, words};
use crate::google_cloud::{self, Architecture, Client, Host};
use crate::resource::Provider;
use crate::{Declaration, Source};

const PROJECT: &str = "acme-infra";

/// Returns `path` of Compute's API in the project.
fn compute(path: &str) -> String {
    format!("/compute/v1/projects/{PROJECT}/{path}")
}

/// The project's declaration, its resources declared by `hosts`.
fn declaration(hosts: Vec<Host>) -> Declaration {
    Declaration::new([Source {
        provider: "google-cloud",
        account: PROJECT,
        default: "",
        files: BTreeMap::new(),
    }])
    .and_then(|declaration| declaration.with_hosts(hosts))
    .expect("the declaration")
}

/// The project's account of `declaration`, against Compute and Cloud Storage at `server`.
fn accounts(declaration: &Declaration, server: &MockServer) -> Accounts<'static> {
    let storage = format!("{}/", server.uri());
    let client = Client::at(
        PROJECT,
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

/// An operation Compute answers done.
fn done() -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(json!({ "name": "operation-1", "status": "DONE" }))
}

/// Mounts what the project holds, read `reads` times: the network, and of the host `forge` the
/// instance alone, or with its address and firewall rule when `whole`.
async fn serve(server: &MockServer, whole: bool, reads: u64) {
    let answer = |body: Json| ResponseTemplate::new(200).set_body_json(body);
    let region =
        format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/regions/us-central1");
    let addresses = if whole {
        json!([{ "name": "belmont-forge", "address": "203.0.113.7", "addressType": "EXTERNAL",
                 "networkTier": "PREMIUM", "region": region }])
    } else {
        json!([])
    };
    let firewalls = if whole {
        json!([{ "name": "belmont-forge",
                 "allowed": [{ "IPProtocol": "udp", "ports": ["23566"] }],
                 "sourceRanges": ["0.0.0.0/0"], "targetTags": ["belmont-forge"] }])
    } else {
        json!([])
    };
    for (list, body) in [
        (
            "global/networks",
            json!({ "items": [{ "name": "belmont", "autoCreateSubnetworks": true, "mtu": 1500 }] }),
        ),
        (
            "aggregated/addresses",
            json!({ "items": { "regions/us-central1": { "addresses": addresses } } }),
        ),
        ("global/firewalls", json!({ "items": firewalls })),
        (
            "aggregated/instances",
            json!({ "items": { "zones/us-central1-a": { "instances": [{
                "name": "belmont-forge", "status": "RUNNING",
                "zone": format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}/zones/us-central1-a"),
                "machineType": "zones/us-central1-a/machineTypes/c4a-standard-4",
                "disks": [{ "boot": true, "diskSizeGb": "100", "architecture": "ARM64" }],
            }] } } }),
        ),
        ("global/images", json!({ "items": [] })),
    ] {
        Mock::given(method("GET"))
            .and(path(compute(list)))
            .respond_with(answer(body))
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
        .and(body_partial_json(
            json!({ "name": "belmont-forge", "addressType": "EXTERNAL" }),
        ))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("regions/us-central1/addresses/belmont-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "belmont-forge", "addressType": "EXTERNAL", "networkTier": "PREMIUM",
            "region": "regions/us-central1", "address": "203.0.113.7",
        })))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(compute("global/firewalls")))
        .respond_with(done())
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(compute("global/firewalls/belmont-forge")))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "name": "belmont-forge",
            "allowed": [{ "IPProtocol": "udp", "ports": ["23566"] }],
            "sourceRanges": ["0.0.0.0/0"], "targetTags": ["belmont-forge"],
        })))
        .expect(1)
        .mount(&server)
        .await;
    let declaration = declaration(vec![forge()]);
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    assert_eq!(
        words(&plan),
        [
            "google-cloud/acme-infra/address/us-central1/belmont-forge new",
            "google-cloud/acme-infra/firewall/belmont-forge new",
        ]
    );
    let (passed, lines) = pass(&accounts, &plan, false).await;
    passed.expect("the pass");
    let made: Vec<String> = lines
        .iter()
        .map(|line| line.split(' ').take(2).collect::<Vec<_>>().join(" "))
        .collect();
    assert_eq!(
        made,
        [
            "google-cloud/acme-infra/address/us-central1/belmont-forge created",
            "google-cloud/acme-infra/firewall/belmont-forge created",
        ]
    );
}

// A project whose hosts were all removed holds each of their objects undeclared, each removal
// asked: agreed, the instance is deleted first, then its firewall rule and address, then the
// network.
#[tokio::test(flavor = "multi_thread")]
async fn a_removed_hosts_objects_are_deleted_in_reverse_order() {
    let server = MockServer::start().await;
    serve(&server, true, 3).await;
    for deleted in [
        "zones/us-central1-a/instances/belmont-forge",
        "global/firewalls/belmont-forge",
        "regions/us-central1/addresses/belmont-forge",
        "global/networks/belmont",
    ] {
        Mock::given(method("DELETE"))
            .and(path(compute(deleted)))
            .respond_with(done())
            .expect(1)
            .mount(&server)
            .await;
    }
    let declaration = declaration(Vec::new());
    let accounts = accounts(&declaration, &server);
    let plan = accounts.plan().await;
    let questions: Vec<String> = plan
        .questions()
        .map(|question| question.to_string())
        .collect();
    assert_eq!(
        questions,
        [
            "delete google-cloud/acme-infra/instance/belmont-forge",
            "delete google-cloud/acme-infra/firewall/belmont-forge",
            "delete google-cloud/acme-infra/address/us-central1/belmont-forge",
            "delete google-cloud/acme-infra/network/belmont",
        ]
    );
    let (passed, _) = pass(&accounts, &plan, false).await;
    passed.expect("nothing agreed, nothing deleted");
    let (passed, lines) = pass(&accounts, &plan, true).await;
    passed.expect("the pass");
    let deleted: Vec<String> = server
        .received_requests()
        .await
        .expect("requests")
        .iter()
        .filter(|request| request.method.as_str() == "DELETE")
        .map(|request| {
            let kind = request.url.path().rsplit('/').nth(1).unwrap_or_default();
            kind.to_owned()
        })
        .collect();
    assert_eq!(deleted, ["instances", "firewalls", "addresses", "networks"]);
    assert_eq!(lines.len(), 4, "{lines:?}");
}
