//! The providers on the test locket, each test named as the rule it states.
//!
//! The operator's kernel runs the providers a test names, as the command's does, and sends each
//! plan and apply. Each vendor is a stand-in: [`Cloudflare`], [`Google`] and [`Github`] answer
//! their APIs from an account in memory, and the Mac's directory of guests is a directory of the
//! host. Each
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
use schema::identity::{self, Id};
use schema::native::Request;
use schema::provider::account::{self, Change, Outcome};
use schema::provider::cost::{self, Charge, Month};
use schema::provider::dns::{self, Kind, Record};
use schema::provider::machine::{self, Machine, Ports};
use schema::{Error, Name};
use serde_json::json;

use common::{requirements, source, wasm, within, worlds};

use crate::vendors::{
    ADDRESS, Cloudflare, DISK, Github, Google, OWNER, PROJECT, SERVICE_ACCOUNT_KEY, ZONE,
    credential, disk, esp, frame,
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

/// The provider of GitHub's owners.
const GITHUB: &str = "github";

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
    github: Arc<Mutex<Github>>,
}

/// Returns the test locket and its operator's kernel, which runs the providers `names`, with the
/// image written in [`IMAGES`].
async fn built(names: &[&str]) -> Test {
    let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
    let google = Arc::new(Mutex::new(Google::default()));
    let github = Arc::new(Mutex::new(Github::default()));
    let mut builder = Locket::builder().seed(16);
    for host in requirements(&source(GITHUB)).grants.http {
        let account = github.clone();
        builder = builder.vendor(&host, move |request| {
            let answer = account
                .lock()
                .expect("the account is whole")
                .answer(&request);
            async move { answer }
        });
    }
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
            GITHUB => vec![("token", "github-token".to_owned())],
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
        github,
    }
}

impl Test {
    /// Returns the id of the locket `name` under the test locket's key.
    fn id(&self, name: &str) -> Id<identity::Locket> {
        let name: Name = name.parse().expect("a name");
        self.locket.root().child(&name).id()
    }

    /// Returns the test locket's id.
    fn locket_id(&self) -> Id<identity::Locket> {
        self.locket
            .root()
            .child(&self.locket.declaration().locket)
            .id()
    }

    /// Returns the locket's mark on what its providers make.
    fn mark(&self) -> String {
        provider::mark(&self.locket_id())
    }

    /// Returns the label Google Cloud's objects of the locket carry: its id in z-base-32.
    fn label(&self) -> String {
        self.locket_id().to_z32()
    }

    /// Sends `request` to the provider `component`, from the operator, and returns its answer.
    async fn ask<R: Request>(&self, component: &str, request: R) -> Result<R::Response, Error> {
        let component: Name = component.parse().expect("a component's name");
        let response = self.operator.request(None, &component, request);
        within(90, response).await.map(|response| response.value)
    }

