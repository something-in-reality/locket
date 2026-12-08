//! The providers on the test locket, each test named as the rule it states.
//!
//! One host, `operator`, runs the providers a test names and the test's own component, which
//! imports `locket:machine`, `locket:dns` and `locket:bucket` as the command does, and sends each
//! plan and apply. Each vendor is a stand-in: [`Cloudflare`] and [`Google`] answer their APIs
//! from an account in memory, and the Mac's directory of guests is a directory of the host. Each
//! component is declared with the memory and grants its `component.toml` states, and the
//! directories its settings name; the components are built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io::{Cursor, Read as _};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use expect_test::expect;
use futures::future::BoxFuture;
use http::{Method, StatusCode};
use kernel::test::Locket;
use kernel::{Message, Native};
use locket::declaration::{Declaration, Platform, Setting, World};
use locket::interface::{BUCKET, DNS, MACHINE};
use locket::provider::{Change, Kind, Machine, Outcome, Ports, Record};
use locket::{Error, Principal};
use manifest::Requirements;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::json;
use wit_parser::{Resolve, WorldItem, WorldKey};

use crate::vendors::{
    ADDRESS, Cloudflare, DISK, Google, PROJECT, SERVICE_ACCOUNT_KEY, credential, disk, esp, frame,
};

mod vendors;

/// The host the providers run on.
const OPERATOR: &str = "operator";

/// The test's own component, which sends the providers their requests.
const TEST: &str = "test";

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

/// The test's own component: it sends the providers their requests, as the command does.
struct Command;

impl Native for Command {
    fn name(&self) -> &str {
        TEST
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, locket::Result<Message>> {
        Box::pin(async { Err(Error::Reject("the test exports nothing".into())) })
    }

    fn apply(&self, _: Arc<Declaration>) {}
}

/// Returns the directory of the component `name`.
fn source(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../components")
        .join(name)
}

/// Returns the file of the built component `name`.
fn wasm(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../target/wasm32-wasip3/release")
        .join(format!("{}.wasm", name.replace('-', "_")))
}

/// Returns what the `component.toml` of the component `name` states.
fn requirements(name: &str) -> Requirements {
    let path = source(name).join(Requirements::FILE);
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("`{}` does not read: {error}", path.display()));
    text.parse::<Requirements>()
        .unwrap_or_else(|error| panic!("`{name}`: {error}"))
}

/// Awaits `future`, failing past `seconds`.
async fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(seconds), future)
        .await
        .expect("in time")
}

/// A test locket running providers, and their vendors' accounts.
struct Test {
    locket: Locket,
    cloudflare: Arc<Mutex<Cloudflare>>,
    google: Arc<Mutex<Google>>,
}

