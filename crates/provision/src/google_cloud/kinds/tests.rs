//! The Google Cloud kinds against Compute Engine and Cloud Storage served on loopback: each
//! kind's list read into `Held`, its create, update and delete as requests, the mark's filtering,
//! and the plan of a small project.

use std::fmt;

use expect_test::expect;
use serde_json::{Value as Json, json};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;
use crate::engine::{Accounts, Held, Kind, Listing, observe, plan, render};
use crate::fixtures::{PROJECT, compute, dev, done, mark, ops};
use crate::google_cloud::Architecture;
use crate::google_cloud::tests::{
    DIGEST, Disks, client, error, forge, held_address, held_bucket, held_firewall, held_image,
    held_instance, held_named, held_volume, serve_held, serve_instance, serve_machine,
    serve_unstage, serve_upload,
};

/// A throwaway RSA key for these tests, which opens nothing.
const KEY: &str = "-----BEGIN PRIVATE KEY-----\nMIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQCE7aM/D6/DiJF5\n3azqaOePiEtCNtpTE+54Tok+fSJ9V7TOwL4SSNXVESjkYWhz/MepeXF6Q/u4Z1aG\n5B8JBIqsHmH7IUIebHRwFJ6bolBvJsl4zFvgvnQ9jE4+djhYFw4WIlZBwTGr9Ln/\nowUGdLaTd08MD/dPlYCgW6egzzV/jqCTHFFxk4LSLU3ydeapFRQeQgo7RJmCnFNr\np/dnyrpgpuEFPq2AaV+0aVGO9lStxemi2iANGFTzSwdoIBu7T/Qx9Uq5t9jjIU6k\n7wr+SiCOTr7T4Ih4/WHVEoGFSYveAZDSUZDCH/ul1i5d0JyZsswlxJLvc6i74Tua\ncpR45i1NAgMBAAECggEABKp2lP1CbuNc6LqPVX6fYd/+dSFuRaDCFQEOJJCgPdST\nZcCbtsjyNNE3V8W4hv4CyWtqiYiF27wRtVjEmfgJznzD0JyjIwlRmbH5TfojK7VX\nStpMEbzshaxmfkO2HzwEywZ1mEegtWVvuu4T16+QBFW+FZp8S29N36DNsBhd3a9o\nUkXLsdOz1lltlaOzMxKL4fitxZOIy5P6Z0R97nPAMPj1lEXwhA3+agzy8Tbr6XRO\nM21kV8sND2gcvdaFZZ1wUPWerNhEiSkUrQGtYICq7U+d+8H3WjqGM8haGY5PzOWH\npViFoSN66Ch25V4MYN+QX6FIxnBTHrNln0PEA1EtAQKBgQC5D2hGuATJUq885If2\n96ebkBWhn6DcDZyuHr+Z/yEpiHofiwikcJmXSOT7grSduOx9R1/Qx7g9/2VVLTRN\nWdULRYz0c3IG/45YsyN0D195Sre38OKLjYX4pNhP2mhI9+WLNkplILc94S/HN0uq\n2LR8gTgox4wowpU1Dc6DD547AQKBgQC34litIdPSjSObYOif2/eGfu+6IcGMCrHV\n4YRdYh2yKlqt12kUSEiulb24bQCuoLmmYfQrN8Ez0vUc08IZheJ+C5Qb3JDjHkzF\nEpTIWAREzX7SRUZNoK87bo6V0ZPLfoytfUNFcFP8SIFzP2PMNTCNhQmElMkwH647\nEu9ejPRuTQKBgH1BhmzHRMYXJvDqJXTtbw6F2X5JkxEeTXw0566N1p5L94y+CB10\n8SBKgGITt7hBYB/zXVDsvTGJWcbrD8mDEgXND3itYvKFqo0ywr5dYVuxTOQ9MLkQ\nEyuWN6rkw00QLNeq6XPFTwGdFz+Zl6eNgav7sk03sxArk94S+EIRIiIBAoGANTcF\n3qTJfkdmJJM4/vpTedLGYaFfN73olTL8cWHxohvrvh92w23fytZ+3x58cg0FbQcv\n+EncWbkVQlBt/aDnWP7Uz/NW4sNkCCxGbmw6YAbwSr3NiK2VyKdIEEdkdCGdaJ+1\nliTZyUraW5Xetbw23t2/UWUVjB2++E2UhFJacokCgYBwcwQ+EOkVtciIMsoi6lAx\nqa86h2P3CUR0tAhDeNC0A9/AtaW+iVyBpTQyHyASGdHfVPtZcbIAjnCcxIHONlCw\n8/Djwwwr20UzJ5TBNdmDPZ8O9Jr5Xbo2wCMeaYLQOwFs7FZoYHSHbzcackzvRA4s\n/5qINdrCJgtkv79AxhdX9A==\n-----END PRIVATE KEY-----\n";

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
    let listing = Network::list(&c).await.expect("a list");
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
        json!({ "items": [{ "name": "dev-kept", "description": ours }] }),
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
    let listing = Address::list(&c).await.expect("a list");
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
    let listing = Firewall::list(&c).await.expect("a list");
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
    let listing = Instance::list(&c).await.expect("a list");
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
    let failure = Firewall::list(&client(&server, None)).await;
    assert!(
        matches!(failure, Err(Failure::Refused(ref why)) if why.contains("someone-else")),
        "{failure:?}"
    );
}

