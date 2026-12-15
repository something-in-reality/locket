//! Providers: each vendor's account is kept as the locket configures it by a plan followed by an
//! apply, and a provider changes nothing it does not own.

use std::assert_matches;
use std::collections::BTreeMap;
use std::io::Cursor;

use bytes::Bytes;
use futures::StreamExt as _;
use http::{Method, StatusCode};
use kernel::Message;
use schema::provider::{
    Account, Change, Outcome, Resources as _, account, bucket, cost, dns, machine,
};
use schema::{Error, Name, Placement};
use serde_json::json;
use tests::vendors::{self, ADDRESS, OWNER, PROJECT};
use tests::{Sim, each_seed, locket};

/// The provider of the zone [`ZONE`].
static CLOUDFLARE: Name = Name::from_static("cloudflare");

/// The provider of the project [`PROJECT`].
static GOOGLE: Name = Name::from_static("google-cloud");

/// The provider of the owner [`OWNER`].
static GITHUB: Name = Name::from_static("github");

/// The provider of the guests of the Mac [`MAC`], running on the Mac.
static HYPERVISOR: Placement = Placement {
    component: Name::from_static("hypervisor"),
    host: Name::from_static("laptop"),
};

/// The canonical locket's zone, `accounts/cloudflare/example.org.toml`.
const ZONE: &str = "example.org";

/// The zone's file, which configures its setting `ssl`.
const ZONE_FILE: &str = r#"settings = { ssl = "strict" }"#;

/// The project's file, which configures the dataset its cost is read from and where its buckets
/// are created.
const PROJECT_FILE: &str = r#"
billing-export = "acme.billing"
buckets = { location = "us-central1" }
"#;

/// The owner's file, which lists a single member and a single repository.
const OWNER_FILE: &str = r#"
[members.alice]
role = "admin"

[repositories.site]
description = "the site"
"#;

/// The Mac whose hypervisor creates guests. It is the canonical locket's Mac, an account with no
/// file.
static MAC: Name = Name::from_static("laptop");

/// The project number of the Google stand-in's project, which IAM uses to name it.
const NUMBER: &str = "123456789";

/// Starts the canonical locket with the file written for each provider account that has one:
/// the zone, the project and the owner.
async fn providers() -> Sim {
    Sim::builder(locket())
        .write(&format!("accounts/cloudflare/{ZONE}.toml"), ZONE_FILE)
        .write(
            &format!("accounts/google-cloud/{PROJECT}.toml"),
            PROJECT_FILE,
        )
        .write(&format!("accounts/github/{OWNER}.toml"), OWNER_FILE)
        .start()
        .await
}

#[test]
fn records_are_published_marked_as_the_lockets() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        sim.cloudflare()
            .hold("A", "www.example.org", "192.0.2.1", None);
        let zone = Account {
            name: ZONE.into(),
            file: ZONE_FILE.into(),
        };
        let records = vec![dns::Record {
            name: ZONE.into(),
            kind: dns::Kind::A,
            value: ADDRESS.into(),
        }];
        let plan = operator.request::<dns::Plan>(&CLOUDFLARE, records.clone().plan(zone.clone()));
        for change in plan.await.expect("a plan").value {
            let apply = records.clone().apply(zone.clone(), change);
            operator
                .request::<dns::Apply>(&CLOUDFLARE, apply)
                .await
                .expect("applied");
        }
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let made = json!({ "id": "r1", "zone_id": "z1", "type": "A", "name": ZONE, "content": ADDRESS,
            "ttl": 1, "comment": infrastructure::owner(&locket.id()) });
        let held = json!({ "id": "r2", "zone_id": "z1", "type": "A", "name": "www.example.org",
            "content": "192.0.2.1", "ttl": 1, "comment": null });
        assert_eq!(sim.cloudflare().records, [made, held]);
    });
}

#[test]
fn a_zone_is_held_to_its_file() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let started = sim.cloudflare().writes();
        sim.cloudflare()
            .settings
            .insert("ssl".into(), json!("full"));
        let zone = Account {
            name: ZONE.into(),
            file: ZONE_FILE.into(),
        };
        let plan = operator.request::<account::Plan>(&CLOUDFLARE, ().plan(zone.clone()));
        for change in plan.await.expect("a plan").value {
            let apply = ().apply(zone.clone(), change);
            operator
                .request::<account::Apply>(&CLOUDFLARE, apply)
                .await
                .expect("applied");
        }
        let cloudflare = sim.cloudflare();
        let patched = (Method::PATCH, "zones/z1/settings/ssl".to_owned());
        assert_eq!(cloudflare.writes(), [started, vec![patched]].concat());
        let settings = BTreeMap::from([("ssl".to_owned(), json!("strict"))]);
        assert_eq!(cloudflare.settings, settings);
    });
}