    /// Returns the Cloudflare account.
    fn cloudflare(&self) -> std::sync::MutexGuard<'_, Cloudflare> {
        self.cloudflare.lock().expect("the account is whole")
    }

    /// Returns the Google Cloud project.
    fn google(&self) -> std::sync::MutexGuard<'_, Google> {
        self.google.lock().expect("the project is whole")
    }

    /// Returns the GitHub account.
    fn github(&self) -> std::sync::MutexGuard<'_, Github> {
        self.github.lock().expect("the account is whole")
    }

    /// Returns the plan of the account `account` of the provider `provider`, whose file's text is
    /// `file`.
    async fn plan(&self, provider: &str, account: &str, file: &str) -> Result<Vec<Change>, Error> {
        let plan = account::Plan {
            account: account.into(),
            settings: file.into(),
        };
        self.ask(provider, plan).await
    }

    /// Has the provider `provider` make `changes` in the account `account`.
    async fn apply(
        &self,
        provider: &str,
        account: &str,
        changes: Vec<Change>,
    ) -> Result<Vec<Outcome>, Error> {
        let apply = account::Apply {
            account: account.into(),
            changes,
        };
        self.ask(provider, apply).await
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

/// Returns the machine of the host `host`, its settings the table `settings` and its credential
/// `credential`.
fn machine(host: &str, settings: &str, credential: &[u8]) -> Machine {
    Machine {
        host: host.into(),
        platform: machine::Platform::Aarch64Linux,
        settings: settings.into(),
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
    let mark = test.mark();
    assert!(
        held.iter().all(|record| record["comment"] == mark),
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
    let elsewhere = provider::mark(&test.id("elsewhere"));
    test.cloudflare()
        .hold("A", "other.example.org", "198.51.100.8", Some(&elsewhere));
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
async fn a_record_whose_comment_is_the_locket_s_mark_followed_by_a_host_is_the_locket_s() {
    let test = built(&[CLOUDFLARE]).await;
    let marked = format!("{} mail", test.mark());
    test.cloudflare()
        .hold("A", "www.example.org", "192.0.2.1", Some(&marked));
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: records().to_vec(),
            },
        )
        .await
        .expect("a plan");
    let lines: Vec<String> = plan.iter().map(ToString::to_string).collect();
    expect![[r#"
        + example.org MX 10 mail.example.org
        + _dmarc.example.org TXT v=DMARC1; p=reject"#]]
    .assert_eq(&lines.join("\n"));
    let plan = test
        .ask(
            CLOUDFLARE,
            dns::Plan {
                records: Vec::new(),
            },
        )
        .await
        .expect("a plan");
    assert_eq!(plan, vec![dns::Change::Delete(records()[0].clone())]);
    let outcomes = test
        .ask(
            CLOUDFLARE,
            dns::Apply {
                changes: plan.to_vec(),
            },
        )
        .await;
    assert_eq!(outcomes, Ok(vec![dns::Outcome::Deleted]));
    assert!(test.cloudflare().records.is_empty());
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
    let forge = machine("forge", FORGE, CREDENTIAL);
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
    assert_eq!(instance["labels"]["locket"], test.label());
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
    let settings = r#"{ host = "laptop", memory = "8GiB", disk = "64GiB" }"#;
    let dev = machine("dev", settings, b"the credential of dev");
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
    let made_as: serde_json::Value = serde_json::from_str(&marked).expect("JSON");
    assert_eq!(made_as["mark"], test.mark());
    assert!(!marked.contains("credential"), "{marked}");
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
    let names = [CLOUDFLARE, GOOGLE_CLOUD, HYPERVISOR, GITHUB];
    worlds(&names.map(|name| (name, source(name)))).await;
}

/// The file of the zone [`ZONE`] the tests state.
const ZONE_FILE: &str = r#"
    settings = { ssl = "strict", min_tls_version = "1.2" }
    bot-management = { fight_mode = false, ai_training = "block" }
"#;

/// Has the zone hold `ssl` and `always_use_https` off, and Bot Fight Mode and JavaScript
/// detections on.
fn hold_zone(test: &Test) {
    let mut cloudflare = test.cloudflare();
    cloudflare.settings = BTreeMap::from([
        ("ssl".to_owned(), json!("off")),
        ("always_use_https".to_owned(), json!("off")),
    ]);
    cloudflare.bot_management = json!({
        "fight_mode": true, "ai_training": "disabled", "enable_js": true, "using_latest_model": null,
    });
}

/// Returns `outcomes` where each made its change.
fn made(outcomes: Result<Vec<Outcome>, Error>) -> Vec<Outcome> {
    let outcomes = outcomes.expect("an apply");
    let failed = |outcome: &Outcome| matches!(outcome, Outcome::Failed(_));
    assert!(!outcomes.iter().any(failed), "{outcomes:?}");
    outcomes
}

#[tokio::test(flavor = "multi_thread")]
async fn a_zone_s_settings_and_bot_management_are_planned_from_its_file_and_applied() {
    let test = built(&[CLOUDFLARE]).await;
    hold_zone(&test);
    let plan = test
        .plan(CLOUDFLARE, ZONE, ZONE_FILE)
        .await
        .expect("a plan");
    let lines: Vec<String> = plan.iter().map(ToString::to_string).collect();
    expect![[r#"
        + setting min_tls_version "1.2"
        ~ setting ssl "off" -> setting ssl "strict"
        ~ bot-management example.org {"ai_training":"disabled","fight_mode":true} -> bot-management example.org {"ai_training":"block","fight_mode":false}"#]]
    .assert_eq(&lines.join("\n"));
    assert_eq!(test.cloudflare().writes(), []);
    made(test.apply(CLOUDFLARE, ZONE, plan).await);
    assert_eq!(test.plan(CLOUDFLARE, ZONE, ZONE_FILE).await, Ok(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_provider_changes_nothing_its_file_does_not_state() {
    let test = built(&[CLOUDFLARE]).await;
    hold_zone(&test);
    let plan = test
        .plan(CLOUDFLARE, ZONE, ZONE_FILE)
        .await
        .expect("a plan");
    made(test.apply(CLOUDFLARE, ZONE, plan).await);
    {
        let cloudflare = test.cloudflare();
        assert_eq!(cloudflare.settings["always_use_https"], json!("off"));
        assert_eq!(cloudflare.bot_management["enable_js"], json!(true));
        let written: Vec<(Method, String)> = [
            (Method::PATCH, "zones/z1/settings/min_tls_version"),
            (Method::PATCH, "zones/z1/settings/ssl"),
            (Method::PUT, "zones/z1/bot_management"),
        ]
        .map(|(method, path)| (method, path.to_owned()))
        .into();
        assert_eq!(cloudflare.writes(), written);
        let put = json!({ "fight_mode": false, "ai_training": "block" });
        assert_eq!(cloudflare.bodies.last(), Some(&put));
    }
    let unstated = account::Resource {
        kind: "setting".into(),
        name: "always_use_https".into(),
        value: "\"off\"".into(),
    };
    let forged = vec![Change::Delete(unstated)];
    let outcomes = test.apply(CLOUDFLARE, ZONE, forged).await;
    assert!(
        matches!(outcomes.as_deref(), Ok([Outcome::Failed(_)])),
        "{outcomes:?}"
    );
    assert_eq!(test.cloudflare().settings["always_use_https"], json!("off"));
}

/// The file of the owner [`OWNER`] the tests state.
const OWNER_FILE: &str = r#"
    [organization]
    blog = "example.org"

    [members.alice]
    role = "admin"

    [members.bob]
    role = "member"

    [repository]
    visibility = "private"

    [repositories.site]
    description = "the site"

    [repositories.notes]
    archived = true
"#;

/// Has the organization hold `alice` and `carol` as members, the repositories `site`, `notes`
/// and `old`, and `older` archived.
fn hold_owner(test: &Test) {
    let mut github = test.github();
    for member in ["alice", "carol"] {
        github
            .members
            .insert(member.to_owned(), "member".to_owned());
    }
    github.hold("site", false);
    github.hold("notes", false);
    github.hold("old", false);
    github.hold("older", true);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_owner_is_held_to_its_file_a_member_or_repository_a_stated_table_does_not_list_is_deleted_and_a_repository_stated_archived_is_archived()
 {
    let test = built(&[GITHUB]).await;
    hold_owner(&test);
    let plan = test.plan(GITHUB, OWNER, OWNER_FILE).await.expect("a plan");
    let lines: Vec<String> = plan.iter().map(ToString::to_string).collect();
    expect![[r#"
        ~ organization example {"blog":""} -> organization example {"blog":"example.org"}
        ~ member alice {"role":"member"} -> member alice {"role":"admin"}
        + member bob {"role":"member"}
        ~ repository notes {"archived":false,"visibility":"public"} -> repository notes {"archived":true,"visibility":"private"}
        ~ repository site {"archived":false,"description":"","visibility":"public"} -> repository site {"archived":false,"description":"the site","visibility":"private"}
        - member carol {"role":"member"}
        - repository old {"archived":false,"description":"","has_issues":true,"has_projects":true,"has_wiki":true,"visibility":"public"}
        - repository older {"archived":true,"description":"","has_issues":true,"has_projects":true,"has_wiki":true,"visibility":"public"}"#]]
    .assert_eq(&lines.join("\n"));
    assert_eq!(test.github().writes(), []);
    made(test.apply(GITHUB, OWNER, plan).await);
    {
        let github = test.github();
        assert_eq!(github.organization["blog"], "example.org");
        assert_eq!(github.members.get("carol"), None);
        assert_eq!(github.invitations["bob"], "member");
        assert_eq!(github.repositories["site"]["visibility"], "private");
        assert_eq!(github.repositories["notes"]["archived"], true);
        assert!(!github.repositories.contains_key("old"));
        assert!(!github.repositories.contains_key("older"));
    }
    assert_eq!(test.plan(GITHUB, OWNER, OWNER_FILE).await, Ok(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_table_the_owner_s_file_leaves_out_is_neither_read_nor_changed() {
    let test = built(&[GITHUB]).await;
    hold_owner(&test);
    let file = "[organization]\nblog = \"example.org\"\n";
    let plan = test.plan(GITHUB, OWNER, file).await.expect("a plan");
    assert!(
        matches!(plan.as_slice(), [Change::Update(update)] if update.to.kind == "organization"),
        "{plan:?}"
    );
    let read = test.github().requests.clone();
    assert!(
        read.iter()
            .all(|(_, path)| !path.contains("members") && !path.contains("repos")),
        "{read:?}"
    );
    made(test.apply(GITHUB, OWNER, plan).await);
    let github = test.github();
    assert_eq!(github.members.len(), 2);
    assert_eq!(github.writes(), [(Method::PATCH, format!("orgs/{OWNER}"))]);
}

#[tokio::test(flavor = "multi_thread")]
async fn google_cloud_answers_a_project_s_cost_from_the_billing_export_its_file_names_and_none_where_it_names_none()
 {
    let test = built(&[GOOGLE_CLOUD]).await;
    let row = |month: &str, service: &str, amount: &str| json!({ "f": [{ "v": month }, { "v": service }, { "v": "AUD" }, { "v": amount }] });
    test.google().rows = vec![
        row("202611", "Compute Engine", "130.1"),
        row("202612", "Cloud Storage", "2.35"),
        row("202612", "Compute Engine", "10"),
    ];
    let asked = |settings: &str| cost::Cost {
        account: PROJECT.into(),
        settings: settings.into(),
    };
    let cost = test
        .ask(
            GOOGLE_CLOUD,
            asked("billing-export = \"acme-infra.billing\""),
        )
        .await;
    let charge = |service: &str, micros: i64| Charge {
        service: service.into(),
        micros,
    };
    let month = |month: &str, charges: Vec<Charge>| Month {
        month: month.into(),
        currency: "AUD".into(),
        charges,
    };
    assert_eq!(
        cost,
        Ok(Some(vec![
            month(
                "2026-12",
                vec![
                    charge("Compute Engine", 10_000_000),
                    charge("Cloud Storage", 2_350_000)
                ]
            ),
            month("2026-11", vec![charge("Compute Engine", 130_100_000)]),
        ]))
    );
    let (project, query) = test.google().queries[0].clone();
    assert_eq!(project, "acme-infra");
    assert_eq!(
        query["queryParameters"][0]["parameterValue"]["value"],
        PROJECT
    );
    assert_eq!(query["maximumBytesBilled"], "1073741824");
    assert_eq!(test.ask(GOOGLE_CLOUD, asked("")).await, Ok(None));
    assert_eq!(test.google().queries.len(), 1);
}

/// The settings of the machine `forge` Google Cloud makes in the tests.
const FORGE: &str = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1" }"#;

/// The settings of `forge` with its boot disk snapshotted daily, each snapshot kept 14 days.
const SNAPSHOTTED: &str = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "1d", keep = "14d" } }"#;

/// The credential of `forge`.
const CREDENTIAL: &[u8] = b"the credential of forge";

/// Returns the machine `forge` Google Cloud makes in the tests.
fn forge() -> Machine {
    machine("forge", FORGE, CREDENTIAL)
}

/// Has Google Cloud make `forge`, and returns it as made.
async fn make_forge(test: &Test) -> Machine {
    make(test, forge()).await
}

/// Has Google Cloud make `stated`, and returns it as made.
async fn make(test: &Test, stated: Machine) -> Machine {
    let changes = vec![machine::Change::Create(stated)];
    let outcomes = test.ask(GOOGLE_CLOUD, machine::Apply { changes }).await;
    match outcomes.as_deref() {
        Ok([machine::Outcome::Made(made)]) => made.clone(),
        _ => panic!("one machine is made: {outcomes:?}"),
    }
}

/// Returns each line of `changes`, as a plan writes it.
fn lines(changes: &[machine::Change]) -> String {
    let lines: Vec<String> = changes.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// Returns the plan of Google Cloud's machines that makes the project hold `stated`.
async fn plan_machines(test: &Test, stated: Machine) -> Vec<machine::Change> {
    let plan = machine::Plan {
        machines: vec![stated],
    };
    test.ask(GOOGLE_CLOUD, plan).await.expect("a plan")
}

/// Returns each request of Compute Engine's API the project was sent that is no read.
fn compute_writes(test: &Test) -> Vec<(Method, String)> {
    let google = test.google();
    let writes = google
        .requests
        .iter()
        .filter(|(method, _)| method != Method::GET);
    writes.cloned().collect()
}

/// Returns where in the project's requests `method` of `path` was first sent.
fn sent(test: &Test, method: &Method, path: &str) -> usize {
    let google = test.google();
    let mut requests = google.requests.iter();
    let found = requests.position(|(sent, at)| sent == method && at == path);
    found.unwrap_or_else(|| panic!("{method} {path} is sent: {:?}", google.requests))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_s_snapshot_schedule_is_made_after_its_instance_marked_and_attached_to_its_boot_disk()
 {
    let test = built(&[GOOGLE_CLOUD]).await;
    let forge = machine("forge", SNAPSHOTTED, CREDENTIAL);
    let plan = plan_machines(&test, forge.clone()).await;
    expect![[r#"+ forge aarch64-linux { zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "1d", keep = "14d" } } tcp 22,443"#]]
    .assert_eq(&lines(&plan));
    let made = make(&test, forge.clone()).await;
    expect![[r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1", disk = "10 GiB", snapshots = { every = "1d", keep = "14d" } }"#]]
    .assert_eq(&made.settings);
    {
        let google = test.google();
        let policy = &google.policies["test-forge"];
        assert_eq!(policy["description"], test.mark());
        assert!(
            policy["region"]
                .as_str()
                .is_some_and(|region| region.ends_with("/regions/us-central1")),
            "{policy}"
        );
        let schedule = &policy["snapshotSchedulePolicy"];
        assert_eq!(schedule["schedule"]["dailySchedule"]["daysInCycle"], 1);
        assert_eq!(schedule["retentionPolicy"]["maxRetentionDays"], 14);
        let labels = &schedule["snapshotProperties"]["labels"];
        assert_eq!(
            (&labels["locket"], &labels["locket-host"]),
            (&json!(test.label()), &json!("forge"))
        );
        let disk = &google.disks["test-forge"];
        assert_eq!(disk["resourcePolicies"], json!([policy["selfLink"]]));
    }
    let instance = sent(&test, &Method::POST, "zones/us-central1-a/instances");
    let schedule = sent(&test, &Method::POST, "regions/us-central1/resourcePolicies");
    let attached = sent(
        &test,
        &Method::POST,
        "zones/us-central1-a/disks/test-forge/addResourcePolicies",
    );
    assert!(instance < schedule && schedule < attached);
    assert_eq!(plan_machines(&test, forge).await, Vec::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_changed_snapshot_schedule_is_an_update_in_place_and_replaces_no_machine() {
    let test = built(&[GOOGLE_CLOUD]).await;
    make(&test, machine("forge", SNAPSHOTTED, CREDENTIAL)).await;
    let hourly = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "4h", keep = "7d" } }"#;
    let hourly = machine("forge", hourly, CREDENTIAL);
    let plan = plan_machines(&test, hourly.clone()).await;
    expect![[r#"~ forge aarch64-linux { zone = "us-central1-a", machine-type = "c4a-standard-1", disk = "10 GiB", snapshots = { every = "1d", keep = "14d" } } tcp 22,443 at 203.0.113.7, 10.128.0.2 -> forge aarch64-linux { zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "4h", keep = "7d" } } tcp 22,443"#]]
    .assert_eq(&lines(&plan));
    test.google().requests.clear();
    let outcomes = test
        .ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await;
    assert!(
        matches!(outcomes.as_deref(), Ok([machine::Outcome::Made(_)])),
        "{outcomes:?}"
    );
    let written: Vec<(Method, String)> = [
        (
            Method::PATCH,
            "regions/us-central1/resourcePolicies/test-forge",
        ),
        (Method::PATCH, "global/firewalls/test-forge"),
    ]
    .map(|(method, path)| (method, path.to_owned()))
    .into();
    assert_eq!(compute_writes(&test), written);
    {
        let google = test.google();
        let schedule = &google.policies["test-forge"]["snapshotSchedulePolicy"];
        assert_eq!(schedule["schedule"]["hourlySchedule"]["hoursInCycle"], 4);
        assert_eq!(schedule["retentionPolicy"]["maxRetentionDays"], 7);
    }
    assert_eq!(plan_machines(&test, hourly).await, Vec::new());
    let unsnapshotted = machine("forge", FORGE, CREDENTIAL);
    let plan = plan_machines(&test, unsnapshotted.clone()).await;
    assert!(
        matches!(plan.as_slice(), [machine::Change::Update(_)]),
        "{plan:?}"
    );
    test.google().requests.clear();
    test.ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await
        .expect("an apply");
    let written: Vec<(Method, String)> = [
        (
            Method::POST,
            "zones/us-central1-a/disks/test-forge/removeResourcePolicies",
        ),
        (
            Method::DELETE,
            "regions/us-central1/resourcePolicies/test-forge",
        ),
        (Method::PATCH, "global/firewalls/test-forge"),
    ]
    .map(|(method, path)| (method, path.to_owned()))
    .into();
    assert_eq!(compute_writes(&test), written);
    assert!(test.google().policies.is_empty());
    assert_eq!(plan_machines(&test, unsnapshotted).await, Vec::new());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_s_snapshot_schedule_is_deleted_after_its_instance() {
    let test = built(&[GOOGLE_CLOUD]).await;
    make(&test, machine("forge", SNAPSHOTTED, CREDENTIAL)).await;
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: Vec::new(),
            },
        )
        .await
        .expect("a plan");
    assert!(
        matches!(plan.as_slice(), [machine::Change::Delete(held)] if held.host == "forge"),
        "{plan:?}"
    );
    let outcomes = test
        .ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await;
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Deleted]));
    let instance = sent(
        &test,
        &Method::DELETE,
        "zones/us-central1-a/instances/test-forge",
    );
    let schedule = sent(
        &test,
        &Method::DELETE,
        "regions/us-central1/resourcePolicies/test-forge",
    );
    assert!(instance < schedule);
    let google = test.google();
    assert!(google.instances.is_empty() && google.disks.is_empty());
    assert!(google.policies.is_empty() && google.addresses.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_s_address_is_reserved_before_it_is_made_and_released_after_it_is_deleted() {
    let test = built(&[GOOGLE_CLOUD]).await;
    let made = make_forge(&test).await;
    assert_eq!(made.addresses.first().map(String::as_str), Some(ADDRESS));
    {
        let google = test.google();
        let address = &google.addresses["test-forge"];
        assert_eq!(
            (&address["description"], &address["address"]),
            (&json!(test.mark()), &json!(ADDRESS))
        );
        let instance = &google.instances["test-forge"];
        let access = &instance["networkInterfaces"][0]["accessConfigs"][0];
        assert_eq!(access["natIP"], ADDRESS);
    }
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: Vec::new(),
            },
        )
        .await
        .expect("a plan");
    assert!(
        matches!(plan.as_slice(), [machine::Change::Delete(held)] if held.host == "forge"),
        "{plan:?}"
    );
    let outcomes = test
        .ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await;
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Deleted]));
    let google = test.google();
    assert!(google.instances.is_empty() && google.addresses.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_made_again_keeps_its_address() {
    let test = built(&[GOOGLE_CLOUD]).await;
    make_forge(&test).await;
    test.google().instances.clear();
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: vec![forge()],
            },
        )
        .await;
    assert_eq!(plan, Ok(vec![machine::Change::Create(forge())]));
    let made = make_forge(&test).await;
    assert_eq!(made.addresses.first().map(String::as_str), Some(ADDRESS));
    let google = test.google();
    assert_eq!((google.reserved, google.addresses.len()), (1, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_machine_moved_to_another_zone_of_its_region_is_deleted_then_made_and_keeps_its_address()
{
    let test = built(&[GOOGLE_CLOUD]).await;
    let held = make_forge(&test).await;
    let moved = machine(
        "forge",
        r#"{ zone = "us-central1-b", machine-type = "c4a-standard-1" }"#,
        CREDENTIAL,
    );
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: vec![moved.clone()],
            },
        )
        .await;
    let replace = machine::Change::Replace(machine::Update {
        from: Machine {
            credential: Vec::new(),
            ..held
        },
        to: moved,
    });
    assert_eq!(plan, Ok(vec![replace.clone()]));
    let outcomes = test
        .ask(
            GOOGLE_CLOUD,
            machine::Apply {
                changes: vec![replace],
            },
        )
        .await;
    let made = match outcomes.as_deref() {
        Ok([machine::Outcome::Made(made)]) => made.clone(),
        _ => panic!("one machine is made: {outcomes:?}"),
    };
    assert_eq!(made.addresses.first().map(String::as_str), Some(ADDRESS));
    let google = test.google();
    let instance = &google.instances["test-forge"];
    assert!(
        instance["zone"]
            .as_str()
            .is_some_and(|zone| zone.ends_with("/zones/us-central1-b")),
        "{instance}"
    );
    assert_eq!((google.reserved, google.addresses.len()), (1, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_locket_s_network_is_made_before_its_first_machine_and_deleted_after_its_last() {
    let test = built(&[GOOGLE_CLOUD]).await;
    make_forge(&test).await;
    {
        let google = test.google();
        let network = &google.networks["test"];
        assert_eq!(
            (
                &network["description"],
                &network["autoCreateSubnetworks"],
                &network["mtu"]
            ),
            (&json!(test.mark()), &json!(true), &json!(1500))
        );
        let instance = &google.instances["test-forge"];
        assert_eq!(
            instance["networkInterfaces"][0]["network"],
            "global/networks/test"
        );
        assert_eq!(
            google.firewalls["test-forge"]["network"],
            "global/networks/test"
        );
    }
    let network = sent(&test, &Method::POST, "global/networks");
    let instance = sent(&test, &Method::POST, "zones/us-central1-a/instances");
    assert!(network < instance);
    let mail = machine("mail", FORGE, b"the credential of mail");
    make(&test, mail.clone()).await;
    let made = compute_writes(&test)
        .into_iter()
        .filter(|(method, path)| method == Method::POST && path == "global/networks");
    assert_eq!(made.count(), 1);
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: vec![mail],
            },
        )
        .await
        .expect("a plan");
    assert!(
        matches!(plan.as_slice(), [machine::Change::Delete(held)] if held.host == "forge"),
        "{plan:?}"
    );
    let outcomes = test
        .ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await;
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Deleted]));
    assert!(test.google().networks.contains_key("test"));
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: Vec::new(),
            },
        )
        .await
        .expect("a plan");
    let outcomes = test
        .ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await;
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Deleted]));
    let instance = sent(
        &test,
        &Method::DELETE,
        "zones/us-central1-a/instances/test-mail",
    );
    let rule = sent(&test, &Method::DELETE, "global/firewalls/test-mail");
    let network = sent(&test, &Method::DELETE, "global/networks/test");
    assert!(instance < network && rule < network);
    assert!(test.google().networks.is_empty());
}

/// Returns an image of `architecture` as Compute Engine lists it, ready, described
/// `description` and labelled `labels`.
fn image(
    name: &str,
    architecture: &str,
    description: &str,
    labels: serde_json::Value,
) -> serde_json::Value {
    json!({
        "name": name,
        "status": "READY",
        "architecture": architecture,
        "description": description,
        "labels": labels,
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_boot_image_replaces_the_images_the_locket_keeps_of_its_architecture_once_imported() {
    let test = built(&[GOOGLE_CLOUD]).await;
    let (label, mark) = (test.label(), test.mark());
    let elsewhere = provider::mark(&test.id("elsewhere"));
    let held = [
        image("test-old", "ARM64", "", json!({ "locket": label })),
        image("test-older", "ARM64", &mark, json!({})),
        image("test-x86", "X86_64", "", json!({ "locket": label })),
        image("elsewhere-old", "ARM64", &elsewhere, json!({})),
    ];
    test.google().images.extend(
        held.into_iter()
            .map(|image| (image["name"].as_str().expect("a name").to_owned(), image)),
    );
    make_forge(&test).await;
    let google = test.google();
    let boot = google.instances["test-forge"]["disks"][0]["initializeParams"]["sourceImage"]
        .as_str()
        .and_then(|link| link.rsplit('/').next())
        .expect("the boot image")
        .to_owned();
    let images: Vec<&str> = google.images.keys().map(String::as_str).collect();
    assert_eq!(images, ["elsewhere-old", boot.as_str(), "test-x86"]);
    drop(google);
    let imported = sent(&test, &Method::POST, "global/images");
    for replaced in ["test-old", "test-older"] {
        let deleted = sent(&test, &Method::DELETE, &format!("global/images/{replaced}"));
        assert!(imported < deleted, "{replaced}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_images_the_locket_keeps_are_deleted_with_its_network_after_its_last_machine() {
    let test = built(&[GOOGLE_CLOUD]).await;
    let elsewhere = provider::mark(&test.id("elsewhere"));
    let held = [
        image("test-x86", "X86_64", &test.mark(), json!({})),
        image("elsewhere-old", "ARM64", &elsewhere, json!({})),
    ];
    test.google().images.extend(
        held.into_iter()
            .map(|image| (image["name"].as_str().expect("a name").to_owned(), image)),
    );
    make_forge(&test).await;
    assert_eq!(test.google().images.len(), 3);
    let plan = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: Vec::new(),
            },
        )
        .await
        .expect("a plan");
    let outcomes = test
        .ask(GOOGLE_CLOUD, machine::Apply { changes: plan })
        .await;
    assert_eq!(outcomes, Ok(vec![machine::Outcome::Deleted]));
    let network = sent(&test, &Method::DELETE, "global/networks/test");
    let image = sent(&test, &Method::DELETE, "global/images/test-x86");
    assert!(network < image);
    let images: Vec<String> = test.google().images.keys().cloned().collect();
    assert_eq!(images, ["elsewhere-old"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_network_or_an_instance_of_the_locket_s_names_it_did_not_make_refuses_the_plan() {
    let test = built(&[GOOGLE_CLOUD]).await;
    let theirs = json!({ "name": "test", "description": "locket test" });
    test.google().networks.insert("test".into(), theirs);
    let refused = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: vec![forge()],
            },
        )
        .await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
    let outcomes = test
        .ask(
            GOOGLE_CLOUD,
            machine::Apply {
                changes: vec![machine::Change::Create(forge())],
            },
        )
        .await;
    assert!(
        matches!(outcomes.as_deref(), Ok([machine::Outcome::Failed(_)])),
        "{outcomes:?}"
    );
    assert!(test.google().instances.is_empty());
    test.google().networks.clear();
    let link = format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}");
    let named = json!({
        "name": "test-forge",
        "zone": format!("{link}/zones/us-central1-a"),
        "machineType": format!("{link}/zones/us-central1-a/machineTypes/c4a-standard-1"),
        "labels": { "locket": "test" },
    });
    test.google().instances.insert("test-forge".into(), named);
    let refused = test
        .ask(
            GOOGLE_CLOUD,
            machine::Plan {
                machines: vec![forge()],
            },
        )
        .await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
}