// The project's plan against what it holds: what the declaration names and Compute agrees with
// is unchanged, a held instance of another machine type is updated, and what is of no mark is
// deleted, instances first, then firewall rules, addresses and networks.
#[tokio::test(flavor = "multi_thread")]
async fn a_project_plans_against_what_it_holds() {
    let server = MockServer::start().await;
    let ours = mark(&dev());
    serve(
        &server,
        &compute("global/networks"),
        json!({ "items": [{ "name": "default", "autoCreateSubnetworks": true },
                          network("dev", Some(&ours))] }),
    )
    .await;
    serve(
        &server,
        &compute("aggregated/addresses"),
        json!({ "items": { "regions/us-central1": { "addresses": [
            held_address("dev-forge", Some(&ours)), held_address("locket-forge", None),
        ] } } }),
    )
    .await;
    serve(
        &server,
        &compute("global/firewalls"),
        json!({ "items": [held_firewall("dev-forge", Some(&ours))] }),
    )
    .await;
    let mut instance = held_named("dev-forge", Some(&ours));
    instance["machineType"] = json!("zones/us-central1-a/machineTypes/c4a-standard-2");
    serve(
        &server,
        &compute("aggregated/instances"),
        json!({ "items": { "zones/us-central1-a": { "instances": [
            instance, held_named("locket-build", None),
        ] } } }),
    )
    .await;
    let file = Account {
        locket: dev(),
        hosts: vec![forge()],
        endpoints: Endpoints {
            compute: server.uri(),
            storage: format!("{}/", server.uri()),
            iam: format!("{}/", server.uri()),
        },
    };
    let key = json!({
        "type": "service_account", "project_id": PROJECT, "private_key_id": "test",
        "private_key": KEY, "client_email": format!("deploy@{PROJECT}.iam.gserviceaccount.com"),
        "client_id": "1", "token_uri": format!("{}/token", server.uri()),
    });
    Mock::given(method("POST"))
        .and(path("/token"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "access_token": "token", "token_type": "Bearer", "expires_in": 3600,
        })))
        .mount(&server)
        .await;
    let mut accounts = Accounts::new();
    accounts
        .add::<GoogleCloud>(
            PROJECT,
            &toml::to_string(&file).expect("a file"),
            key.to_string().into(),
        )
        .expect("the account");
    let plan = plan(&accounts, &observe(&accounts).await);
    expect![[r#"
        google-cloud/acme-infra/instance/forge update machineType: c4a-standard-2 -> c4a-standard-4
        google-cloud/acme-infra/instance/undeclared/us-central1-a/locket-build delete
        google-cloud/acme-infra/address/undeclared/us-central1/locket-forge delete
        google-cloud/acme-infra/network/undeclared/default delete
    "#]]
    .assert_eq(&render(&plan));
}

#[test]
fn a_file_without_its_locket_does_not_read() {
    let mut accounts = Accounts::new();
    let added = accounts.add::<GoogleCloud>(PROJECT, "", "{}".to_owned().into());
    assert!(matches!(added, Err(crate::engine::Error::File { .. })));
}