#[test]
fn a_github_owner_is_held_to_its_file() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        sim.github().members.insert("bob".into(), "member".into());
        sim.github().hold("old", false);
        let owner = Account {
            name: OWNER.into(),
            file: OWNER_FILE.into(),
        };
        let plan = operator.request::<account::Plan>(&GITHUB, ().plan(owner.clone()));
        for change in plan.await.expect("a plan").value {
            let apply = ().apply(owner.clone(), change);
            operator
                .request::<account::Apply>(&GITHUB, apply)
                .await
                .expect("applied");
        }
        let github = sim.github();
        let invited = BTreeMap::from([("alice".to_owned(), "admin".to_owned())]);
        assert_eq!(
            (&github.members, &github.invitations),
            (&BTreeMap::new(), &invited)
        );
        let repositories = github.repositories.iter();
        let described: BTreeMap<&str, &serde_json::Value> = repositories
            .map(|(name, held)| (name.as_str(), &held["description"]))
            .collect();
        assert_eq!(described, BTreeMap::from([("site", &json!("the site"))]));
    });
}

#[test]
fn a_machine_is_made_with_a_reserved_address_and_its_credential() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let addresses = sim.google().addresses.clone();
        let uploaded = sim.google().uploaded.len();
        let acme = Account {
            name: PROJECT.into(),
            file: PROJECT_FILE.into(),
        };
        let forge = vec![machine::Machine {
            host: "forge".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1" }"#.into(),
            credential: b"credential".to_vec(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }];
        let plan = operator.request::<machine::Plan>(&GOOGLE, forge.clone().plan(acme.clone()));
        for change in plan.await.expect("a plan").value {
            let apply = Message {
                value: forge.clone().apply(acme.clone(), change),
                streams: vec![
                    futures::stream::iter([Ok(Bytes::from(vendors::frame(&vendors::disk())))])
                        .boxed(),
                ],
            };
            operator
                .request::<machine::Apply>(&GOOGLE, apply)
                .await
                .expect("made");
        }
        let google = sim.google();
        let instance = &google.instances["test-forge"];
        let address = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
        let reserved = (google.addresses.iter())
            .filter(|(name, _)| !addresses.contains_key(*name))
            .map(|(_, reserved)| &reserved["address"]);
        assert_eq!(reserved.collect::<Vec<_>>(), [address]);
        let staged = google.uploaded[uploaded..]
            .iter()
            .find(|(object, _)| object.ends_with("disk.tar.gz"));
        let (_, archive) = staged.expect("the boot disk is staged");
        let disk = vendors::staged(archive, vendors::disk().len());
        let esp = vendors::esp(disk);
        assert_eq!(vendors::credential(Cursor::new(esp)), b"credential");
    });
}

#[test]
fn a_machine_whose_zone_changes_is_replaced_keeping_its_address() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let acme = Account {
            name: PROJECT.into(),
            file: PROJECT_FILE.into(),
        };
        let forge = |zone: &str| {
            vec![machine::Machine {
                host: "forge".into(),
                platform: machine::Platform::Aarch64Linux,
                settings: format!(r#"{{ zone = "{zone}", machine-type = "c4a-standard-1" }}"#),
                credential: b"credential".to_vec(),
                ports: machine::Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                },
            }]
        };
        let address = |sim: &Sim| {
            let google = sim.google();
            let instance = &google.instances["test-forge"];
            instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"].clone()
        };
        let (made, moved) = (forge("us-central1-a"), forge("us-central1-b"));
        let plan = operator.request::<machine::Plan>(&GOOGLE, made.clone().plan(acme.clone()));
        for change in plan.await.expect("a plan").value {
            let apply = Message {
                value: made.clone().apply(acme.clone(), change),
                streams: vec![
                    futures::stream::iter([Ok(Bytes::from(vendors::frame(&vendors::disk())))])
                        .boxed(),
                ],
            };
            operator
                .request::<machine::Apply>(&GOOGLE, apply)
                .await
                .expect("made");
        }
        let before = address(&sim);
        let plan = operator.request::<machine::Plan>(&GOOGLE, moved.clone().plan(acme.clone()));
        let planned = plan.await.expect("a plan").value;
        let [replace @ Change::Replace(_)] = planned.as_slice() else {
            panic!("a plan other than one replacement: {planned:?}");
        };
        let apply = Message {
            value: moved.apply(acme, replace.clone()),
            streams: vec![
                futures::stream::iter([Ok(Bytes::from(vendors::frame(&vendors::disk())))]).boxed(),
            ],
        };
        operator
            .request::<machine::Apply>(&GOOGLE, apply)
            .await
            .expect("replaced");
        assert_eq!(address(&sim), before);
    });
}

