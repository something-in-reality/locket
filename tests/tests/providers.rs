//! Providers: each vendor's account held to what the locket states, plan then apply, a provider
//! changing nothing it does not own.

use std::assert_matches;
use std::collections::BTreeMap;
use std::io::Cursor;

use bytes::Bytes;
use futures::StreamExt as _;
use http::{Method, StatusCode};
use kernel::Message;
use schema::provider::{
    Account, Change, Outcome, Stated as _, account, bucket, cost, dns, machine,
};
use schema::{Error, Name, Placement};
use serde_json::json;
use tests::vendors::{self, ADDRESS, OWNER, PROJECT};
use tests::{LOCKET, Sim, each_seed};

/// The provider of the zone [`ZONE`].
static CLOUDFLARE: Name = Name::from_static("cloudflare");

/// The provider of the project [`PROJECT`].
static GOOGLE: Name = Name::from_static("google-cloud");

/// The provider of the owner [`OWNER`].
static GITHUB: Name = Name::from_static("github");

/// The provider of the Mac [`MAC`]'s guests, on the Mac.
static HYPERVISOR: Placement = Placement {
    component: Name::from_static("hypervisor"),
    host: Name::from_static("laptop"),
};

/// The canonical locket's zone, `accounts/cloudflare/example.org.toml`.
const ZONE: &str = "example.org";

/// The zone's file: its setting `ssl`.
const ZONE_FILE: &str = r#"settings = { ssl = "strict" }"#;

/// The project's file: the dataset its cost is read from, and where its buckets are made.
const PROJECT_FILE: &str = r#"
billing-export = "acme.billing"
buckets = { location = "us-central1" }
"#;

/// The owner's file: its one member and its one repository.
const OWNER_FILE: &str = r#"
[members.alice]
role = "admin"

[repositories.site]
description = "the site"
"#;

/// The Mac whose hypervisor makes guests: the canonical locket's, an account with no file.
static MAC: Name = Name::from_static("laptop");

/// The Mac's guests' directory under its root, as `components/hypervisor/component.toml` states
/// it.
const GUESTS: &str = "Library/Application Support/locket/guests";

/// The number of the Google stand-in's project, by which IAM names it.
const NUMBER: &str = "123456789";

/// Starts the canonical locket with an account of each provider with a file, its file written:
/// the zone, the project and the owner.
async fn providers() -> Sim {
    Sim::builder(LOCKET)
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
            "ttl": 1, "comment": provider::owner(&locket.id()) });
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
            .find(|(object, _)| object.ends_with("volume.tar.gz"));
        let (_, archive) = staged.expect("the credential's volume is staged");
        let volume = vendors::volume(archive);
        assert_eq!(vendors::credential(Cursor::new(volume)), b"credential");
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

#[test]
fn a_guest_is_the_hypervisors_file_with_home_and_sound_its_disk_and_its_credentials_volume() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let mac = Account {
            name: MAC.to_string(),
            file: String::new(),
        };
        let vm = vec![machine::Machine {
            host: "vm".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: "{ memory = 4294967296, disk = 21474836480 }".into(),
            credential: b"credential".to_vec(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }];
        let plan = operator.request::<machine::Plan>(&HYPERVISOR, vm.clone().plan(mac.clone()));
        let planned = plan.await.expect("a plan").value;
        let image = vendors::disk();
        let apply = Message {
            value: vm.apply(mac, planned[0].clone()),
            streams: vec![futures::stream::iter([Ok(Bytes::from(vendors::frame(&image)))]).boxed()],
        };
        let made = operator.request::<machine::Apply>(&HYPERVISOR, apply);
        assert_matches!(made.await.map(|made| made.value), Ok(Outcome::Made(_)));
        let guests = sim.host(&MAC).directories().root.join(GUESTS);
        let file = std::fs::read_to_string(guests.join("vm.toml")).expect("the guest's file");
        let stated: toml::Table = r#"
            name = "vm"
            directory = "/Library/Application Support/locket/guests/vm"
            memory = "4GiB"
            disk_size = "20GiB"
            home = true
            sound = { output = true, input = true }
            usb = [{ image = "/Library/Application Support/locket/guests/vm/credential.img", read_only = true }]
        "#
        .parse()
        .expect("TOML");
        assert_eq!(file.parse::<toml::Table>().expect("TOML"), stated);
        let disk = std::fs::read(guests.join("vm/disk.raw")).expect("the guest's disk");
        assert_eq!(disk, image);
        let volume = std::fs::read(guests.join("vm/credential.img")).expect("the volume");
        assert_eq!(vendors::credential(Cursor::new(volume)), b"credential");
    });
}

