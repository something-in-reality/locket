//! Providers: a deploy brings each vendor's account to what the files configure, so that a plan
//! computed after it changes nothing, and it changes nothing the locket does not own.

use std::assert_matches;

use manifest::{Bucket, Locket};
use schema::provider::{Account, bucket};
use schema::test::CLOUD;
use schema::{Hostname, Name, Placement, Site};
use serde_json::{Value, json};
use tests::vendors::{OWNER, PROJECT, ZONE};
use tests::{Builder, Exit, Sim, Verb, each_seed, locket, machine};

/// The provider of the project [`PROJECT`].
static GOOGLE: Name = Name::from_static("google-cloud");

/// Returns the builder of `locket` with the zone's settings, which configure its setting `ssl`,
/// and the GitHub owner's, which list one member and one repository.
fn accounts(mut locket: Locket) -> Builder {
    let zone = json!({ "settings": { "ssl": "strict" } });
    let owner = json!({
        "members": { "alice": { "role": "admin" } },
        "repositories": { "site": { "description": "the site" } },
    });
    for (vendor, name, settings) in [("cloudflare", ZONE, zone), ("github", OWNER, owner)] {
        let accounts = locket
            .accounts
            .entry(Name::from_static(vendor))
            .or_default();
        accounts.insert(name.to_owned(), settings);
    }
    Sim::builder(locket)
}

/// Returns the canonical locket with `cloud` in the zone `zone` and a relay, which bucket access
/// is federated from.
fn configured(zone: &str) -> Locket {
    let mut locket = locket();
    locket.relay = Some(Hostname::from_static("relay.example.org"));
    let cloud = locket.hosts.get_mut(&CLOUD).expect("cloud");
    cloud.machine = Some(machine(json!({ "google-cloud": {
        "account": PROJECT, "zone": zone, "machine-type": "c4a-standard-1",
    }})));
    locket
}

/// The things in the accounts that the locket did not create: a record of the zone, and an
/// instance and a bucket of the project.
type Foreign = (Option<Value>, Option<Value>, Option<Value>);

/// Returns the things of [`Foreign`] in `sim`.
fn foreign(sim: &Sim) -> Foreign {
    let records = sim.cloudflare().records.clone();
    let record = records
        .into_iter()
        .find(|record| record["name"] == "www.example.org");
    let google = sim.google();
    (
        record,
        google.resource("instances", "other").cloned(),
        google.buckets.get("other").cloned(),
    )
}

#[test]
fn a_plan_after_a_deploy_is_empty_and_nothing_foreign_changes() {
    each_seed(async || {
        let backup = Bucket {
            vendor: GOOGLE.clone(),
            account: PROJECT.to_owned(),
            directory: "/run/secrets/buckets/backup".to_owned(),
            path: "buckets/backup".to_owned(),
        };
        let sim = accounts(configured("australia-southeast1-b"))
            .evaluate(&CLOUD, move |evaluation| {
                evaluation.buckets.insert("backup".to_owned(), backup);
            })
            .undeclared()
            .start()
            .await;
        sim.cloudflare()
            .hold("A", "www.example.org", "192.0.2.1", None);
        sim.cloudflare()
            .settings
            .insert("ssl".to_owned(), json!("full"));
        sim.github()
            .members
            .insert("bob".to_owned(), "member".to_owned());
        sim.github().hold("old", false);
        let link = format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}");
        let other = json!({ "name": "other", "zone": format!("{link}/zones/australia-southeast1-b"),
            "machineType": format!("{link}/zones/australia-southeast1-b/machineTypes/e2-small"),
            "networkInterfaces": [{ "network": format!("{link}/global/networks/default"),
                "accessConfigs": [{ "natIP": "198.51.100.9" }] }] });
        sim.google()
            .compute
            .entry("instances".to_owned())
            .or_default()
            .insert("other".to_owned(), other);
        let other = json!({ "name": "other", "location": "US", "storageClass": "STANDARD" });
        sim.google().buckets.insert("other".to_owned(), other);
        let before = foreign(&sim);
        for locket in [
            configured("australia-southeast1-b"),
            configured("australia-southeast1-a"),
        ] {
            sim.configure(|configured| *configured = locket);
            sim.deploy().await;
            let diff = sim.run(Verb::Diff { locket: None }).await;
            assert_matches!(diff.exit, Ok(Exit::Converged));
            let marks = ['+', '-', '~', '±'];
            let changes = diff.text.lines().filter(|line| line.starts_with(marks));
            assert_eq!(changes.collect::<Vec<_>>(), Vec::<&str>::new());
            assert_eq!(foreign(&sim), before);
        }
    });
}

#[test]
fn a_project_with_no_bucket_is_asked_nothing_of_resource_manager() {
    each_seed(async || {
        let sim = accounts(locket()).start().await;
        let operator = sim.operator();
        let access = bucket::Access {
            account: Account {
                name: PROJECT.into(),
                settings: r#"{"buckets":{"location":"australia-southeast1"}}"#.into(),
            },
            buckets: Vec::new(),
        };
        let google = Placement {
            component: GOOGLE.clone(),
            site: Site::Operator,
        };
        let access = operator.request::<bucket::Access>(&google, access);
        assert_eq!(access.await.expect("no access").value, Vec::new());
        assert_eq!(sim.google().numbered, 0);
    });
}
