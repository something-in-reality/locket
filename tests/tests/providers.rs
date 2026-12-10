//! The providers on the canonical locket, each test a rule of one.
//!
//! The operator's kernel runs the provider of each account the files state, and a test sends it a
//! plan or an apply as the command does. The vendors answer from the account their stand-in holds.

use std::assert_matches;
use std::collections::BTreeMap;
use std::io::{Cursor, Read, Seek, Write};

use http::{Method, StatusCode};
use locket_test::vendors::{ADDRESS, DISK, PROJECT, ZONE, disk, esp, frame};
use locket_test::{LOCKET, Sim, expect};
use schema::native::Request;
use schema::provider::cost::{self, Charge, Month};
use schema::provider::dns::{Kind, Record};
use schema::provider::machine::{self, Machine, Platform, Ports};
use schema::provider::{Account, Apply, Change, Outcome, Plan, Resource, Update};
use schema::test::LOCKET as NAME;
use schema::{Error, Name};
use serde_json::{Value, json};

/// The provider of DNS records.
const CLOUDFLARE: &str = "cloudflare";

/// The provider of machines and buckets in a Google Cloud project.
const GOOGLE_CLOUD: &str = "google-cloud";

/// The image every machine is made from.
const IMAGE: &str = "aarch64-linux.raw.zst";

/// The settings of the machine `guest` Google Cloud makes.
const FORGE: &str = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1" }"#;

/// The settings of `guest` with its boot disk snapshotted daily, each snapshot kept 14 days.
const SNAPSHOTTED: &str = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "1d", keep = "14d" } }"#;

/// The credential of `guest`.
const CREDENTIAL: &[u8] = b"the credential of guest";

/// The file of the zone the settings tests state.
const ZONE_FILE: &str = r#"
    settings = { ssl = "strict", min_tls_version = "1.2" }
    bot-management = { fight_mode = false, ai_training = "block" }
"#;

/// Starts the canonical locket whose release is `provider` alone.
async fn started(provider: &str) -> Sim {
    Sim::builder(LOCKET).release(&[provider]).start().await
}

/// Starts the canonical locket whose release is Google Cloud's provider, with the image of every
/// machine in the command's directory of images.
async fn google() -> Sim {
    let sim = started(GOOGLE_CLOUD).await;
    let images = sim.directory().join("command/state/operator/images");
    std::fs::write(images.join(IMAGE), frame(&disk())).expect("the image");
    sim
}

/// Sends `request` to `provider` as the operator and returns its answer.
async fn ask<R: Request>(sim: &Sim, provider: &str, request: R) -> Result<R::Response, Error> {
    let provider: Name = provider.parse().expect("a component's name");
    let answer = sim.request::<R>(&provider, None, request).await;
    answer.map(|message| message.value)
}

/// Returns the plan of `stated` in `account` of `provider`.
async fn plan<S>(
    sim: &Sim,
    provider: &str,
    account: &Account,
    stated: S,
) -> Result<Vec<Change>, Error>
where
    Plan<S>: Request<Response = Vec<Change>>,
{
    let account = account.clone();
    ask(sim, provider, Plan { account, stated }).await
}

/// Has `provider` plan `stated` in `account` again and make each change of `consented`.
async fn apply<S>(
    sim: &Sim,
    provider: &str,
    account: &Account,
    stated: S,
    consented: Vec<Change>,
) -> Result<Vec<Outcome>, Error>
where
    Apply<S>: Request<Response = Vec<Outcome>>,
{
    let account = account.clone();
    let apply = Apply {
        account,
        stated,
        consented,
    };
    ask(sim, provider, apply).await
}

/// Returns the account `name` whose file's text is `file`.
fn account(name: &str, file: &str) -> Account {
    Account {
        name: name.into(),
        file: file.into(),
    }
}

