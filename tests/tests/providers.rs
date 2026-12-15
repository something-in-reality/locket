//! Providers: a deploy brings each vendor's account to what the files configure, so that a plan
//! made after it changes nothing, and it changes nothing the locket does not own.

use std::assert_matches;

use manifest::{Bucket, Locket};
use schema::declaration::Platform;
use schema::provider::{Account, bucket, cost};
use schema::test::{CLOUD, LAPTOP};
use schema::{Hostname, Name};
use serde_json::{Value, json};
use tests::hypervisor::Guest;
use tests::vendors::{OWNER, PROJECT, ZONE};
use tests::{Builder, Exit, Sim, Verb, each_seed, host, locket, machine};

/// The provider of the project [`PROJECT`].
static GOOGLE: Name = Name::from_static("google-cloud");

/// The guest of the laptop, which its hypervisor creates.
const VM: Name = Name::from_static("vm");

/// The project's file, which configures the dataset its cost is read from and where its buckets
/// are created.
const PROJECT_FILE: &str = r#"
billing-export = "acme.billing"
buckets = { location = "australia-southeast1" }
"#;

/// Returns the builder of `locket` with a file for each account: the zone's, which configures
/// its setting `ssl`; the project's; and the GitHub owner's, which lists one member and one
/// repository.
fn accounts(locket: Locket) -> Builder {
    Sim::builder(locket)
        .write(
            &format!("accounts/cloudflare/{ZONE}.toml"),
            r#"settings = { ssl = "strict" }"#,
        )
        .write(&format!("accounts/google-cloud/{PROJECT}.toml"), PROJECT_FILE)
        .write(
            &format!("accounts/github/{OWNER}.toml"),
            "[members.alice]\nrole = \"admin\"\n\n[repositories.site]\ndescription = \"the site\"\n",
        )
}

/// Returns the canonical locket with `cloud` in the zone `zone`, a relay, which bucket access is
/// federated from, and the guest [`VM`] with `memory`.
fn configured(zone: &str, memory: &str) -> Locket {
    let mut locket = locket();
    locket.relay = Some(Hostname::from_static("relay.example.org"));
    let cloud = locket.hosts.get_mut(&CLOUD).expect("cloud");
    cloud.machine = Some(machine(json!({ "google-cloud": {
        "account": PROJECT, "zone": zone, "machine-type": "c4a-standard-1",
    }})));
    let mut vm = host(Platform::Aarch64Linux, []);
    vm.machine = Some(machine(json!({ "hypervisor": {
        "host": LAPTOP.as_str(), "memory": memory, "disk": "20GiB",
    }})));
    locket.hosts.insert(VM, vm);
    locket
}

/// The things in the accounts that the locket did not create: a record of the zone, an instance
/// and a bucket of the project, and a guest of the laptop.
type Foreign = (Option<Value>, Option<Value>, Option<Value>, Option<Guest>);

/// Returns the things of [`Foreign`] in `sim`.
fn foreign(sim: &Sim) -> Foreign {
    let records = sim.cloudflare().records.clone();
    let record = records
        .into_iter()
        .find(|record| record["name"] == "www.example.org");
    let google = sim.google();
    let guests = sim.host(&LAPTOP).hypervisor().guests();
    (
        record,
        google.resource("instances", "other").cloned(),
        google.buckets.get("other").cloned(),
        guests.get(&Name::from_static("other")).cloned(),
    )
}

#[test]
fn a_plan_after_a_deploy_is_empty_and_nothing_foreign_changes() {
    each_seed(async || {
        let backup = Bucket {
            vendor: GOOGLE.clone(),
            account: PROJECT.to_owned(),
            directory: "/run/buckets/backup".to_owned(),
        };
        let sim = accounts(configured("australia-southeast1-b", "4GiB"))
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
        let other = Guest {
            memory: "2GiB".to_owned(),
            disk: "10GiB".to_owned(),
            labels: [("locket".to_owned(), "another".to_owned())].into(),
            image: Vec::new(),
        };
        sim.host(&LAPTOP)
            .hypervisor()
            .insert(Name::from_static("other"), other);
        let held = foreign(&sim);
        for locket in [
            configured("australia-southeast1-b", "4GiB"),
            configured("australia-southeast1-a", "8GiB"),
        ] {
            sim.configure(|configured| *configured = locket);
            sim.deploy().await;
            let diff = sim.run(Verb::Diff { locket: None }).await;
            assert_matches!(diff.exit, Ok(Exit::Converged));
            let marks = ['+', '-', '~', '±'];
            let changes = diff.text.lines().filter(|line| line.starts_with(marks));
            assert_eq!(changes.collect::<Vec<_>>(), Vec::<&str>::new());
            assert_eq!(foreign(&sim), held);
        }
    });
}

#[test]
fn cost_answers_the_current_and_previous_month() {
    each_seed(async || {
        let sim = accounts(locket()).start().await;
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
        let sim = accounts(locket()).start().await;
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
