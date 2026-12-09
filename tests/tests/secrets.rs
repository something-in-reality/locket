//! `secrets` on the test locket, each test named as the rule it states.
//!
//! `edge` and `west` run `secrets`, and `edge` the test's own component. `store` is the store
//! host, and `log` and `blob` run on all three. The test publishes each declaration on
//! `locket:declaration@1`, as the command does. `secrets` is declared with the memory, grants and
//! topics its `component.toml` states; it is built first, by `nix/gate`, and read from
//! `target/wasm32-wasip3/release`.

mod common;

use std::collections::BTreeMap;
use std::path::PathBuf;

use identity::{Locket as Level, Seed};
use kernel::test::Locket;
use schema::declaration::{Setting, Signed, Use, World};
use schema::{Event as _, Name};

use common::{Natives, Probe, TEST, granted, name, once, place, requirements, source, within};

/// A host that runs `secrets`.
const EDGE: &str = "edge";

/// The other host that runs `secrets`.
const WEST: &str = "west";

/// The store host.
const STORE: &str = "store";

/// The hosts.
const HOSTS: [&str; 3] = [EDGE, WEST, STORE];

/// A test locket running `secrets`.
type Test = common::Test;

/// Returns the running locket.
async fn built() -> Test {
    let directory = tempfile::tempdir().expect("a temporary directory");
    let natives = Natives::default();
    let topics = granted(&[(Signed::TOPIC, &[Use::Produce])]);
    let builder = Locket::builder()
        .seed(12)
        .host(EDGE)
        .host(WEST)
        .host(STORE)
        .stores(&[STORE]);
    let builder = natives
        .add(builder, &HOSTS, directory.path())
        .native(&[EDGE], World::default(), |_, _| Probe)
        .edit(TEST, move |test| test.grants.topics = topics);
    let builder = place(builder, "secrets", &source("secrets"), &[EDGE, WEST], &[]);
    let locket = builder.build().await;
    let test = Test::new(locket, &natives, directory, ());
    test.publish(&test.signed()).await;
    within(60, test.locket.running()).await;
    test
}

impl Test {
    /// Returns the seed of the host `host`, which the test locket's root derives.
    fn host(&self, host: &str) -> Seed<identity::Host> {
        let locket: Seed<Level> = self.locket.root().child(&kernel::test::NAME);
        locket.child(&name(host))
    }

    /// Returns the directory of `host` that `secrets` is granted.
    fn secrets(&self, host: &str) -> PathBuf {
        let granted = requirements(&source("secrets")).grants.filesystem;
        let (path, _) = granted
            .first_key_value()
            .expect("`secrets` is granted a directory");
        self.locket
            .directories(host)
            .root
            .join(path.trim_start_matches('/'))
    }

    /// Returns each file of the directory `secrets` is granted on `host`, in it or below it, by
    /// its path there, and its content: none before the directory is made.
    async fn placed(&self, host: &str) -> BTreeMap<String, String> {
        let mut placed = BTreeMap::new();
        let mut pending = vec![(String::new(), self.secrets(host))];
        while let Some((prefix, directory)) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries {
                let entry = entry.expect("an entry");
                let name = entry.file_name().into_string().expect("a UTF-8 name");
                let path = format!("{prefix}{name}");
                if entry.file_type().expect("its type").is_dir() {
                    pending.push((format!("{path}/"), entry.path()));
                } else {
                    let content = std::fs::read_to_string(entry.path()).expect("the file reads");
                    placed.insert(path, content);
                }
            }
        }
        placed
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn secrets_writes_each_setting_as_a_file_at_its_path_a_sealed_one_opened_and_removes_the_file_of_a_setting_the_next_declaration_lacks()
 {
    let mut test = built().await;
    let sealed = Setting::seal(&test.host(EDGE), "secrets", "token", "re_123");
    let netrc = Setting::seal(&test.host(EDGE), "secrets", "dyl/netrc", "machine a");
    test.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut("secrets")
            .expect("`secrets` is placed");
        secrets.settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            (
                "token".to_owned(),
                Setting::Sealed(BTreeMap::from([(Name::from_static(EDGE), sealed)])),
            ),
            (
                "dyl/netrc".to_owned(),
                Setting::Sealed(BTreeMap::from([(Name::from_static(EDGE), netrc)])),
            ),
        ]);
    });
    test.publish(&test.signed()).await;
    let expected = BTreeMap::from([
        ("dyl/netrc".to_owned(), "machine a".to_owned()),
        ("greeting".to_owned(), "hello".to_owned()),
        ("token".to_owned(), "re_123".to_owned()),
    ]);
    once(|| test.placed(EDGE), |placed| *placed == expected).await;
    test.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut("secrets")
            .expect("`secrets` is placed");
        secrets.settings.remove("greeting");
        secrets.settings.remove("dyl/netrc");
    });
    test.publish(&test.signed()).await;
    let expected = BTreeMap::from([("token".to_owned(), "re_123".to_owned())]);
    once(|| test.placed(EDGE), |placed| *placed == expected).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_secret_sealed_to_one_host_of_its_component_reaches_that_host_alone() {
    let mut test = built().await;
    let sealed = Setting::seal(&test.host(EDGE), "secrets", "token", "re_123");
    test.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut("secrets")
            .expect("`secrets` is placed");
        secrets.settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            (
                "token".to_owned(),
                Setting::Sealed(BTreeMap::from([(Name::from_static(EDGE), sealed)])),
            ),
        ]);
    });
    test.publish(&test.signed()).await;
    let greeting = ("greeting".to_owned(), "hello".to_owned());
    let edge = BTreeMap::from([greeting.clone(), ("token".to_owned(), "re_123".to_owned())]);
    once(|| test.placed(EDGE), |placed| *placed == edge).await;
    let west = BTreeMap::from([greeting]);
    once(|| test.placed(WEST), |placed| *placed == west).await;
}