#[test]
fn a_guests_changed_memory_replaces_its_file_and_keeps_its_disk() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let mac = Account {
            name: MAC.to_string(),
            file: String::new(),
        };
        let vm = |memory: u64| {
            vec![machine::Machine {
                host: "vm".into(),
                platform: machine::Platform::Aarch64Linux,
                settings: format!("{{ memory = {memory}, disk = 21474836480 }}"),
                credential: b"credential".to_vec(),
                ports: machine::Ports {
                    tcp: Vec::new(),
                    udp: Vec::new(),
                },
            }]
        };
        let plan = operator.request::<machine::Plan>(&HYPERVISOR, vm(4 << 30).plan(mac.clone()));
        let planned = plan.await.expect("a plan").value;
        let apply = Message {
            value: vm(4 << 30).apply(mac.clone(), planned[0].clone()),
            streams: vec![
                futures::stream::iter([Ok(Bytes::from(vendors::frame(&vendors::disk())))]).boxed(),
            ],
        };
        let made = operator.request::<machine::Apply>(&HYPERVISOR, apply);
        made.await.expect("made");
        let guests = sim.host(&MAC).directories().root.join(GUESTS);
        std::fs::write(guests.join("vm/disk.raw"), b"used").expect("the guest writes its disk");
        let plan = operator.request::<machine::Plan>(&HYPERVISOR, vm(8 << 30).plan(mac.clone()));
        let planned = plan.await.expect("a plan").value;
        let [update @ Change::Update(_)] = planned.as_slice() else {
            panic!("a plan other than one update: {planned:?}");
        };
        let apply = Message {
            value: vm(8 << 30).apply(mac, update.clone()),
            streams: vec![futures::stream::empty().boxed()],
        };
        let changed = operator.request::<machine::Apply>(&HYPERVISOR, apply);
        assert_matches!(
            changed.await.map(|changed| changed.value),
            Ok(Outcome::Made(_))
        );
        let file = std::fs::read_to_string(guests.join("vm.toml")).expect("the guest's file");
        let stated: toml::Table = r#"
            name = "vm"
            directory = "/Library/Application Support/locket/guests/vm"
            memory = "8GiB"
            disk_size = "20GiB"
            home = true
            sound = { output = true, input = true }
            usb = [{ image = "/Library/Application Support/locket/guests/vm/credential.img", read_only = true }]
        "#
        .parse()
        .expect("TOML");
        assert_eq!(file.parse::<toml::Table>().expect("TOML"), stated);
        let disk = std::fs::read(guests.join("vm/disk.raw")).expect("the guest's disk");
        assert_eq!(disk, b"used");
    });
}

#[test]
fn a_guest_no_longer_stated_is_deleted_with_its_directory() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let mac = Account {
            name: MAC.to_string(),
            file: String::new(),
        };
        let vm = vec![machine::Machine {
            host: "vm".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: "{ memory = 4294967296, disk = 21474836480 }".into(),
            credential: b"credential".to_vec(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }];
        let plan = operator.request::<machine::Plan>(&HYPERVISOR, vm.clone().plan(mac.clone()));
        let planned = plan.await.expect("a plan").value;
        let apply = Message {
            value: vm.apply(mac.clone(), planned[0].clone()),
            streams: vec![
                futures::stream::iter([Ok(Bytes::from(vendors::frame(&vendors::disk())))]).boxed(),
            ],
        };
        let made = operator.request::<machine::Apply>(&HYPERVISOR, apply);
        made.await.expect("made");
        let none: Vec<machine::Machine> = Vec::new();
        let plan = operator.request::<machine::Plan>(&HYPERVISOR, none.clone().plan(mac.clone()));
        let planned = plan.await.expect("a plan").value;
        let [delete @ Change::Delete(_)] = planned.as_slice() else {
            panic!("a plan other than one deletion: {planned:?}");
        };
        let apply = Message {
            value: none.apply(mac, delete.clone()),
            streams: vec![futures::stream::empty().boxed()],
        };
        let deleted = operator.request::<machine::Apply>(&HYPERVISOR, apply);
        assert_eq!(
            deleted.await.map(|deleted| deleted.value),
            Ok(Outcome::Deleted)
        );
        let guests = sim.host(&MAC).directories().root.join(GUESTS);
        let held = (guests.join("vm.toml").exists(), guests.join("vm").exists());
        assert_eq!(held, (false, false));
    });
}

#[test]
fn a_create_with_no_image_is_refused_and_makes_nothing() {
    each_seed(async || {
        let sim = providers().await;
        let operator = sim.operator();
        let mac = Account {
            name: MAC.to_string(),
            file: String::new(),
        };
        let vm = vec![machine::Machine {
            host: "vm".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: "{ memory = 4294967296, disk = 21474836480 }".into(),
            credential: b"credential".to_vec(),
            ports: machine::Ports {
                tcp: Vec::new(),
                udp: Vec::new(),
            },
        }];
        let plan = operator.request::<machine::Plan>(&HYPERVISOR, vm.clone().plan(mac.clone()));
        let planned = plan.await.expect("a plan").value;
        let [create @ Change::Create(_)] = planned.as_slice() else {
            panic!("a plan other than one creation: {planned:?}");
        };
        let apply = Message {
            value: vm.apply(mac, create.clone()),
            streams: vec![futures::stream::empty().boxed()],
        };
        let refused = operator.request::<machine::Apply>(&HYPERVISOR, apply);
        assert_matches!(
            refused.await.map(|refused| refused.value),
            Ok(Outcome::Failed(_))
        );
        let guests = sim.host(&MAC).directories().root.join(GUESTS);
        let held = (guests.join("vm.toml").exists(), guests.join("vm").exists());
        assert_eq!(held, (false, false));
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
            host: "cloud".into(),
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
            host: "cloud".into(),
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
