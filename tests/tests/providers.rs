//! The providers on the test locket, each test named as the rule it states.
//!
//! The operator's kernel runs the providers a test names, as the command's does, and sends each
//! plan and apply. Each vendor is a stand-in: [`Cloudflare`] and [`Google`] answer their APIs
//! from an account in memory, and the Mac's directory of guests is a directory of the host. Each
//! component is declared with the memory and grants its `component.toml` states, and the
//! directories its settings name; the components are built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

use std::collections::BTreeMap;
use std::io::{Cursor, Read as _};
use std::sync::{Arc, Mutex};

use expect_test::expect;
use http::{Method, StatusCode};
use kernel::Kernel;
use kernel::test::Locket;
use schema::declaration::Setting;
use schema::native::Request;
use schema::provider::dns::{self, Kind, Record};
use schema::provider::machine::{self, Machine, Ports};
use schema::{Error, Name};
use serde_json::json;

use common::{ask, requirements, source, wasm, worlds};

use crate::vendors::{
    ADDRESS, Cloudflare, DISK, Google, PROJECT, SERVICE_ACCOUNT_KEY, credential, disk, esp, frame,
};

mod common;
mod vendors;

/// The directories of the operator's kernel, which runs the providers.
const OPERATOR: &str = "operator";

/// The provider of DNS records.
const CLOUDFLARE: &str = "cloudflare";

/// The provider of machines and buckets in a Google Cloud project.
const GOOGLE_CLOUD: &str = "google-cloud";

/// The provider of a Mac's guests.
const HYPERVISOR: &str = "hypervisor";

/// The locket's mark on what its providers make.
const MARK: &str = "locket test";

/// The directory of images the providers that make machines read.
const IMAGES: &str = "/images";

/// The Mac's directory of guests.
const GUESTS: &str = "/guests";

/// The image every machine is made from.
const IMAGE: &str = "aarch64-linux.raw.zst";

/// A test locket running providers, and their vendors' accounts.
struct Test {
    locket: Locket,
    operator: Kernel,
    cloudflare: Arc<Mutex<Cloudflare>>,
    google: Arc<Mutex<Google>>,
}

/// Returns the test locket and its operator's kernel, which runs the providers `names`, with the
/// image written in [`IMAGES`].
async fn built(names: &[&str]) -> Test {
    let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
    let google = Arc::new(Mutex::new(Google::default()));
    let mut builder = Locket::builder().seed(16);
    for host in requirements(&source(CLOUDFLARE)).grants.http {
        let account = cloudflare.clone();
        builder = builder.vendor(&host, move |request| {
            let answer = account
                .lock()
                .expect("the account is whole")
                .answer(&request);
            async move { answer }
        });
    }
    for host in requirements(&source(GOOGLE_CLOUD)).grants.http {
        let project = google.clone();
        builder = builder.vendor(&host, move |request| {
            let answer = project
                .lock()
                .expect("the project is whole")
                .answer(&request);
            async move { answer }
        });
    }
    let key = json!({
        "type": "service_account",
        "client_email": format!("locket@{PROJECT}.iam.gserviceaccount.com"),
        "private_key": SERVICE_ACCOUNT_KEY,
        "token_uri": "https://oauth2.googleapis.com/token",
    });
    let account = format!("{PROJECT}.toml");
    for &name in names {
        let settings: BTreeMap<String, String> = match name {
            CLOUDFLARE => vec![("token", "cloudflare-token".to_owned())],
            GOOGLE_CLOUD => vec![
                (account.as_str(), String::new()),
                ("token", key.to_string()),
                (provider::image::IMAGES, IMAGES.to_owned()),
            ],
            _ => vec![
                ("guests", GUESTS.to_owned()),
                (provider::image::IMAGES, IMAGES.to_owned()),
            ],
        }
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value))
        .collect();
        let requirements = requirements(&source(name));
        let grants = requirements
            .grants(&name.parse().expect("a name"), &settings)
            .unwrap_or_else(|error| panic!("`{name}`: {error}"));
        builder = builder
            .component(name, wasm(name), &[])
            .edit(name, move |component| {
                component.memory = requirements.memory;
                component.grants = grants;
                component.settings = settings
                    .into_iter()
                    .map(|(name, value)| (name, Setting::Value(value)))
                    .collect();
            });
    }
    let locket = builder.build().await;
    let directories = locket.directories(OPERATOR);
    let images = directories.root.join(IMAGES.trim_start_matches('/'));
    std::fs::create_dir_all(&images).expect("the directory of images");
    std::fs::write(images.join(IMAGE), frame(&disk())).expect("the image");
    let components: Vec<(Name, schema::declaration::Component)> = names
        .iter()
        .map(|&name| {
            let name: Name = name.parse().expect("a name");
            let component = locket.declaration().components[&name].clone();
            (name, component)
        })
        .collect();
    let granted = components
        .iter()
        .flat_map(|(_, component)| component.grants.filesystem.keys());
    for path in granted {
        let path = directories.root.join(path.trim_start_matches('/'));
        std::fs::create_dir_all(path).expect("a granted directory");
    }
    let operator = locket.operator(components, directories).await;
    let operator = operator
        .start()
        .await
        .expect("the operator's kernel starts");
    Test {
        locket,
        operator,
        cloudflare,
        google,
    }
}

