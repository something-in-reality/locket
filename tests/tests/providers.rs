//! Providers: a deploy brings each vendor's account to what the files configure, so that a plan
//! computed after it changes nothing, and it changes nothing the locket does not own.

use std::assert_matches;

use http::Method;
use manifest::{Bucket, Locket};
use schema::provider::{Account, bucket};
use schema::test::{CLOUD, GUEST};
use schema::{Hostname, Name, Placement, Site};
use serde_json::{Value, json};
use tests::vendors::{Failed, Failing, OWNER, PROJECT, ZONE};
use tests::{Builder, Exit, Sim, Verb, deploy, each_seed, locket, machine};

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
            .add("A", "www.example.org", "192.0.2.1", None);
        sim.cloudflare()
            .settings
            .insert("ssl".to_owned(), json!("full"));
        sim.github()
            .members
            .insert("bob".to_owned(), "member".to_owned());
        sim.github().add("old", false);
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

// A deletion that fails after it deletes a machine's instance leaves the machine's other
// resources: here the address of a host `old` that the files no longer configure.
#[test]
fn what_remains_of_a_machine_whose_instance_is_gone_is_deleted_by_the_next_deploy() {
    each_seed(async || {
        let sim = accounts(configured("australia-southeast1-b"))
            .undeclared()
            .start()
            .await;
        sim.deploy().await;
        let address = sim.google().resource("addresses", "test-cloud").cloned();
        let mut address = address.expect("the address of cloud's machine");
        address["name"] = json!("test-old");
        (sim.google().compute.entry("addresses".to_owned()))
            .or_default()
            .insert("test-old".to_owned(), address);
        let diff = sim.run(Verb::Diff { locket: None }).await;
        let deleted = "- google-cloud acme: machine old remains: address";
        let planned = diff.text.lines().any(|line| line == deleted);
        assert!(planned, "{}", diff.text);
        sim.deploy().await;
        assert_eq!(sim.google().resource("addresses", "test-old"), None);
        assert!(sim.google().resource("addresses", "test-cloud").is_some());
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

/// A vendor's stand-in, as a test of its failures uses it.
struct Vendor {
    /// Sets how the vendor fails.
    fail: fn(&Sim, Failing),
    /// Returns each request that the vendor applied and that is not a read.
    writes: fn(&Sim) -> Vec<(Method, String)>,
    /// Returns what the vendor's failures did.
    failed: fn(&Sim) -> Failed,
    /// Returns each thing the account has, by its kind and name, in order, once for each such
    /// thing.
    things: fn(&Sim) -> Vec<String>,
}

/// Cloudflare's stand-in.
const CLOUDFLARE: Vendor = Vendor {
    fail: |sim, failing| sim.cloudflare().fail(failing),
    writes: |sim| sim.cloudflare().writes(),
    failed: |sim| sim.cloudflare().failed(),
    things: |sim| {
        let cloudflare = sim.cloudflare();
        let records = cloudflare.records.iter().map(|record| {
            let (kind, name, content) = (&record["type"], &record["name"], &record["content"]);
            format!("record {kind} {name} {content}")
        });
        let settings = cloudflare.settings.keys().map(|id| format!("setting {id}"));
        let mut things: Vec<String> = records.chain(settings).collect();
        things.sort();
        things
    },
};

/// GitHub's stand-in.
const GITHUB: Vendor = Vendor {
    fail: |sim, failing| sim.github().fail(failing),
    writes: |sim| sim.github().writes(),
    failed: |sim| sim.github().failed(),
    things: |sim| {
        let github = sim.github();
        let named = |kind: &str, names: &mut dyn Iterator<Item = &String>| {
            names
                .map(|name| format!("{kind} {name}"))
                .collect::<Vec<_>>()
        };
        let mut things = named("repository", &mut github.repositories.keys());
        things.extend(named("member", &mut github.members.keys()));
        things.extend(named("invitation", &mut github.invitations.keys()));
        things.sort();
        things
    },
};

/// Google's stand-in. Its things include each upload in progress, and exclude the objects that
/// hosts write: those of a bucket that exists and is not a staging bucket, labelled with a host.
const GOOGLE_CLOUD: Vendor = Vendor {
    fail: |sim, failing| sim.google().fail(failing),
    writes: |sim| sim.google().writes(),
    failed: |sim| sim.google().failed(),
    things: |sim| {
        let google = sim.google();
        let compute = google.compute.iter().flat_map(|(collection, resources)| {
            resources
                .keys()
                .map(move |name| format!("{collection} {name}"))
        });
        let buckets = google.buckets.keys().map(|name| format!("bucket {name}"));
        let staging = |bucket: &String| {
            let labels = google.buckets.get(bucket).map(|bucket| &bucket["labels"]);
            labels.is_none_or(|labels| labels.get("locket-host").is_some())
        };
        let objects = google.objects.keys();
        let objects = objects.filter(|(bucket, _)| staging(bucket));
        let objects = objects.map(|(bucket, name)| format!("object {bucket}/{name}"));
        let uploads = google.uploads.values();
        let uploads = uploads.map(|(bucket, name, _)| format!("upload {bucket}/{name}"));
        let pools = google.pools.keys().map(|id| format!("pool {id}"));
        let providers = google.providers.keys();
        let providers = providers.map(|(pool, id)| format!("provider {pool}/{id}"));
        let things = compute.chain(buckets).chain(objects).chain(uploads);
        let mut things: Vec<String> = things.chain(pools).chain(providers).collect();
        things.sort();
        things
    },
};

/// Returns the lines of a plan of `sim`'s locket that change something.
async fn planned(sim: &Sim) -> Vec<String> {
    let diff = sim.run(Verb::Diff { locket: None }).await;
    assert_matches!(diff.exit, Ok(Exit::Converged), "{diff:?}");
    let marks = ['+', '-', '~', '±'];
    let changes = diff.text.lines().filter(|line| line.starts_with(marks));
    changes.map(str::to_owned).collect()
}

/// Returns each of `things` that `others` does not have, as often as it appears in `things`
/// beyond `others`.
fn beyond(things: &[String], others: &[String]) -> Vec<String> {
    let mut left = others.to_vec();
    let unmatched = things.iter().filter(|thing| {
        let found = left.iter().position(|other| other == *thing);
        found.map(|at| left.remove(at)).is_none()
    });
    unmatched.cloned().collect()
}

/// Returns whether each of `writes` is among `planned`, as often as it appears there at most.
fn within(writes: &[(Method, String)], planned: &[(Method, String)]) -> bool {
    let mut left = planned.to_vec();
    writes.iter().all(|write| {
        let found = left.iter().position(|planned| planned == write);
        found.map(|at| left.remove(at)).is_some()
    })
}

/// Deploys the locket of the simulation that `start` starts undeclared, once where `vendor` does
/// not fail and once where it fails as drawn from the seed ([`Failing::drawn`]). Asserts that the
/// deploy through the failures converges, writes to the vendor only what the other deploy wrote,
/// leaves the account with the same things as the other deploy, so that nothing it staged is
/// left behind, and leaves nothing to plan, and that the vendor refused a request, paged a
/// listing and, where `operated`, answered a poll of a running operation.
async fn converges_through(vendor: &Vendor, operated: bool, start: impl AsyncFn() -> Sim) {
    let calm = start().await;
    calm.deploy().await;
    let written = (vendor.writes)(&calm);
    let had = (vendor.things)(&calm);
    drop(calm);
    let sim = start().await;
    (vendor.fail)(&sim, Failing::drawn(sim.seed()));
    sim.deploy().await;
    let writes = (vendor.writes)(&sim);
    assert!(within(&writes, &written), "{writes:?} beyond {written:?}");
    let has = (vendor.things)(&sim);
    let (left, missing) = (beyond(&has, &had), beyond(&had, &has));
    assert_eq!(
        (left, missing),
        (Vec::new(), Vec::new()),
        "left behind, and missing"
    );
    assert_eq!(planned(&sim).await, Vec::<String>::new());
    let failed = (vendor.failed)(&sim);
    let polled = !operated || failed.running > 0;
    assert!(
        failed.refused > 0 && failed.paged > 0 && polled,
        "{failed:?}"
    );
}

#[test]
fn a_deploy_through_cloudflares_failures_converges_and_writes_only_its_plan() {
    each_seed(async || {
        converges_through(&CLOUDFLARE, false, async || {
            let sim = accounts(locket()).undeclared().start().await;
            for (at, name) in ["a", "b", "c"].into_iter().enumerate() {
                let name = format!("{name}.example.org");
                let address = format!("192.0.2.{}", at + 1);
                sim.cloudflare().add("A", &name, &address, None);
            }
            sim
        })
        .await;
    });
}

#[test]
fn a_deploy_through_githubs_failures_converges_and_writes_only_its_plan() {
    each_seed(async || {
        converges_through(&GITHUB, false, async || {
            let sim = accounts(locket()).undeclared().start().await;
            for login in ["bob", "carol"] {
                let member = "member".to_owned();
                sim.github().members.insert(login.to_owned(), member);
            }
            sim.github().add("old", false);
            sim.github().add("older", true);
            sim
        })
        .await;
    });
}

#[test]
fn a_deploy_through_googles_failures_converges_and_writes_only_its_plan() {
    each_seed(async || {
        converges_through(&GOOGLE_CLOUD, true, async || {
            let bucket = |name: &str| Bucket {
                vendor: GOOGLE.clone(),
                account: PROJECT.to_owned(),
                directory: format!("/run/secrets/buckets/{name}"),
                path: format!("buckets/{name}"),
            };
            let (backup, archive) = (bucket("backup"), bucket("archive"));
            let sim = accounts(configured("australia-southeast1-b"))
                .evaluate(&CLOUD, move |evaluation| {
                    evaluation.buckets.insert("backup".to_owned(), backup);
                })
                .evaluate(&GUEST, move |evaluation| {
                    evaluation.buckets.insert("archive".to_owned(), archive);
                })
                .undeclared()
                .start()
                .await;
            let other = json!({ "name": "other", "location": "US", "storageClass": "STANDARD" });
            sim.google().buckets.insert("other".to_owned(), other);
            sim
        })
        .await;
    });
}

/// Deploys the locket of the simulation that `start` starts undeclared, once where `vendor` does
/// not fail and once where it loses the answers to some of the writes it acts on
/// ([`Failing::lost`]), then deploys again where it does not, which converges. Asserts that the
/// deploy that lost answers wrote to the vendor only what the other deploy wrote, so that it
/// sent no write whose answer was lost again and made no change twice, and that the account then
/// has the same things as after the other deploy, and nothing to plan. An upload in progress is
/// not compared: Cloud Storage keeps a resumable upload until it expires a week later, and no
/// client can cancel one whose session it never learned.
async fn converges_after_lost_answers(vendor: &Vendor, start: impl AsyncFn() -> Sim) {
    let things = |sim: &Sim| -> Vec<String> {
        let things = (vendor.things)(sim).into_iter();
        things
            .filter(|thing| !thing.starts_with("upload "))
            .collect()
    };
    let calm = start().await;
    calm.deploy().await;
    let (written, had) = ((vendor.writes)(&calm), things(&calm));
    drop(calm);
    let sim = start().await;
    let losing = Failing {
        lost: 20,
        ..Failing::default()
    };
    (vendor.fail)(&sim, losing);
    let lost = sim.run(deploy()).await;
    let writes = (vendor.writes)(&sim);
    assert!(within(&writes, &written), "{writes:?} beyond {written:?}");
    let failed = (vendor.failed)(&sim);
    assert!(failed.lost > 0, "{failed:?}: {lost:?}");
    (vendor.fail)(&sim, Failing::default());
    sim.deploy().await;
    let has = things(&sim);
    let (left, missing) = (beyond(&has, &had), beyond(&had, &has));
    assert_eq!(
        (left, missing),
        (Vec::new(), Vec::new()),
        "left behind, and missing"
    );
    assert_eq!(planned(&sim).await, Vec::<String>::new());
}

#[test]
fn a_deploy_through_cloudflares_lost_answers_makes_each_change_once_and_converges() {
    each_seed(async || {
        converges_after_lost_answers(&CLOUDFLARE, async || {
            accounts(locket()).undeclared().start().await
        })
        .await;
    });
}

#[test]
fn a_deploy_through_githubs_lost_answers_makes_each_change_once_and_converges() {
    each_seed(async || {
        converges_after_lost_answers(&GITHUB, async || {
            let sim = accounts(locket()).undeclared().start().await;
            sim.github().add("old", false);
            sim
        })
        .await;
    });
}

#[test]
fn a_deploy_through_googles_lost_answers_makes_each_change_once_and_converges() {
    each_seed(async || {
        converges_after_lost_answers(&GOOGLE_CLOUD, async || {
            let backup = Bucket {
                vendor: GOOGLE.clone(),
                account: PROJECT.to_owned(),
                directory: "/run/secrets/buckets/backup".to_owned(),
                path: "buckets/backup".to_owned(),
            };
            accounts(configured("australia-southeast1-b"))
                .evaluate(&CLOUD, move |evaluation| {
                    evaluation.buckets.insert("backup".to_owned(), backup);
                })
                .undeclared()
                .start()
                .await
        })
        .await;
    });
}
