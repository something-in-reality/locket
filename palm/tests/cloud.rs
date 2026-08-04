//! The rendered document is the interface between palm and tofu, so it is
//! held whole against a committed fixture rather than probed for substrings:
//! every field in it is a rule the provider or the import round trip imposes,
//! and a change to any of them is a change to what the apply creates.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use anyhow::Result;
use palm::cloud::gcp::render::{self, Instance, Plan};
use palm::cloud::{Actual, CloudHost, ImageSpec, ImageState, Provider, Subnetwork};
use protocol::lock::Image;

/// The image name is the lock's, verbatim: `palm apply` records it there off
/// the disk `palm build` wrote, and the render never hashes anything.
fn instances() -> Vec<Instance> {
    vec![Instance {
        host: "cloud-1".into(),
        zone: "us-central1-a".into(),
        machine_type: "e2-small".into(),
        image: "belmont-dev-cloud-1-9f86d081884c7d65".into(),
        disk_gb: 20,
    }]
}

fn document(actual: &Actual) -> String {
    render::document(&Plan {
        project: "nodal-cogency-503823-d1",
        cluster: "dev",
        region: "us-central1",
        instances: instances(),
        actual,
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
    let rendered = document(&Actual::default());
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

/// Discovery finds the network resources by name, because none of them can
/// carry a label. What it found is imported and nothing else is: a resource
/// left out of the import is one the apply tries to create a second time.
#[test]
fn every_name_discovery_found_is_imported() {
    let actual = Actual {
        network: BTreeSet::from(["belmont-dev".to_string(), "belmont-dev-mesh".to_string()]),
        subnetworks: BTreeSet::from([Subnetwork {
            name: "belmont-dev-us-central1".into(),
            region: "us-central1".into(),
        }]),
        instances: vec![palm::cloud::Instance {
            name: "belmont-dev-cloud-1".into(),
            zone: "us-central1-a".into(),
        }],
        images: BTreeMap::new(),
    };
    let rendered: serde_json::Value =
        serde_json::from_str(&document(&actual)).expect("the render is json");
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

/// A partial read imports exactly its part: the names are the reconciliation,
/// and a name that is not there is a resource to create.
#[test]
fn a_name_that_is_not_held_is_created_not_imported() {
    let actual = Actual {
        network: BTreeSet::from([
            "belmont-dev".to_string(),
            // A near miss from another cluster, which shares the prefix and
            // is nobody's here. Discovery would not have returned it —
            // matching is exact — and the render would not use it either.
            "belmont-dev2-mesh".to_string(),
        ]),
        ..Actual::default()
    };
    let rendered: serde_json::Value =
        serde_json::from_str(&document(&actual)).expect("the render is json");
    let imported: Vec<&str> = rendered["import"]
        .as_array()
        .expect("one import")
        .iter()
        .map(|block| block["to"].as_str().expect("an address"))
        .collect();
    assert_eq!(imported, ["google_compute_network.belmont"]);
}

/// A subnetwork in a region the cluster has moved out of is not the one the
/// lock names, so the render creates the new one and imports nothing — and
/// the collection that follows the apply is what takes the old one away.
#[test]
fn a_subnetwork_in_another_region_is_not_this_plan_s() {
    let actual = Actual {
        subnetworks: BTreeSet::from([Subnetwork {
            name: "belmont-dev-australia-southeast1".into(),
            region: "australia-southeast1".into(),
        }]),
        ..Actual::default()
    };
    let rendered = document(&actual);
    assert!(!rendered.contains("\"import\""), "{rendered}");
    let rendered: serde_json::Value = serde_json::from_str(&rendered).expect("the render is json");
    assert_eq!(
        rendered["resource"]["google_compute_subnetwork"]["belmont"]["name"],
        "belmont-dev-us-central1"
    );
}

/// The boot disk is the placement's declared minimum, raised to the image's own
/// size when the image is larger: a disk cannot be smaller than what is
/// written onto it, and both numbers are the lock's.
#[test]
fn the_boot_disk_is_the_floor_the_image_raises() {
    let sized = |disk_gb| {
        let mut instances = instances();
        instances[0].disk_gb = disk_gb;
        let rendered: serde_json::Value = serde_json::from_str(
            &render::document(&Plan {
                project: "nodal-cogency-503823-d1",
                cluster: "dev",
                region: "us-central1",
                instances,
                actual: &Actual::default(),
            })
            .expect("render"),
        )
        .expect("the render is json");
        rendered["resource"]["google_compute_instance"]["cloud_1"]["boot_disk"][0]
            ["initialize_params"][0]
            .clone()
    };
    assert_eq!(sized(20)["size"], 20);
    assert_eq!(sized(100)["size"], 100);
    assert_eq!(sized(20)["type"], "pd-balanced");
    assert_eq!(sized(20)["image"], "belmont-dev-cloud-1-9f86d081884c7d65");
}

/// A cluster whose lock names no cloud host renders no network at all: what the
/// document does not declare is what the collection that follows takes away.
#[test]
fn an_empty_lock_renders_no_instance() {
    let rendered: serde_json::Value = serde_json::from_str(
        &render::document(&Plan {
            project: "nodal-cogency-503823-d1",
            cluster: "dev",
            region: "us-central1",
            instances: Vec::new(),
            actual: &Actual::default(),
        })
        .expect("render"),
    )
    .expect("the render is json");
    assert_eq!(
        rendered["resource"]["google_compute_instance"],
        serde_json::json!({})
    );
}

/// A provider that records what was asked of it, so the store's decisions can
/// be read without a network.
#[derive(Default)]
struct RecordingProvider {
    stored: RefCell<Vec<String>>,
}

impl Provider for RecordingProvider {
    fn ensure_store(&self, region: &str) -> Result<()> {
        self.stored.borrow_mut().push(format!("store {region}"));
        Ok(())
    }
    fn upload(&self, artifact: &str, _: &std::path::Path) -> Result<()> {
        self.stored.borrow_mut().push(format!("upload {artifact}"));
        Ok(())
    }
    fn ensure_image(&self, spec: &ImageSpec<'_>) -> Result<()> {
        self.stored
            .borrow_mut()
            .push(format!("image {} in {}", spec.name, spec.region));
        Ok(())
    }
    fn discover(&self) -> Result<Actual> {
        unreachable!("the store never discovers")
    }
    fn delete_image(&self, _: &str) -> Result<()> {
        unreachable!()
    }
    fn delete_instance(&self, _: &palm::cloud::Instance) -> Result<()> {
        unreachable!()
    }
    fn delete_firewall(&self, _: &str) -> Result<()> {
        unreachable!()
    }
    fn delete_subnetwork(&self, _: &Subnetwork) -> Result<()> {
        unreachable!()
    }
    fn delete_network(&self, _: &str) -> Result<()> {
        unreachable!()
    }
}

fn stored(state: Option<ImageState>, disk: Option<&std::path::Path>) -> Result<Vec<String>> {
    let image = Image {
        name: "belmont-dev-cloud-1-9f86d081884c7d65".into(),
        size_gb: 1,
    };
    let fields = BTreeMap::new();
    let host = CloudHost {
        name: "cloud-1",
        fields: &fields,
        architecture: palm::manifest::Architecture::X86_64,
        image: &image,
        disk: disk.map(std::path::Path::to_path_buf),
    };
    let actual = Actual {
        images: state
            .into_iter()
            .map(|state| (image.name.clone(), state))
            .collect(),
        ..Actual::default()
    };
    let provider = RecordingProvider::default();
    palm::cloud::store(&provider, &host, "australia-southeast1", &actual)?;
    Ok(provider.stored.into_inner())
}

/// Only READY is stored. A still-importing or failed name is one the chain
/// runs against, because the name existing says nothing about whether an
/// instance could ever be created from it.
#[test]
fn only_a_ready_image_counts_as_stored() {
    let mut disk = tempfile::NamedTempFile::new().expect("a disk");
    std::io::Write::write_all(&mut disk, b"a disk").expect("write");

    // Ready: the whole chain is skipped, and no artifact is looked for —
    // the lock carries the name and the size, so an apply from a machine
    // that never built the image still converges.
    assert_eq!(
        stored(Some(ImageState::Ready), None).expect("ready"),
        [""; 0]
    );

    for state in [None, Some(ImageState::Pending), Some(ImageState::Failed)] {
        let calls = stored(state, Some(disk.path())).expect("stored");
        assert_eq!(
            calls,
            [
                "store australia-southeast1",
                "upload belmont-dev-cloud-1-9f86d081884c7d65.tar.gz",
                "image belmont-dev-cloud-1-9f86d081884c7d65 in australia-southeast1",
            ],
            "{state:?}"
        );
    }

    // And an image that must be stored with no disk to store is refused by
    // name rather than by a failure deep in the upload — whether the apply
    // named a directory that does not hold it, or named none at all.
    let err = stored(None, Some(std::path::Path::new("absent.img")))
        .expect_err("no disk")
        .to_string();
    assert!(err.contains("apply never builds"), "{err}");
    assert!(err.contains("absent.img"), "{err}");

    let err = stored(None, None)
        .expect_err("no images directory")
        .to_string();
    assert!(err.contains("apply never builds"), "{err}");
    assert!(err.contains("--images"), "{err}");
}

/// A host that moved zones is imported where it is, so the one apply
/// replaces it. Imported where it is wanted, the import would fail; not
/// imported at all, the create would succeed beside the old machine and
/// nothing would ever collect it — its name is still one the lock names.
#[test]
fn an_instance_is_imported_at_the_zone_it_is_in() {
    let actual = Actual {
        instances: vec![palm::cloud::Instance {
            name: "belmont-dev-cloud-1".into(),
            zone: "us-central1-c".into(),
        }],
        ..Actual::default()
    };
    let rendered: serde_json::Value =
        serde_json::from_str(&document(&actual)).expect("the render is json");
    assert_eq!(
        rendered["import"][0]["id"],
        "projects/nodal-cogency-503823-d1/zones/us-central1-c/instances/belmont-dev-cloud-1"
    );
    assert_eq!(
        rendered["resource"]["google_compute_instance"]["cloud_1"]["zone"],
        "us-central1-a"
    );
}