impl Test {
    /// Sends `request` to the provider `component`, from the operator, and returns its answer.
    async fn ask<R: Request + Clone>(
        &self,
        component: &str,
        request: R,
    ) -> Result<R::Response, Error> {
        let component: Name = component.parse().expect("a component's name");
        ask(&self.operator, None, &component, request).await
    }

    /// Returns the Cloudflare account.
    fn cloudflare(&self) -> std::sync::MutexGuard<'_, Cloudflare> {
        self.cloudflare.lock().expect("the account is whole")
    }

    /// Returns the Google Cloud project.
    fn google(&self) -> std::sync::MutexGuard<'_, Google> {
        self.google.lock().expect("the project is whole")
    }
}

/// Returns a record of the zone.
fn record(name: &str, kind: Kind, value: &str) -> Record {
    Record {
        name: name.into(),
        kind,
        value: value.into(),
    }
}

/// Returns the records the tests state.
fn records() -> Vec<Record> {
    vec![
        record("www.example.org", Kind::A, "192.0.2.1"),
        record("example.org", Kind::Mx, "10 mail.example.org"),
        record("_dmarc.example.org", Kind::Txt, "v=DMARC1; p=reject"),
    ]
}

/// Returns the machine of the host `host`, its credential `credential`.
fn machine(host: &str, settings: &[(&str, &str)], credential: &[u8]) -> Machine {
    Machine {
        host: host.into(),
        platform: machine::Platform::Aarch64Linux,
        settings: settings
            .iter()
            .map(|&(name, value)| (name.to_owned(), value.to_owned()))
            .collect(),
        image: IMAGE.into(),
        credential: credential.to_vec(),
        addresses: Vec::new(),
        ports: Ports {
            tcp: vec![22, 443],
            udp: Vec::new(),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_plan_of_an_empty_account_lists_everything_declared_as_to_make_and_changes_nothing() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await
        .expect("a plan");
    assert_eq!(
        plan,
        records()
            .into_iter()
            .map(dns::Change::Create)
            .collect::<Vec<_>>()
    );
    let lines: Vec<String> = plan.iter().map(ToString::to_string).collect();
    expect![[r#"
        + www.example.org A 192.0.2.1
        + example.org MX 10 mail.example.org
        + _dmarc.example.org TXT v=DMARC1; p=reject"#]]
    .assert_eq(&lines.join("\n"));
    assert_eq!(test.cloudflare().writes(), []);
    assert!(test.cloudflare().records.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn apply_makes_exactly_the_plan_s_changes_marked_and_a_second_plan_is_empty() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await
        .expect("a plan");
    let outcomes = test
        .ask(
            CLOUDFLARE,
            dns::Apply {
                changes: plan.to_vec(),
            },
        )
        .await
        .expect("an apply");
    assert_eq!(
        outcomes,
        records()
            .into_iter()
            .map(dns::Outcome::Made)
            .collect::<Vec<_>>()
    );
    let writes = test.cloudflare().writes();
    assert_eq!(
        writes,
        vec![(Method::POST, "zones/z1/dns_records".to_owned()); 3]
    );
    let held = test.cloudflare().records.clone();
    assert_eq!(held.len(), 3);
    assert!(
        held.iter().all(|record| record["comment"] == MARK),
        "{held:?}"
    );
    assert_eq!(
        test.ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec()
            }
        )
        .await,
        Ok(Vec::new())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thing_the_provider_did_not_mark_is_never_changed_or_deleted_and_a_declared_name_it_holds_is_refused()
 {
    let test = built(&[CLOUDFLARE]).await;
    test.cloudflare()
        .hold("A", "www.example.org", "198.51.100.7", None);
    test.cloudflare().hold(
        "A",
        "other.example.org",
        "198.51.100.8",
        Some("locket elsewhere"),
    );
    let held = test.cloudflare().records.clone();
    let refused = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
    let mail = [record("mail.example.org", Kind::A, "192.0.2.2")];
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: mail.to_vec(),
            },
        )
        .await;
    assert_eq!(plan, Ok(vec![dns::Change::Create(mail[0].clone())]));
    let other = record("other.example.org", Kind::A, "198.51.100.8");
    let forged = [
        dns::Change::Update(dns::Update {
            from: other.clone(),
            to: record("other.example.org", Kind::A, "192.0.2.9"),
        }),
        dns::Change::Delete(other),
        dns::Change::Delete(record("www.example.org", Kind::A, "198.51.100.7")),
    ];
    let outcomes = test
        .ask(
            CLOUDFLARE,
            dns::Apply {
                changes: forged.to_vec(),
            },
        )
        .await
        .expect("an apply");
    assert!(
        matches!(outcomes[0], dns::Outcome::Failed(_)),
        "{outcomes:?}"
    );
    assert_eq!(test.cloudflare().writes(), []);
    assert_eq!(test.cloudflare().records, held);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thing_marked_and_no_longer_declared_is_planned_as_a_deletion() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await
        .expect("a plan");
    test.ask(
        CLOUDFLARE,
        dns::Apply {
            changes: plan.to_vec(),
        },
    )
    .await
    .expect("an apply");
    let kept = &records()[..1];
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: (kept).to_vec(),
            },
        )
        .await
        .expect("a plan");
    let deleted: Vec<dns::Change> = records()[1..]
        .iter()
        .cloned()
        .map(dns::Change::Delete)
        .collect();
    assert_eq!(plan, deleted);
    assert_eq!(
        test.ask(
            CLOUDFLARE,
            dns::Apply {
                changes: plan.to_vec()
            }
        )
        .await,
        Ok(vec![dns::Outcome::Deleted, dns::Outcome::Deleted])
    );
    assert_eq!(test.cloudflare().records.len(), 1);
    assert_eq!(
        test.ask(
            CLOUDFLARE,
            dns::Plan {
                records: (kept).to_vec()
            }
        )
        .await,
        Ok(Vec::new())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_record_is_written_to_the_zone_whose_name_is_its_longest_suffix_and_one_of_no_zone_is_refused()
 {
    let test = built(&[CLOUDFLARE]).await;
    test.cloudflare().zones.extend([
        ("z2".to_owned(), "example.com".to_owned()),
        ("z3".to_owned(), "dev.example.org".to_owned()),
    ]);
    let stated = [
        record("www.example.org", Kind::A, "192.0.2.1"),
        record("example.com", Kind::Mx, "10 mail.example.com"),
        record("a.dev.example.org", Kind::A, "192.0.2.2"),
    ];
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: stated.to_vec(),
            },
        )
        .await
        .expect("a plan");
    let outcomes = test
        .ask(
            CLOUDFLARE,
            dns::Apply {
                changes: plan.to_vec(),
            },
        )
        .await
        .expect("an apply");
    assert_eq!(
        outcomes,
        stated
            .iter()
            .cloned()
            .map(dns::Outcome::Made)
            .collect::<Vec<_>>()
    );
    let written: Vec<(Method, String)> = ["z1", "z2", "z3"]
        .map(|zone| (Method::POST, format!("zones/{zone}/dns_records")))
        .into();
    assert_eq!(test.cloudflare().writes(), written);
    assert_eq!(
        test.ask(
            CLOUDFLARE,
            dns::Plan {
                records: stated.to_vec()
            }
        )
        .await,
        Ok(Vec::new())
    );
    let elsewhere = [record("www.example.net", Kind::A, "192.0.2.3")];
    let refused = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: elsewhere.to_vec(),
            },
        )
        .await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_vendor_s_rate_limit_is_retry_and_a_refused_request_is_reject_with_the_vendor_s_reason() {
    let test = built(&[CLOUDFLARE]).await;
    let limited = json!({ "success": false, "errors": [{ "code": 971, "message": "Please wait and consider throttling your request speed" }] });
    test.cloudflare().answer = Some((StatusCode::TOO_MANY_REQUESTS, limited));
    let retried = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await;
    assert!(matches!(retried, Err(Error::Retry(_))), "{retried:?}");
    let refused = json!({ "success": false, "errors": [{ "code": 9109, "message": "Invalid access token" }] });
    test.cloudflare().answer = Some((StatusCode::FORBIDDEN, refused));
    let rejected = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await;
    assert!(
        matches!(&rejected, Err(Error::Reject(reason)) if reason.contains("9109: Invalid access token")),
        "{rejected:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn google_cloud_makes_a_machine_with_its_host_s_credential_on_a_volume_of_its_own() {
    let test = built(&[GOOGLE_CLOUD]).await;
    let settings = [
        ("zone", "us-central1-a"),
        ("machine-type", "c4a-standard-1"),
    ];
    let forge = machine("forge", &settings, b"the credential of forge");
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: (std::slice::from_ref(&forge)).to_vec(),
            },
        )
        .await;
    assert_eq!(plan, Ok(vec![machine::Change::Create(forge.clone())]));
    let outcomes = test
        .ask(
            GOOGLE_CLOUD,
            machine::Apply {
                changes: [machine::Change::Create(forge.clone())].to_vec(),
            },
        )
        .await;
    let Ok([machine::Outcome::Made(made)]) = outcomes.as_deref() else {
        panic!("one machine is made: {outcomes:?}");
    };
    assert_eq!(
        (made.host.as_str(), made.credential.as_slice()),
        ("forge", &b""[..])
    );
    assert_eq!(made.addresses.first().map(String::as_str), Some(ADDRESS));
    let (volume, instance) = {
        let google = test.google();
        let volume = google
            .uploaded
            .iter()
            .find(|(object, _)| object == "volume.tar.gz");
        let volume = volume
            .expect("the credential's volume is uploaded")
            .1
            .clone();
        (volume, google.instances["test-forge"].clone())
    };
    assert_eq!(instance["labels"]["locket"], "test");
    assert_eq!(
        instance["disks"][1]["initializeParams"]["sourceImage"],
        format!("projects/{PROJECT}/global/images/test-forge-volume")
    );
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(volume.as_slice()));
    let mut entries = archive.entries().expect("the archive's entries");
    let mut entry = entries.next().expect("one entry").expect("an entry");
    let mut fat = vec![0; provider::disk::VOLUME as usize];
    entry.read_exact(&mut fat).expect("the volume");
    assert_eq!(credential(Cursor::new(fat)), b"the credential of forge");
    assert!(
        test.google().buckets.is_empty(),
        "the staging bucket is deleted"
    );
    assert_eq!(
        test.ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: (std::slice::from_ref(&forge)).to_vec()
            }
        )
        .await,
        Ok(Vec::new())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn hypervisor_makes_a_guest_with_its_host_s_credential_on_its_esp_and_deletes_it_once_undeclared()
 {
    let test = built(&[HYPERVISOR]).await;
    let dev = machine("dev", &[], b"the credential of dev");
    let plan = test
        .ask(
            HYPERVISOR,
            machine::Plan {
                machines: (std::slice::from_ref(&dev)).to_vec(),
            },
        )
        .await;
    assert_eq!(plan, Ok(vec![machine::Change::Create(dev.clone())]));
    let outcomes = test
        .ask(
            HYPERVISOR,
            machine::Apply {
                changes: [machine::Change::Create(dev.clone())].to_vec(),
            },
        )
        .await;
    let made = Machine {
        credential: Vec::new(),
        ..dev.clone()
    };
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Made(made.clone())]));
    let guest = test
        .locket
        .directories(OPERATOR)
        .root
        .join(GUESTS.trim_start_matches('/'))
        .join("dev");
    let written = std::fs::read(guest.join("disk.raw")).expect("the guest's disk");
    assert_eq!(written.len(), DISK);
    assert_eq!(
        credential(Cursor::new(esp(written))),
        b"the credential of dev"
    );
    let marked = std::fs::read_to_string(guest.join("locket.json")).expect("the guest's mark");
    assert!(
        marked.contains(MARK) && !marked.contains("credential"),
        "{marked}"
    );
    assert_eq!(
        test.ask(
            HYPERVISOR,
            machine::Plan {
                machines: (std::slice::from_ref(&dev)).to_vec()
            }
        )
        .await,
        Ok(Vec::new())
    );
    let plan = test
        .ask(
            HYPERVISOR,
            machine::Plan {
                machines: [].to_vec(),
            },
        )
        .await;
    assert_eq!(plan, Ok(vec![machine::Change::Delete(made.clone())]));
    let outcomes = test
        .ask(
            HYPERVISOR,
            machine::Apply {
                changes: [machine::Change::Delete(made)].to_vec(),
            },
        )
        .await;
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Deleted]));
    assert!(!guest.exists(), "the guest's directory is deleted");
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    worlds(&[CLOUDFLARE, GOOGLE_CLOUD, HYPERVISOR].map(|name| (name, source(name)))).await;
}