/// Returns a thing of `kind` named `name` whose state is `state`, as a plan shows it.
fn resource(kind: &str, name: &str, state: &str) -> Resource {
    Resource {
        kind: kind.into(),
        name: name.into(),
        state: state.into(),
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

/// Returns the bytes of the credential in the credentials' directory of the FAT volume `volume`.
fn credential<V: Read + Write + Seek>(volume: V) -> Vec<u8> {
    let fat = fatfs::FileSystem::new(volume, fatfs::FsOptions::new()).expect("a FAT volume");
    let [loader, credentials] = provider::disk::CREDENTIALS;
    let directory = fat
        .root_dir()
        .open_dir(loader)
        .expect("the loader's directory");
    let directory = directory
        .open_dir(credentials)
        .expect("the credentials' directory");
    let mut file = directory
        .open_file(provider::disk::CREDENTIAL)
        .expect("the credential's file");
    let mut held = Vec::new();
    file.read_to_end(&mut held).expect("its bytes");
    held
}

/// Returns the mark the locket of `sim` puts on what its providers make.
fn owner(sim: &Sim) -> String {
    let locket = schema::test::root(sim.seed()).child(&NAME).id();
    provider::owner(&locket)
}

/// Returns the label Google Cloud's objects of the locket of `sim` carry: its id in z-base-32.
fn label(sim: &Sim) -> String {
    schema::test::root(sim.seed()).child(&NAME).id().to_z32()
}

/// Returns each line of `changes`, as a plan writes it.
fn lines(changes: &[Change]) -> String {
    let lines: Vec<String> = changes.iter().map(ToString::to_string).collect();
    lines.join("\n")
}

/// Returns `outcomes` where each made or deleted its change.
fn made(outcomes: Result<Vec<Outcome>, Error>) -> Vec<Outcome> {
    let outcomes = outcomes.expect("an apply");
    let done = |outcome: &Outcome| matches!(outcome, Outcome::Made(_) | Outcome::Deleted);
    assert!(outcomes.iter().all(done), "{outcomes:?}");
    outcomes
}

#[tokio::test(start_paused = true)]
async fn a_plan_of_an_empty_account_lists_everything_declared_as_to_make_and_changes_nothing() {
    let sim = started(CLOUDFLARE).await;
    let zone = account(ZONE, "");
    let plan = plan(&sim, CLOUDFLARE, &zone, records())
        .await
        .expect("a plan");
    assert_matches!(
        &plan[..],
        [Change::Create(_), Change::Create(_), Change::Create(_)]
    );
    expect![[r#"
        + record www.example.org A 192.0.2.1
        + record example.org MX 10 mail.example.org
        + record _dmarc.example.org TXT v=DMARC1; p=reject"#]]
    .assert_eq(&lines(&plan));
    assert_eq!(sim.cloudflare().writes(), []);
    assert!(sim.cloudflare().records.is_empty());
}

#[tokio::test(start_paused = true)]
async fn apply_makes_exactly_the_plan_s_changes_marked_and_a_second_plan_is_empty() {
    let sim = started(CLOUDFLARE).await;
    let zone = account(ZONE, "");
    let planned = plan(&sim, CLOUDFLARE, &zone, records())
        .await
        .expect("a plan");
    let outcomes = apply(&sim, CLOUDFLARE, &zone, records(), planned).await;
    assert_matches!(
        &outcomes.expect("an apply")[..],
        [Outcome::Made(_), Outcome::Made(_), Outcome::Made(_)]
    );
    let post = (Method::POST, "zones/z1/dns_records".to_owned());
    assert_eq!(sim.cloudflare().writes(), vec![post; 3]);
    let held = sim.cloudflare().records.clone();
    assert_eq!(held.len(), 3);
    let mark = owner(&sim);
    assert!(
        held.iter().all(|record| record["comment"] == mark),
        "{held:?}"
    );
    let again = plan(&sim, CLOUDFLARE, &zone, records()).await;
    assert_eq!(again, Ok(Vec::new()));
}

#[tokio::test(start_paused = true)]
async fn a_thing_the_provider_did_not_mark_is_never_changed_or_deleted_and_a_declared_name_it_holds_is_refused()
 {
    let sim = started(CLOUDFLARE).await;
    let zone = account(ZONE, "");
    sim.cloudflare()
        .hold("A", "www.example.org", "198.51.100.7", None);
    let elsewhere = elsewhere(&sim);
    sim.cloudflare()
        .hold("A", "other.example.org", "198.51.100.8", Some(&elsewhere));
    let held = sim.cloudflare().records.clone();
    let refused = plan(&sim, CLOUDFLARE, &zone, records()).await;
    assert_matches!(refused, Err(Error::Reject(_)));
    let mail = vec![record("mail.example.org", Kind::A, "192.0.2.2")];
    let planned = plan(&sim, CLOUDFLARE, &zone, mail.clone()).await;
    assert_matches!(planned.as_deref(), Ok([Change::Create(_)]));
    let other = resource("record", "other.example.org A", "198.51.100.8");
    let forged = vec![
        Change::Update(Update {
            from: other.clone(),
            to: resource("record", "other.example.org A", "192.0.2.9"),
        }),
        Change::Delete(other),
        Change::Delete(resource("record", "www.example.org A", "198.51.100.7")),
    ];
    let outcomes = apply(&sim, CLOUDFLARE, &zone, mail, forged).await;
    assert_matches!(
        outcomes.as_deref(),
        Ok([Outcome::Left(_), Outcome::Left(_), Outcome::Left(_)])
    );
    assert_eq!(sim.cloudflare().writes(), []);
    assert_eq!(sim.cloudflare().records, held);
}

#[tokio::test(start_paused = true)]
async fn a_thing_marked_and_no_longer_declared_is_planned_as_a_deletion() {
    let sim = started(CLOUDFLARE).await;
    let zone = account(ZONE, "");
    let planned = plan(&sim, CLOUDFLARE, &zone, records())
        .await
        .expect("a plan");
    made(apply(&sim, CLOUDFLARE, &zone, records(), planned).await);
    let kept = records()[..1].to_vec();
    let planned = plan(&sim, CLOUDFLARE, &zone, kept.clone())
        .await
        .expect("a plan");
    assert_matches!(&planned[..], [Change::Delete(_), Change::Delete(_)]);
    let outcomes = apply(&sim, CLOUDFLARE, &zone, kept.clone(), planned).await;
    assert_eq!(outcomes, Ok(vec![Outcome::Deleted, Outcome::Deleted]));
    assert_eq!(sim.cloudflare().records.len(), 1);
    assert_eq!(plan(&sim, CLOUDFLARE, &zone, kept).await, Ok(Vec::new()));
}

#[tokio::test(start_paused = true)]
async fn a_record_is_written_to_the_zone_its_account_is_and_one_the_zone_does_not_hold_is_refused()
{
    let sim = started(CLOUDFLARE).await;
    sim.cloudflare().zones.extend([
        ("z2".to_owned(), "example.com".to_owned()),
        ("z3".to_owned(), "dev.example.org".to_owned()),
    ]);
    let stated = [
        (ZONE, record("www.example.org", Kind::A, "192.0.2.1")),
        (
            "example.com",
            record("example.com", Kind::Mx, "10 mail.example.com"),
        ),
        (
            "dev.example.org",
            record("a.dev.example.org", Kind::A, "192.0.2.2"),
        ),
    ];
    for (zone, record) in &stated {
        let (zone, records) = (account(zone, ""), vec![record.clone()]);
        let planned = plan(&sim, CLOUDFLARE, &zone, records.clone())
            .await
            .expect("a plan");
        let outcomes = apply(&sim, CLOUDFLARE, &zone, records.clone(), planned).await;
        assert_matches!(outcomes.as_deref(), Ok([Outcome::Made(_)]));
        let again = plan(&sim, CLOUDFLARE, &zone, records).await;
        assert_eq!(again, Ok(Vec::new()));
    }
    let written: Vec<(Method, String)> = ["z1", "z2", "z3"]
        .map(|zone| (Method::POST, format!("zones/{zone}/dns_records")))
        .into();
    assert_eq!(sim.cloudflare().writes(), written);
    let elsewhere = vec![record("www.example.net", Kind::A, "192.0.2.3")];
    let refused = plan(&sim, CLOUDFLARE, &account(ZONE, ""), elsewhere).await;
    assert_matches!(refused, Err(Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn a_vendor_s_rate_limit_is_retry_and_a_refused_request_is_reject() {
    let sim = started(CLOUDFLARE).await;
    let zone = account(ZONE, "");
    let limited = json!({ "success": false, "errors": [{ "code": 971, "message": "throttled" }] });
    sim.cloudflare().answer = Some((StatusCode::TOO_MANY_REQUESTS, limited));
    let retried = plan(&sim, CLOUDFLARE, &zone, records()).await;
    assert_matches!(retried, Err(Error::Retry(_)));
    let refused = json!({ "success": false, "errors": [{ "code": 9109, "message": "Invalid access token" }] });
    sim.cloudflare().answer = Some((StatusCode::FORBIDDEN, refused));
    let rejected = plan(&sim, CLOUDFLARE, &zone, records()).await;
    assert_matches!(rejected, Err(Error::Reject(_)));
}

/// Has the zone hold `ssl` and `always_use_https` off, and Bot Fight Mode and JavaScript
/// detections on.
fn hold_zone(sim: &Sim) {
    let mut cloudflare = sim.cloudflare();
    cloudflare.settings = BTreeMap::from([
        ("ssl".to_owned(), json!("off")),
        ("always_use_https".to_owned(), json!("off")),
    ]);
    cloudflare.bot_management = json!({
        "fight_mode": true, "ai_training": "disabled", "enable_js": true, "using_latest_model": null,
    });
}

#[tokio::test(start_paused = true)]
async fn a_zone_s_settings_and_bot_management_are_planned_from_its_file_and_applied() {
    let sim = started(CLOUDFLARE).await;
    hold_zone(&sim);
    let zone = account(ZONE, ZONE_FILE);
    let planned = plan(&sim, CLOUDFLARE, &zone, ()).await.expect("a plan");
    expect![[r#"
        + setting min_tls_version "1.2"
        ~ setting ssl "off" -> setting ssl "strict"
        ~ bot-management example.org {"ai_training":"disabled","fight_mode":true} -> bot-management example.org {"ai_training":"block","fight_mode":false}"#]]
    .assert_eq(&lines(&planned));
    assert_eq!(sim.cloudflare().writes(), []);
    made(apply(&sim, CLOUDFLARE, &zone, (), planned).await);
    assert_eq!(plan(&sim, CLOUDFLARE, &zone, ()).await, Ok(Vec::new()));
}

#[tokio::test(start_paused = true)]
async fn a_provider_changes_nothing_its_file_does_not_state() {
    let sim = started(CLOUDFLARE).await;
    hold_zone(&sim);
    let zone = account(ZONE, ZONE_FILE);
    let planned = plan(&sim, CLOUDFLARE, &zone, ()).await.expect("a plan");
    made(apply(&sim, CLOUDFLARE, &zone, (), planned).await);
    {
        let cloudflare = sim.cloudflare();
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
    let unstated = resource("setting", "always_use_https", "\"off\"");
    let outcomes = apply(&sim, CLOUDFLARE, &zone, (), vec![Change::Delete(unstated)]).await;
    assert_matches!(outcomes.as_deref(), Ok([Outcome::Left(_)]));
    assert_eq!(sim.cloudflare().settings["always_use_https"], json!("off"));
}

/// Returns the machine of the host `host`, its settings the table `settings` and its credential
/// `credential`.
fn machine(host: &str, settings: &str, credential: &[u8]) -> Machine {
    Machine {
        host: host.into(),
        platform: Platform::Aarch64Linux,
        settings: settings.into(),
        image: IMAGE.into(),
        credential: credential.to_vec(),
        ports: Ports {
            tcp: vec![22, 443],
            udp: Vec::new(),
        },
    }
}

/// Returns the machine `guest` Google Cloud makes.
fn guest() -> Machine {
    machine("guest", FORGE, CREDENTIAL)
}

/// Returns the project, as Google Cloud's provider's account.
fn project() -> Account {
    account(PROJECT, "")
}

/// Returns the plan of Google Cloud's machines that makes the project hold `stated`.
async fn planned(sim: &Sim, stated: Vec<Machine>) -> Vec<Change> {
    plan(sim, GOOGLE_CLOUD, &project(), stated)
        .await
        .expect("a plan")
}

/// Has Google Cloud plan `stated` again and make each change of `consented`.
async fn applied(
    sim: &Sim,
    stated: Vec<Machine>,
    consented: Vec<Change>,
) -> Result<Vec<Outcome>, Error> {
    apply(sim, GOOGLE_CLOUD, &project(), stated, consented).await
}

/// Has Google Cloud make `stated`, and returns it as made.
async fn make(sim: &Sim, stated: Machine) -> Resource {
    let plan = planned(sim, vec![stated.clone()]).await;
    let creates = plan
        .into_iter()
        .filter(|change| matches!(change, Change::Create(_)));
    let outcomes = applied(sim, vec![stated], creates.collect()).await;
    match outcomes.as_deref() {
        Ok([Outcome::Made(made)]) => made.clone(),
        _ => panic!("one machine is made: {outcomes:?}"),
    }
}

/// Returns the addresses Google Cloud's project assigned the machine of `host`.
async fn addresses(sim: &Sim, host: &str) -> Vec<String> {
    let machines = machine::Machines { account: project() };
    let held = ask(sim, GOOGLE_CLOUD, machines)
        .await
        .expect("the machines");
    let held = held.into_iter().find(|held| held.host == host);
    held.map(|held| held.addresses).unwrap_or_default()
}

/// Returns each request of Compute Engine's API the project was sent that is no read.
fn compute_writes(sim: &Sim) -> Vec<(Method, String)> {
    let google = sim.google();
    let writes = google
        .requests
        .iter()
        .filter(|(method, _)| method != Method::GET);
    writes.cloned().collect()
}

/// Returns where in the project's requests `method` of `path` was first sent.
fn sent(sim: &Sim, method: &Method, path: &str) -> usize {
    let google = sim.google();
    let mut requests = google.requests.iter();
    let found = requests.position(|(sent, at)| sent == method && at == path);
    found.unwrap_or_else(|| panic!("{method} {path} is sent: {:?}", google.requests))
}

#[tokio::test(start_paused = true)]
async fn google_cloud_makes_a_machine_with_its_host_s_credential_on_a_volume_of_its_own() {
    let sim = google().await;
    let guest = guest();
    let plan = planned(&sim, vec![guest.clone()]).await;
    assert_matches!(&plan[..], [Change::Create(_)]);
    make(&sim, guest.clone()).await;
    assert_eq!(
        addresses(&sim, "guest").await.first().map(String::as_str),
        Some(ADDRESS)
    );
    let (volume, instance) = {
        let google = sim.google();
        let volume = google
            .uploaded
            .iter()
            .find(|(object, _)| object == "volume.tar.gz");
        let volume = volume
            .expect("the credential's volume is uploaded")
            .1
            .clone();
        (volume, google.instances["test-guest"].clone())
    };
    assert_eq!(instance["labels"]["locket"], label(&sim));
    assert_eq!(
        instance["disks"][1]["initializeParams"]["sourceImage"],
        format!("projects/{PROJECT}/global/images/test-guest-volume")
    );
    let mut archive = tar::Archive::new(flate2::read::GzDecoder::new(volume.as_slice()));
    let mut entries = archive.entries().expect("the archive's entries");
    let mut entry = entries.next().expect("one entry").expect("an entry");
    let mut fat = vec![0; provider::disk::VOLUME as usize];
    entry.read_exact(&mut fat).expect("the volume");
    assert_eq!(credential(Cursor::new(fat)), CREDENTIAL);
    assert!(
        sim.google().buckets.is_empty(),
        "the staging bucket is deleted"
    );
    assert_eq!(planned(&sim, vec![guest]).await, Vec::new());
}

#[tokio::test(start_paused = true)]
async fn google_cloud_answers_a_project_s_cost_from_the_billing_export_its_file_names_and_none_where_it_names_none()
 {
    let sim = started(GOOGLE_CLOUD).await;
    let row = |month: &str, service: &str, amount: &str| json!({ "f": [{ "v": month }, { "v": service }, { "v": "AUD" }, { "v": amount }] });
    sim.google().rows = vec![
        row("202611", "Compute Engine", "130.1"),
        row("202612", "Cloud Storage", "2.35"),
        row("202612", "Compute Engine", "10"),
    ];
    let asked = |file: &str| cost::Cost {
        account: account(PROJECT, file),
    };
    let cost = ask(
        &sim,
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
    let expected = vec![
        month(
            "2026-12",
            vec![
                charge("Compute Engine", 10_000_000),
                charge("Cloud Storage", 2_350_000),
            ],
        ),
        month("2026-11", vec![charge("Compute Engine", 130_100_000)]),
    ];
    assert_eq!(cost, Ok(Some(expected)));
    let (project, query) = sim.google().queries[0].clone();
    assert_eq!(project, "acme-infra");
    assert_eq!(
        query["queryParameters"][0]["parameterValue"]["value"],
        PROJECT
    );
    assert_eq!(query["maximumBytesBilled"], "1073741824");
    assert_eq!(ask(&sim, GOOGLE_CLOUD, asked("")).await, Ok(None));
    assert_eq!(sim.google().queries.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_machine_s_snapshot_schedule_is_made_after_its_instance_marked_and_attached_to_its_boot_disk()
 {
    let sim = google().await;
    let guest = machine("guest", SNAPSHOTTED, CREDENTIAL);
    let plan = planned(&sim, vec![guest.clone()]).await;
    expect![[r#"+ machine guest aarch64-linux { zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "1d", keep = "14d" } } tcp 22,443"#]]
    .assert_eq(&lines(&plan));
    make(&sim, guest.clone()).await;
    {
        let google = sim.google();
        let policy = &google.policies["test-guest"];
        assert_eq!(policy["description"], owner(&sim));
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
            (&json!(label(&sim)), &json!("guest"))
        );
        let disk = &google.disks["test-guest"];
        assert_eq!(disk["resourcePolicies"], json!([policy["selfLink"]]));
    }
    let instance = sent(&sim, &Method::POST, "zones/us-central1-a/instances");
    let schedule = sent(&sim, &Method::POST, "regions/us-central1/resourcePolicies");
    let attached = sent(
        &sim,
        &Method::POST,
        "zones/us-central1-a/disks/test-guest/addResourcePolicies",
    );
    assert!(instance < schedule && schedule < attached);
    assert_eq!(planned(&sim, vec![guest]).await, Vec::new());
}

#[tokio::test(start_paused = true)]
async fn a_changed_snapshot_schedule_is_an_update_in_place_and_replaces_no_machine() {
    let sim = google().await;
    make(&sim, machine("guest", SNAPSHOTTED, CREDENTIAL)).await;
    let hourly = r#"{ zone = "us-central1-a", machine-type = "c4a-standard-1", snapshots = { every = "4h", keep = "7d" } }"#;
    let hourly = machine("guest", hourly, CREDENTIAL);
    let plan = planned(&sim, vec![hourly.clone()]).await;
    assert_matches!(&plan[..], [Change::Update(_)]);
    sim.google().requests.clear();
    let outcomes = applied(&sim, vec![hourly.clone()], plan).await;
    assert_matches!(outcomes.as_deref(), Ok([Outcome::Made(_)]));
    let written: Vec<(Method, String)> = [
        (
            Method::PATCH,
            "regions/us-central1/resourcePolicies/test-guest",
        ),
        (Method::PATCH, "global/firewalls/test-guest"),
    ]
    .map(|(method, path)| (method, path.to_owned()))
    .into();
    assert_eq!(compute_writes(&sim), written);
    {
        let google = sim.google();
        let schedule = &google.policies["test-guest"]["snapshotSchedulePolicy"];
        assert_eq!(schedule["schedule"]["hourlySchedule"]["hoursInCycle"], 4);
        assert_eq!(schedule["retentionPolicy"]["maxRetentionDays"], 7);
    }
    assert_eq!(planned(&sim, vec![hourly]).await, Vec::new());
    let unsnapshotted = guest();
    let plan = planned(&sim, vec![unsnapshotted.clone()]).await;
    assert_matches!(&plan[..], [Change::Update(_)]);
    sim.google().requests.clear();
    let outcomes = applied(&sim, vec![unsnapshotted.clone()], plan).await;
    assert_matches!(outcomes.as_deref(), Ok([Outcome::Made(_)]));
    let written: Vec<(Method, String)> = [
        (
            Method::POST,
            "zones/us-central1-a/disks/test-guest/removeResourcePolicies",
        ),
        (
            Method::DELETE,
            "regions/us-central1/resourcePolicies/test-guest",
        ),
        (Method::PATCH, "global/firewalls/test-guest"),
    ]
    .map(|(method, path)| (method, path.to_owned()))
    .into();
    assert_eq!(compute_writes(&sim), written);
    assert!(sim.google().policies.is_empty());
    assert_eq!(planned(&sim, vec![unsnapshotted]).await, Vec::new());
}

#[tokio::test(start_paused = true)]
async fn a_machine_s_snapshot_schedule_is_deleted_after_its_instance() {
    let sim = google().await;
    make(&sim, machine("guest", SNAPSHOTTED, CREDENTIAL)).await;
    let plan = planned(&sim, Vec::new()).await;
    assert_matches!(&plan[..], [Change::Delete(_)]);
    assert_eq!(
        applied(&sim, Vec::new(), plan).await,
        Ok(vec![Outcome::Deleted])
    );
    let instance = sent(
        &sim,
        &Method::DELETE,
        "zones/us-central1-a/instances/test-guest",
    );
    let schedule = sent(
        &sim,
        &Method::DELETE,
        "regions/us-central1/resourcePolicies/test-guest",
    );
    assert!(instance < schedule);
    let google = sim.google();
    assert!(google.instances.is_empty() && google.disks.is_empty());
    assert!(google.policies.is_empty() && google.addresses.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_machine_s_address_is_reserved_before_it_is_made_and_released_after_it_is_deleted() {
    let sim = google().await;
    make(&sim, guest()).await;
    assert_eq!(
        addresses(&sim, "guest").await.first().map(String::as_str),
        Some(ADDRESS)
    );
    {
        let google = sim.google();
        let address = &google.addresses["test-guest"];
        assert_eq!(
            (&address["description"], &address["address"]),
            (&json!(owner(&sim)), &json!(ADDRESS))
        );
        let instance = &google.instances["test-guest"];
        let access = &instance["networkInterfaces"][0]["accessConfigs"][0];
        assert_eq!(access["natIP"], ADDRESS);
    }
    let plan = planned(&sim, Vec::new()).await;
    assert_matches!(&plan[..], [Change::Delete(_)]);
    assert_eq!(
        applied(&sim, Vec::new(), plan).await,
        Ok(vec![Outcome::Deleted])
    );
    let google = sim.google();
    assert!(google.instances.is_empty() && google.addresses.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_machine_made_again_keeps_its_address() {
    let sim = google().await;
    make(&sim, guest()).await;
    sim.google().instances.clear();
    assert_matches!(&planned(&sim, vec![guest()]).await[..], [Change::Create(_)]);
    make(&sim, guest()).await;
    assert_eq!(
        addresses(&sim, "guest").await.first().map(String::as_str),
        Some(ADDRESS)
    );
    let google = sim.google();
    assert_eq!((google.reserved, google.addresses.len()), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn a_machine_moved_to_another_zone_of_its_region_is_deleted_then_made_and_keeps_its_address()
{
    let sim = google().await;
    make(&sim, guest()).await;
    let moved = machine(
        "guest",
        r#"{ zone = "us-central1-b", machine-type = "c4a-standard-1" }"#,
        CREDENTIAL,
    );
    let plan = planned(&sim, vec![moved.clone()]).await;
    assert_matches!(&plan[..], [Change::Replace(_)]);
    let outcomes = applied(&sim, vec![moved], plan).await;
    assert_matches!(outcomes.as_deref(), Ok([Outcome::Made(_)]));
    assert_eq!(
        addresses(&sim, "guest").await.first().map(String::as_str),
        Some(ADDRESS)
    );
    let google = sim.google();
    let instance = &google.instances["test-guest"];
    assert!(
        instance["zone"]
            .as_str()
            .is_some_and(|zone| zone.ends_with("/zones/us-central1-b")),
        "{instance}"
    );
    assert_eq!((google.reserved, google.addresses.len()), (1, 1));
}

#[tokio::test(start_paused = true)]
async fn the_locket_s_network_is_made_before_its_first_machine_and_deleted_after_its_last() {
    let sim = google().await;
    make(&sim, guest()).await;
    {
        let google = sim.google();
        let network = &google.networks["test"];
        assert_eq!(
            (
                &network["description"],
                &network["autoCreateSubnetworks"],
                &network["mtu"]
            ),
            (&json!(owner(&sim)), &json!(true), &json!(1500))
        );
        let instance = &google.instances["test-guest"];
        assert_eq!(
            instance["networkInterfaces"][0]["network"],
            "global/networks/test"
        );
        assert_eq!(
            google.firewalls["test-guest"]["network"],
            "global/networks/test"
        );
    }
    let network = sent(&sim, &Method::POST, "global/networks");
    let instance = sent(&sim, &Method::POST, "zones/us-central1-a/instances");
    assert!(network < instance);
    let second = machine("cloud", FORGE, b"the credential of cloud");
    make(&sim, second.clone()).await;
    let networks = compute_writes(&sim)
        .into_iter()
        .filter(|(method, path)| method == Method::POST && path == "global/networks");
    assert_eq!(networks.count(), 1);
    let plan = planned(&sim, vec![second.clone()]).await;
    assert_matches!(&plan[..], [Change::Delete(_)]);
    assert_eq!(
        applied(&sim, vec![second], plan).await,
        Ok(vec![Outcome::Deleted])
    );
    assert!(sim.google().networks.contains_key("test"));
    let plan = planned(&sim, Vec::new()).await;
    assert_eq!(
        applied(&sim, Vec::new(), plan).await,
        Ok(vec![Outcome::Deleted])
    );
    let instance = sent(
        &sim,
        &Method::DELETE,
        "zones/us-central1-a/instances/test-cloud",
    );
    let rule = sent(&sim, &Method::DELETE, "global/firewalls/test-cloud");
    let network = sent(&sim, &Method::DELETE, "global/networks/test");
    assert!(instance < network && rule < network);
    assert!(sim.google().networks.is_empty());
}

/// Returns an image of `architecture` as Compute Engine lists it, ready, described
/// `description` and labelled `labels`.
fn image(name: &str, architecture: &str, description: &str, labels: Value) -> (String, Value) {
    let image = json!({
        "name": name,
        "status": "READY",
        "architecture": architecture,
        "description": description,
        "labels": labels,
    });
    (name.to_owned(), image)
}

/// Returns the mark of a locket the simulation's is not.
fn elsewhere(sim: &Sim) -> String {
    let other: Name = "elsewhere".parse().expect("a name");
    provider::owner(&schema::test::root(sim.seed()).child(&other).id())
}

#[tokio::test(start_paused = true)]
async fn a_new_boot_image_replaces_the_images_the_locket_keeps_of_its_architecture_once_imported() {
    let sim = google().await;
    let (label, mark) = (label(&sim), owner(&sim));
    let held = [
        image("test-old", "ARM64", "", json!({ "locket": label })),
        image("test-older", "ARM64", &mark, json!({})),
        image("test-x86", "X86_64", "", json!({ "locket": label })),
        image("elsewhere-old", "ARM64", &elsewhere(&sim), json!({})),
    ];
    sim.google().images.extend(held);
    make(&sim, guest()).await;
    let google = sim.google();
    let boot = google.instances["test-guest"]["disks"][0]["initializeParams"]["sourceImage"]
        .as_str()
        .and_then(|link| link.rsplit('/').next())
        .expect("the boot image")
        .to_owned();
    let images: Vec<&str> = google.images.keys().map(String::as_str).collect();
    assert_eq!(images, ["elsewhere-old", boot.as_str(), "test-x86"]);
    drop(google);
    let imported = sent(&sim, &Method::POST, "global/images");
    for replaced in ["test-old", "test-older"] {
        let deleted = sent(&sim, &Method::DELETE, &format!("global/images/{replaced}"));
        assert!(imported < deleted, "{replaced}");
    }
}

#[tokio::test(start_paused = true)]
async fn the_images_the_locket_keeps_are_deleted_with_its_network_after_its_last_machine() {
    let sim = google().await;
    let held = [
        image("test-x86", "X86_64", &owner(&sim), json!({})),
        image("elsewhere-old", "ARM64", &elsewhere(&sim), json!({})),
    ];
    sim.google().images.extend(held);
    make(&sim, guest()).await;
    assert_eq!(sim.google().images.len(), 3);
    let plan = planned(&sim, Vec::new()).await;
    assert_eq!(
        applied(&sim, Vec::new(), plan).await,
        Ok(vec![Outcome::Deleted])
    );
    let network = sent(&sim, &Method::DELETE, "global/networks/test");
    let image = sent(&sim, &Method::DELETE, "global/images/test-x86");
    assert!(network < image);
    let images: Vec<String> = sim.google().images.keys().cloned().collect();
    assert_eq!(images, ["elsewhere-old"]);
}

#[tokio::test(start_paused = true)]
async fn a_network_or_an_instance_of_the_locket_s_names_it_did_not_make_refuses_the_plan() {
    let sim = google().await;
    let consented = planned(&sim, vec![guest()]).await;
    let theirs = json!({ "name": "test", "description": "locket test" });
    sim.google().networks.insert("test".into(), theirs);
    let refused = plan(&sim, GOOGLE_CLOUD, &project(), vec![guest()]).await;
    assert_matches!(refused, Err(Error::Reject(_)));
    let outcomes = applied(&sim, vec![guest()], consented).await;
    assert_matches!(outcomes.as_deref(), Ok([Outcome::Failed(_)]));
    assert!(sim.google().instances.is_empty());
    sim.google().networks.clear();
    let link = format!("https://www.googleapis.com/compute/v1/projects/{PROJECT}");
    let named = json!({
        "name": "test-guest",
        "zone": format!("{link}/zones/us-central1-a"),
        "machineType": format!("{link}/zones/us-central1-a/machineTypes/c4a-standard-1"),
        "labels": { "locket": "test" },
    });
    sim.google().instances.insert("test-guest".into(), named);
    let refused = plan(&sim, GOOGLE_CLOUD, &project(), vec![guest()]).await;
    assert_matches!(refused, Err(Error::Reject(_)));
}

/// The file of the owner the GitHub tests state.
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

/// Starts the canonical locket whose release is GitHub's provider, with the organization holding
/// `alice` and `carol` as members, the repositories `site`, `notes` and `old`, and `older`
/// archived.
async fn organization() -> Sim {
    let sim = started("github").await;
    let mut github = sim.github();
    for member in ["alice", "carol"] {
        github
            .members
            .insert(member.to_owned(), "member".to_owned());
    }
    github.hold("site", false);
    github.hold("notes", false);
    github.hold("old", false);
    github.hold("older", true);
    drop(github);
    sim
}

#[tokio::test(start_paused = true)]
#[ignore = "the canonical locket states no `accounts/github/`, so the operator's kernel runs no `github`"]
async fn an_owner_is_held_to_its_file_and_what_a_stated_table_does_not_list_is_deleted() {
    let sim = organization().await;
    let owner = account(locket_test::vendors::OWNER, OWNER_FILE);
    let planned = plan(&sim, "github", &owner, ()).await.expect("a plan");
    assert_eq!(sim.github().writes(), []);
    made(apply(&sim, "github", &owner, (), planned).await);
    {
        let github = sim.github();
        assert_eq!(github.organization["blog"], "example.org");
        assert_eq!(github.members.get("carol"), None);
        assert_eq!(github.invitations["bob"], "member");
        assert_eq!(github.repositories["site"]["visibility"], "private");
        assert_eq!(github.repositories["notes"]["archived"], true);
        assert!(!github.repositories.contains_key("old"));
        assert!(!github.repositories.contains_key("older"));
    }
    assert_eq!(plan(&sim, "github", &owner, ()).await, Ok(Vec::new()));
}

#[tokio::test(start_paused = true)]
#[ignore = "the canonical locket states no `accounts/github/`, so the operator's kernel runs no `github`"]
async fn a_table_the_owner_s_file_leaves_out_is_neither_read_nor_changed() {
    let sim = organization().await;
    let owner = account(
        locket_test::vendors::OWNER,
        "[organization]\nblog = \"example.org\"\n",
    );
    let planned = plan(&sim, "github", &owner, ()).await.expect("a plan");
    assert_matches!(&planned[..], [Change::Update(_)]);
    let read = sim.github().requests.clone();
    let tables = |path: &str| path.contains("members") || path.contains("repos");
    assert!(read.iter().all(|(_, path)| !tables(path)), "{read:?}");
    made(apply(&sim, "github", &owner, (), planned).await);
    let github = sim.github();
    assert_eq!(github.members.len(), 2);
    let patch = (
        Method::PATCH,
        format!("orgs/{}", locket_test::vendors::OWNER),
    );
    assert_eq!(github.writes(), [patch]);
}

#[tokio::test(start_paused = true)]
#[ignore = "the operator's kernel runs no `hypervisor`: its `component.toml` states `runs = []`, and the canonical locket states no `accounts/hypervisor/`"]
async fn hypervisor_makes_a_guest_with_its_host_s_credential_on_its_esp_and_deletes_it_once_undeclared()
 {
    let sim = started("hypervisor").await;
    let laptop = account("laptop", "");
    let settings = r#"{ memory = "8GiB", disk = "64GiB" }"#;
    let dev = machine("dev", settings, b"the credential of dev");
    let plan_of = |stated: Vec<Machine>| plan(&sim, "hypervisor", &laptop, stated);
    let planned = plan_of(vec![dev.clone()]).await.expect("a plan");
    assert_matches!(&planned[..], [Change::Create(_)]);
    let outcomes = apply(&sim, "hypervisor", &laptop, vec![dev.clone()], planned).await;
    assert_matches!(outcomes.as_deref(), Ok([Outcome::Made(_)]));
    let directory = sim.directory().join("command/guests/dev");
    let written = std::fs::read(directory.join("disk.raw")).expect("the guest's disk");
    assert_eq!(written.len(), DISK);
    assert_eq!(
        credential(Cursor::new(esp(written))),
        b"the credential of dev"
    );
    let owned = std::fs::read_to_string(directory.join("locket.json")).expect("the guest's mark");
    let made_as: Value = serde_json::from_str(&owned).expect("JSON");
    assert_eq!(made_as["mark"], owner(&sim));
    assert!(made_as.get("credential").is_none(), "{made_as}");
    assert_eq!(plan_of(vec![dev]).await, Ok(Vec::new()));
    let planned = plan_of(Vec::new()).await.expect("a plan");
    assert_matches!(&planned[..], [Change::Delete(_)]);
    let outcomes = apply(&sim, "hypervisor", &laptop, Vec::<Machine>::new(), planned).await;
    assert_eq!(outcomes, Ok(vec![Outcome::Deleted]));
    assert!(!directory.exists(), "the guest's directory is deleted");
}
