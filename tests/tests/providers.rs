//! Providers: each vendor's account held to what the locket states, plan then apply, a provider
//! changing nothing it does not own.

use std::assert_matches;
use std::collections::BTreeMap;
use std::io::Cursor;

use http::{Method, StatusCode};
use locket_test::vendors::{self, ADDRESS, OWNER, PROJECT};
use locket_test::{LOCKET, Sim};
use schema::declaration::Platform;
use schema::provider::{Account, Change, Stated as _, account, bucket, cost, dns, machine};
use schema::{Error, Name};
use serde_json::json;

/// The provider of the zone [`ZONE`].
static CLOUDFLARE: Name = Name::from_static("cloudflare");

/// The provider of the project [`PROJECT`].
static GOOGLE: Name = Name::from_static("google-cloud");

/// The provider of the owner [`OWNER`].
static GITHUB: Name = Name::from_static("github");

/// The provider of the Mac [`MAC`]'s guests.
static HYPERVISOR: Name = Name::from_static("hypervisor");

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

/// The Mac whose hypervisor makes guests, an account with no file.
const MAC: &str = "laptop";

/// The number of the Google stand-in's project, by which IAM names it.
const NUMBER: &str = "123456789";

/// Starts the canonical locket with the providers of the release and an account of each, its file
/// written: the zone, the project, the owner and the Mac.
async fn providers() -> Sim {
    Sim::builder(LOCKET)
        .release(&["cloudflare", "github", "google-cloud", "hypervisor"])
        .write(&format!("accounts/cloudflare/{ZONE}.toml"), ZONE_FILE)
        .write(
            &format!("accounts/google-cloud/{PROJECT}.toml"),
            PROJECT_FILE,
        )
        .write(&format!("accounts/github/{OWNER}.toml"), OWNER_FILE)
        .write(&format!("accounts/hypervisor/{MAC}.toml"), "")
        .start()
        .await
}

#[tokio::test(start_paused = true)]
async fn records_are_published_marked_as_the_lockets() {
    let sim = providers().await;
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
    let plan = sim.request::<dns::Plan>(&CLOUDFLARE, None, records.clone().plan(zone.clone()));
    let planned = plan.await.expect("a plan").value;
    let apply = sim.request::<dns::Apply>(&CLOUDFLARE, None, records.apply(zone, planned));
    apply.await.expect("applied");
    let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
    let held = json!({ "id": "r1", "zone_id": "z1", "type": "A", "name": "www.example.org",
        "content": "192.0.2.1", "ttl": 1, "comment": null });
    let made = json!({ "id": "r2", "zone_id": "z1", "type": "A", "name": ZONE, "content": ADDRESS,
        "ttl": 1, "comment": provider::owner(&locket.id()) });
    assert_eq!(sim.cloudflare().records, [held, made]);
}

#[tokio::test(start_paused = true)]
async fn a_zone_is_held_to_its_file() {
    let sim = providers().await;
    sim.cloudflare()
        .settings
        .insert("ssl".into(), json!("full"));
    let zone = Account {
        name: ZONE.into(),
        file: ZONE_FILE.into(),
    };
    let plan = sim.request::<account::Plan>(&CLOUDFLARE, None, ().plan(zone.clone()));
    let planned = plan.await.expect("a plan").value;
    let apply = sim.request::<account::Apply>(&CLOUDFLARE, None, ().apply(zone, planned));
    apply.await.expect("applied");
    let cloudflare = sim.cloudflare();
    let patched = (Method::PATCH, "zones/z1/settings/ssl".to_owned());
    assert_eq!(cloudflare.writes(), [patched]);
    let settings = BTreeMap::from([("ssl".to_owned(), json!("strict"))]);
    assert_eq!(cloudflare.settings, settings);
}

#[tokio::test(start_paused = true)]
async fn a_github_owner_is_held_to_its_file() {
    let sim = providers().await;
    sim.github().members.insert("bob".into(), "member".into());
    sim.github().hold("old", false);
    let owner = Account {
        name: OWNER.into(),
        file: OWNER_FILE.into(),
    };
    let plan = sim.request::<account::Plan>(&GITHUB, None, ().plan(owner.clone()));
    let planned = plan.await.expect("a plan").value;
    let apply = sim.request::<account::Apply>(&GITHUB, None, ().apply(owner, planned));
    apply.await.expect("applied");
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
}