/// Returns the account of the Mac [`MAC`].
fn mac() -> Account {
    Account {
        name: MAC.to_string(),
        file: String::new(),
    }
}

/// Returns the guest `vm` with `memory` and a 20 GiB disk.
fn vm(memory: &str) -> Vec<machine::Machine> {
    vec![machine::Machine {
        host: "vm".into(),
        platform: machine::Platform::Aarch64Linux,
        settings: format!(r#"{{ memory = "{memory}", disk = "20GiB" }}"#),
        credential: b"credential".to_vec(),
        ports: machine::Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        },
    }]
}

/// Plans `stated` on the Mac and applies its one change, sending `image` with it, and returns
/// the change and its outcome.
async fn applied(
    sim: &Sim,
    stated: Vec<machine::Machine>,
    image: Option<Vec<u8>>,
) -> (Change, schema::Result<Outcome>) {
    let operator = sim.operator();
    let plan = operator.request::<machine::Plan>(&HYPERVISOR, stated.clone().plan(mac()));
    let planned = plan.await.expect("a plan").value;
    let [change] = planned.as_slice() else {
        panic!("a plan other than one change: {planned:?}");
    };
    let image = match image {
        Some(image) => futures::stream::iter([Ok(Bytes::from(vendors::frame(&image)))]).boxed(),
        None => futures::stream::empty().boxed(),
    };
    let apply = Message {
        value: stated.apply(mac(), change.clone()),
        streams: vec![image],
    };
    let outcome = operator.request::<machine::Apply>(&HYPERVISOR, apply).await;
    (change.clone(), outcome.map(|outcome| outcome.value))
}

#[test]
fn a_guest_is_applied_with_its_memory_disk_and_owner_and_its_disk_holds_its_credential() {
    each_seed(async || {
        let sim = providers().await;
        let (_, made) = applied(&sim, vm("4GiB"), Some(vendors::disk())).await;
        assert_matches!(made, Ok(Outcome::Made(_)));
        let guests = sim.host(&MAC).hypervisor().guests();
        let guest = &guests[&Name::from_static("vm")];
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let owner = BTreeMap::from([("locket".to_owned(), infrastructure::owner(&locket.id()))]);
        assert_eq!(
            (&*guest.memory, &*guest.disk, &guest.labels),
            ("4GiB", "20GiB", &owner)
        );
        let esp = vendors::esp(guest.image.clone());
        assert_eq!(vendors::credential(Cursor::new(esp)), b"credential");
    });
}

#[test]
fn a_guests_changed_memory_is_applied_again_and_keeps_its_disk() {
    each_seed(async || {
        let sim = providers().await;
        applied(&sim, vm("4GiB"), Some(vendors::disk()))
            .await
            .1
            .expect("made");
        let before = sim.host(&MAC).hypervisor().guests();
        let (change, changed) = applied(&sim, vm("8GiB"), None).await;
        assert_matches!((change, changed), (Change::Update(_), Ok(Outcome::Made(_))));
        let after = sim.host(&MAC).hypervisor().guests();
        let (before, after) = (
            &before[&Name::from_static("vm")],
            &after[&Name::from_static("vm")],
        );
        assert_eq!((&*after.memory, &after.image), ("8GiB", &before.image));
    });
}

