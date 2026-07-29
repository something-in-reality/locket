//! The rendered document is the interface between palm and tofu, so it is
//! held whole against a committed fixture rather than probed for substrings:
//! every field in it is a rule the provider or the import round trip imposes,
//! and a change to any of them is a change to the ceremony.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use palm::cloud::gcp::render::{self, Instance, Plan};

fn instances() -> Vec<Instance> {
    vec![Instance {
        host: "cloud-1".into(),
        zone: "us-central1-a".into(),
        machine_type: "e2-small".into(),
        image: "belmont-9f86d081884c7d659a2feaa0c55ad015".into(),
        disk_gb: 20,
    }]
}

fn document(held: &BTreeSet<String>) -> String {
    render::document(&Plan {
        project: "nodal-cogency-503823-d1",
        cluster: "dev",
        region: "us-central1",
        instances: instances(),
        held,
    })
    .expect("render")
}

fn fixture(name: &str) -> PathBuf {
    [env!("CARGO_MANIFEST_DIR"), "tests", "fixtures", name]
        .iter()
        .collect()
}

/// The whole document a cluster with one cloud host and nothing standing
/// renders to. `BLESS=1` re-authors it after an intentional change.
#[test]
fn the_render_is_the_document_tofu_reads() {
    let rendered = document(&BTreeSet::new());
    let path = fixture("cluster.tf.json");
    if std::env::var_os("BLESS").is_some() {
        fs::write(&path, &rendered).expect("bless the render");
    }
    let committed = fs::read_to_string(&path).expect("the committed render");
    assert_eq!(
        rendered,
        committed,
        "{} is not what the render authors — BLESS=1 re-authors it",
        path.display()
    );
    // Nothing stands, so nothing is imported.
    assert!(!rendered.contains("\"import\""));
}

/// Discovery finds the network plane by name, because none of it can carry a
/// label. What it found is imported and nothing else is: an existing resource
/// left out of the import is one the apply tries to create a second time.
#[test]
fn every_name_discovery_found_is_imported() {
    let held = BTreeSet::from([
        "belmont-dev".to_string(),
        "belmont-dev-us-central1".to_string(),
        "belmont-dev-mesh".to_string(),
        "belmont-dev-cloud-1".to_string(),
    ]);
    let rendered: serde_json::Value =
        serde_json::from_str(&document(&held)).expect("the render is json");
    assert_eq!(
        rendered["import"],
        serde_json::json!([
            {
                "to": "google_compute_network.belmont",
                "id": "projects/nodal-cogency-503823-d1/global/networks/belmont-dev",
            },
            {
                "to": "google_compute_subnetwork.belmont",
                "id": "projects/nodal-cogency-503823-d1/regions/us-central1/subnetworks/\
                       belmont-dev-us-central1",
            },
            {
                "to": "google_compute_firewall.mesh",
                "id": "projects/nodal-cogency-503823-d1/global/firewalls/belmont-dev-mesh",
            },
            {
                "to": "google_compute_instance.cloud_1",
                "id": "projects/nodal-cogency-503823-d1/zones/us-central1-a/instances/\
                       belmont-dev-cloud-1",
            },
        ])
    );
}

/// A partial world imports exactly its part: the names are the reconciliation,
/// and a name that is not there is a resource to create.
#[test]
fn a_name_that_is_not_held_is_created_not_imported() {
    let held = BTreeSet::from([
        "belmont-dev".to_string(),
        // A near miss from another cluster, and a resource of ours that is
        // not there yet.
        "belmont-dev2-mesh".to_string(),
    ]);
    let rendered: serde_json::Value =
        serde_json::from_str(&document(&held)).expect("the render is json");
    let imported: Vec<&str> = rendered["import"]
        .as_array()
        .expect("one import")
        .iter()
        .map(|block| block["to"].as_str().expect("an address"))
        .collect();
    assert_eq!(imported, ["google_compute_network.belmont"]);
}