/// Returns the running test locket with the providers `names` on [`OPERATOR`], and the image
/// written in [`IMAGES`].
async fn built(names: &[&str]) -> Test {
    let cloudflare = Arc::new(Mutex::new(Cloudflare::default()));
    let google = Arc::new(Mutex::new(Google::default()));
    let world = World {
        imports: vec![MACHINE.into(), DNS.into(), BUCKET.into()],
        exports: Vec::new(),
    };
    let mut builder =
        Locket::builder()
            .seed(16)
            .host(OPERATOR)
            .native(&[OPERATOR], world, |_: &str| Command);
    for host in requirements(CLOUDFLARE).grants.http {
        let account = cloudflare.clone();
        builder = builder.vendor(&host, move |request| {
            let answer = account
                .lock()
                .expect("the account is whole")
                .answer(&request);
            async move { answer }
        });
    }
    for host in requirements(GOOGLE_CLOUD).grants.http {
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
    for &name in names {
        let settings: BTreeMap<String, String> = match name {
            CLOUDFLARE => vec![("token", "cloudflare-token".to_owned())],
            GOOGLE_CLOUD => vec![
                ("project", PROJECT.to_owned()),
                ("service-account", key.to_string()),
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
        let requirements = requirements(name);
        let grants = requirements
            .grants(&name.parse().expect("a name"), &settings)
            .unwrap_or_else(|error| panic!("`{name}`: {error}"));
        builder = builder
            .component(name, wasm(name), &[OPERATOR])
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
    within(120, locket.running()).await;
    let images = locket
        .directories(OPERATOR)
        .root
        .join(IMAGES.trim_start_matches('/'));
    std::fs::create_dir_all(&images).expect("the directory of images");
    std::fs::write(images.join(IMAGE), frame(&disk())).expect("the image");
    Test {
        locket,
        cloudflare,
        google,
    }
}

impl Test {
    /// Sends `function` of `interface` of `component` its parameters `params`, and returns its
    /// answer.
    async fn ask<P: Serialize, R: DeserializeOwned>(
        &self,
        component: &str,
        interface: &str,
        function: &str,
        params: &P,
    ) -> Result<R, Error> {
        let target = self
            .locket
            .host(OPERATOR)
            .export(TEST, component, interface, None);
        let target = target.expect("the declaration states the provider");
        let response = within(600, target.call(function, Message::of(params))).await;
        let response =
            response.unwrap_or_else(|error| panic!("`{component}` does not answer: {error}"));
        locket::decode::<Result<R, Error>>(&response.bytes).expect("the answer decodes")
    }

    /// Returns `component`'s plan of `stated`, of `interface`.
    async fn plan<R: Serialize + DeserializeOwned>(
        &self,
        component: &str,
        interface: &str,
        stated: &[R],
    ) -> Result<Vec<Change<R>>, Error> {
        self.ask(component, interface, "plan", &(stated,)).await
    }

    /// Returns the outcomes of `component`'s apply of `changes`, of `interface`.
    async fn apply<R: Serialize + DeserializeOwned>(
        &self,
        component: &str,
        interface: &str,
        changes: &[Change<R>],
    ) -> Result<Vec<Outcome<R>>, Error> {
        self.ask(component, interface, "apply", &(changes,)).await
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
        platform: Platform::Aarch64Linux,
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
        .plan(CLOUDFLARE, DNS, &records())
        .await
        .expect("a plan");
    assert_eq!(
        plan,
        records()
            .into_iter()
            .map(Change::Create)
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
        .plan(CLOUDFLARE, DNS, &records())
        .await
        .expect("a plan");
    let outcomes = test.apply(CLOUDFLARE, DNS, &plan).await.expect("an apply");
    assert_eq!(
        outcomes,
        records().into_iter().map(Outcome::Made).collect::<Vec<_>>()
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
    assert_eq!(test.plan(CLOUDFLARE, DNS, &records()).await, Ok(Vec::new()));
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
    let refused = test.plan(CLOUDFLARE, DNS, &records()).await;
    assert!(matches!(refused, Err(Error::Reject(_))), "{refused:?}");
    let mail = [record("mail.example.org", Kind::A, "192.0.2.2")];
    let plan = test.plan(CLOUDFLARE, DNS, &mail).await;
    assert_eq!(plan, Ok(vec![Change::Create(mail[0].clone())]));
    let other = record("other.example.org", Kind::A, "198.51.100.8");
    let forged = [
        Change::Update {
            from: other.clone(),
            to: record("other.example.org", Kind::A, "192.0.2.9"),
        },
        Change::Delete(other),
        Change::Delete(record("www.example.org", Kind::A, "198.51.100.7")),
    ];
    let outcomes = test
        .apply(CLOUDFLARE, DNS, &forged)
        .await
        .expect("an apply");
    assert!(matches!(outcomes[0], Outcome::Failed(_)), "{outcomes:?}");
    assert_eq!(test.cloudflare().writes(), []);
    assert_eq!(test.cloudflare().records, held);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_thing_marked_and_no_longer_declared_is_planned_as_a_deletion() {
    let test = built(&[CLOUDFLARE]).await;
    let plan = test
        .plan(CLOUDFLARE, DNS, &records())
        .await
        .expect("a plan");
    test.apply(CLOUDFLARE, DNS, &plan).await.expect("an apply");
    let kept = &records()[..1];
    let plan = test.plan(CLOUDFLARE, DNS, kept).await.expect("a plan");
    let deleted: Vec<Change<Record>> = records()[1..].iter().cloned().map(Change::Delete).collect();
    assert_eq!(plan, deleted);
    assert_eq!(
        test.apply(CLOUDFLARE, DNS, &plan).await,
        Ok(vec![Outcome::Deleted, Outcome::Deleted])
    );
    assert_eq!(test.cloudflare().records.len(), 1);
    assert_eq!(test.plan(CLOUDFLARE, DNS, kept).await, Ok(Vec::new()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_vendor_s_rate_limit_is_retry_and_a_refused_request_is_reject_with_the_vendor_s_reason() {
    let test = built(&[CLOUDFLARE]).await;
    let limited = json!({ "success": false, "errors": [{ "code": 971, "message": "Please wait and consider throttling your request speed" }] });
    test.cloudflare().answer = Some((StatusCode::TOO_MANY_REQUESTS, limited));
    let retried = test.plan(CLOUDFLARE, DNS, &records()).await;
    assert!(matches!(retried, Err(Error::Retry(_))), "{retried:?}");
    let refused = json!({ "success": false, "errors": [{ "code": 9109, "message": "Invalid access token" }] });
    test.cloudflare().answer = Some((StatusCode::FORBIDDEN, refused));
    let rejected = test.plan(CLOUDFLARE, DNS, &records()).await;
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
        .plan(GOOGLE_CLOUD, MACHINE, std::slice::from_ref(&forge))
        .await;
    assert_eq!(plan, Ok(vec![Change::Create(forge.clone())]));
    let outcomes = test
        .apply(GOOGLE_CLOUD, MACHINE, &[Change::Create(forge.clone())])
        .await;
    let Ok([Outcome::Made(made)]) = outcomes.as_deref() else {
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
        test.plan(GOOGLE_CLOUD, MACHINE, std::slice::from_ref(&forge))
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
        .plan(HYPERVISOR, MACHINE, std::slice::from_ref(&dev))
        .await;
    assert_eq!(plan, Ok(vec![Change::Create(dev.clone())]));
    let outcomes = test
        .apply(HYPERVISOR, MACHINE, &[Change::Create(dev.clone())])
        .await;
    let made = Machine {
        credential: Vec::new(),
        ..dev.clone()
    };
    assert_eq!(outcomes, Ok(vec![Outcome::Made(made.clone())]));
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
        test.plan(HYPERVISOR, MACHINE, std::slice::from_ref(&dev))
            .await,
        Ok(Vec::new())
    );
    let plan = test.plan::<Machine>(HYPERVISOR, MACHINE, &[]).await;
    assert_eq!(plan, Ok(vec![Change::Delete(made.clone())]));
    let outcomes = test
        .apply(HYPERVISOR, MACHINE, &[Change::Delete(made)])
        .await;
    assert_eq!(outcomes, Ok(vec![Outcome::Deleted]));
    assert!(!guest.exists(), "the guest's directory is deleted");
}

/// Returns whether `interface` is of `wasi:cli`, `wasi:clocks` or `wasi:random`, at any version:
/// the kernel serves them to every component with no grant, and Rust's std imports them.
fn served(interface: &str) -> bool {
    ["wasi:cli/", "wasi:clocks/", "wasi:random/"]
        .iter()
        .any(|package| interface.starts_with(package))
}

/// Returns the interfaces `world.wit` of the component `name` imports and exports, but those
/// [`served`] names.
fn stated(name: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut resolve = Resolve::default();
    let (package, _) = resolve.push_dir(source(name)).expect("the world resolves");
    let world = resolve
        .select_world(&[package], None)
        .expect("the package states one world");
    let world = &resolve.worlds[world];
    let interface = |(key, item): (&WorldKey, &WorldItem)| {
        matches!(item, WorldItem::Interface { .. }).then(|| resolve.name_world_key(key))
    };
    let unserved = |interface: &String| !served(interface);
    let imports = world
        .imports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    let exports = world
        .exports
        .iter()
        .filter_map(interface)
        .filter(unserved)
        .collect();
    (imports, exports)
}

#[tokio::test(flavor = "multi_thread")]
async fn each_built_component_imports_and_exports_exactly_what_its_world_wit_states() {
    let names = [CLOUDFLARE, GOOGLE_CLOUD, HYPERVISOR];
    let mut builder = Locket::builder().host(OPERATOR);
    for name in names {
        builder = builder.component(name, wasm(name), &[]);
    }
    let locket = builder.build().await;
    let unserved = |interfaces: &[String]| -> BTreeSet<String> {
        interfaces
            .iter()
            .filter(|interface| !served(interface))
            .cloned()
            .collect()
    };
    for name in names {
        let built = &locket.declaration().components[name].world;
        let built = (unserved(&built.imports), unserved(&built.exports));
        assert_eq!(
            built,
            stated(name),
            "`{name}`: the built component, then its world.wit"
        );
    }
}