#[test]
fn a_guest_no_longer_stated_is_deleted() {
    each_seed(async || {
        let sim = providers().await;
        applied(&sim, vm("4GiB"), Some(vendors::disk()))
            .await
            .1
            .expect("made");
        let (change, deleted) = applied(&sim, Vec::new(), None).await;
        assert_matches!((change, deleted), (Change::Delete(_), Ok(Outcome::Deleted)));
        assert_eq!(sim.host(&MAC).hypervisor().guests(), BTreeMap::new());
    });
}

#[test]
fn a_create_with_no_image_is_refused_and_makes_nothing() {
    each_seed(async || {
        let sim = providers().await;
        let (change, refused) = applied(&sim, vm("4GiB"), None).await;
        assert_matches!(
            (change, refused),
            (Change::Create(_), Ok(Outcome::Failed(_)))
        );
        assert_eq!(sim.host(&MAC).hypervisor().guests(), BTreeMap::new());
    });
}

#[test]
fn cost_answers_the_current_and_previous_month() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let row = |month: &str, amount: &str| json!({ "f": [{ "v": month }, { "v": "Compute Engine" }, { "v": "AUD" }, { "v": amount }] });
        sim.google().rows = vec![row("202611", "10"), row("202612", "12.5")];
        let acme = Account {
            name: PROJECT.into(),
            file: PROJECT_FILE.into(),
        };
        let cost = cost::Cost { account: acme };
        let cost = operator.request::<cost::Cost>(&GOOGLE, cost);
        let month = |month: &str, micros| cost::Month {
            month: month.into(),
            currency: "AUD".into(),
            charges: vec![cost::Charge {
                service: "Compute Engine".into(),
                micros,
            }],
        };
        let months = vec![month("2026-12", 12_500_000), month("2026-11", 10_000_000)];
        assert_eq!(cost.await.expect("the cost").value, Some(months));
    });
}

#[test]
fn a_project_with_no_bucket_is_asked_nothing_of_resource_manager() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let access = bucket::Access {
            account: Account {
                name: PROJECT.into(),
                file: PROJECT_FILE.into(),
            },
            buckets: Vec::new(),
        };
        let access = operator.request::<bucket::Access>(&GOOGLE, access);
        assert_eq!(access.await.expect("no access").value, Vec::new());
        assert_eq!(sim.google().numbered, 0);
    });
}

#[test]
fn a_buckets_access_is_a_federated_credential_with_no_stored_key() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let acme = Account {
            name: PROJECT.into(),
            file: PROJECT_FILE.into(),
        };
        let backup = bucket::Bucket {
            host: Some("cloud".into()),
            name: "backup".into(),
            writer: "component:secrets@cloud".into(),
            key: "{}".into(),
            issuer: "https://example.org".into(),
            directory: "/run/buckets/backup".into(),
        };
        let access = bucket::Access {
            account: acme,
            buckets: vec![backup],
        };
        let access = operator.request::<bucket::Access>(&GOOGLE, access);
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let pool = &format!("locket-{}", locket.id().to_z32())[..32];
        let audience = format!(
            "//iam.googleapis.com/projects/{NUMBER}/locations/global/workloadIdentityPools/{pool}/providers/locket"
        );
        let credential = json!({
            "type": "external_account",
            "audience": audience,
            "subject_token_type": "urn:ietf:params:oauth:token-type:jwt",
            "token_url": "https://sts.googleapis.com/v1/token",
            "credential_source": {
                "file": "/run/buckets/backup/token",
                "format": { "type": "text" },
            },
        });
        let written = bucket::BucketAccess {
            host: Some("cloud".into()),
            name: "backup".into(),
            url: format!("gs://{PROJECT}-test-cloud-backup"),
            audience,
            environment: vec![(
                "GOOGLE_APPLICATION_CREDENTIALS".into(),
                "/run/buckets/backup/credential.json".into(),
            )],
            files: vec![("credential.json".into(), credential.to_string())],
        };
        assert_eq!(access.await.expect("the access").value, [written]);
    });
}

#[test]
fn a_rate_limited_request_is_answered_retry() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let limited = json!({ "success": false });
        sim.cloudflare().answer = Some((StatusCode::TOO_MANY_REQUESTS, limited));
        let zone = Account {
            name: ZONE.into(),
            file: ZONE_FILE.into(),
        };
        let plan = operator.request::<account::Plan>(&CLOUDFLARE, ().plan(zone));
        assert_matches!(plan.await, Err(Error::Retry(_)));
    });
}