#[tokio::test(start_paused = true)]
async fn a_machine_is_made_with_a_reserved_address_and_its_credential() {
    let sim = providers().await;
    let acme = Account {
        name: PROJECT.into(),
        file: PROJECT_FILE.into(),
    };
    let forge = vec![machine::Machine {
        host: "forge".into(),
        platform: machine::Platform::Aarch64Linux,
        settings: r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1" }"#.into(),
        image: manifest::image(Platform::Aarch64Linux),
        credential: b"credential".to_vec(),
        ports: machine::Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        },
    }];
    let plan = sim.request::<machine::Plan>(&GOOGLE, None, forge.clone().plan(acme.clone()));
    let planned = plan.await.expect("a plan").value;
    let apply = sim.request::<machine::Apply>(&GOOGLE, None, forge.apply(acme, planned));
    apply.await.expect("made");
    let google = sim.google();
    let instance = &google.instances["test-forge"];
    let address = &instance["networkInterfaces"][0]["accessConfigs"][0]["natIP"];
    let reserved = google
        .addresses
        .values()
        .map(|reserved| &reserved["address"]);
    assert_eq!(reserved.collect::<Vec<_>>(), [address]);
    let staged = google
        .uploaded
        .iter()
        .find(|(object, _)| object.ends_with("volume.tar.gz"));
    let (_, archive) = staged.expect("the credential's volume is staged");
    let volume = vendors::volume(archive);
    assert_eq!(vendors::credential(Cursor::new(volume)), b"credential");
}

#[tokio::test(start_paused = true)]
async fn a_machine_whose_zone_changes_is_replaced_keeping_its_address() {
    let sim = providers().await;
    let acme = Account {
        name: PROJECT.into(),
        file: PROJECT_FILE.into(),
    };
    let forge = |zone: &str| {
        vec![machine::Machine {
            host: "forge".into(),
            platform: machine::Platform::Aarch64Linux,
            settings: format!(r#"{{ zone = "{zone}", machine-type = "c4a-standard-1" }}"#),
            image: manifest::image(Platform::Aarch64Linux),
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
    let plan = sim.request::<machine::Plan>(&GOOGLE, None, made.clone().plan(acme.clone()));
    let planned = plan.await.expect("a plan").value;
    let apply = sim.request::<machine::Apply>(&GOOGLE, None, made.apply(acme.clone(), planned));
    apply.await.expect("made");
    let before = address(&sim);
    let plan = sim.request::<machine::Plan>(&GOOGLE, None, moved.clone().plan(acme.clone()));
    let planned = plan.await.expect("a plan").value;
    assert_matches!(planned.as_slice(), [Change::Replace(_)]);
    let apply = sim.request::<machine::Apply>(&GOOGLE, None, moved.apply(acme, planned));
    apply.await.expect("replaced");
    assert_eq!(address(&sim), before);
}

#[tokio::test(start_paused = true)]
async fn a_guest_is_its_disk_in_the_guests_directory() {
    let sim = providers().await;
    let mac = Account {
        name: MAC.into(),
        file: String::new(),
    };
    let guests = vec![machine::Machine {
        host: "vm".into(),
        platform: machine::Platform::Aarch64Linux,
        settings: r#"{ memory = "4GiB", disk = "20GiB" }"#.into(),
        image: manifest::image(Platform::Aarch64Linux),
        credential: b"credential".to_vec(),
        ports: machine::Ports {
            tcp: Vec::new(),
            udp: Vec::new(),
        },
    }];
    let plan = sim.request::<machine::Plan>(&HYPERVISOR, None, guests.clone().plan(mac.clone()));
    let planned = plan.await.expect("a plan").value;
    let apply = sim.request::<machine::Apply>(&HYPERVISOR, None, guests.apply(mac, planned));
    apply.await.expect("applied");
    let guest = (sim.directory()).join("command/state/operator/guests/vm");
    assert!(guest.join("disk.raw").exists());
    let credential = std::fs::read(guest.join("credential")).expect("the guest's credential");
    assert_eq!(credential, b"credential");
}

#[tokio::test(start_paused = true)]
async fn cost_answers_the_current_and_previous_month() {
    let sim = providers().await;
    let row = |month: &str, amount: &str| json!({ "f": [{ "v": month }, { "v": "Compute Engine" }, { "v": "AUD" }, { "v": amount }] });
    sim.google().rows = vec![row("202611", "10"), row("202612", "12.5")];
    let acme = Account {
        name: PROJECT.into(),
        file: PROJECT_FILE.into(),
    };
    let cost = cost::Cost { account: acme };
    let cost = sim.request::<cost::Cost>(&GOOGLE, None, cost);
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
}

#[tokio::test(start_paused = true)]
async fn a_bucket_is_written_by_federated_token_with_no_stored_key() {
    let sim = providers().await;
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
    let access = sim.request::<bucket::Access>(&GOOGLE, None, access);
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
        "credential_source": { "file": "/run/buckets/backup/token" },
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
}

#[tokio::test(start_paused = true)]
async fn a_rate_limited_request_is_answered_retry() {
    let sim = providers().await;
    let limited = json!({ "success": false });
    sim.cloudflare().answer = Some((StatusCode::TOO_MANY_REQUESTS, limited));
    let zone = Account {
        name: ZONE.into(),
        file: ZONE_FILE.into(),
    };
    let plan = sim.request::<account::Plan>(&CLOUDFLARE, None, ().plan(zone));
    assert_matches!(plan.await, Err(Error::Retry(_)));
}
