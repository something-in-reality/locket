//! `secrets` on the canonical locket: `laptop`, `guest` and `cloud` run it, and each declaration
//! hands it the settings it places.

use std::collections::BTreeMap;
use std::path::Path;

use locket_test::Sim;
use schema::declaration::Setting;
use schema::test::{CLOUD, GUEST, LOCKET};

/// The component under test.
const SECRETS: &str = "secrets";

/// Returns each file below `directory`, by its path there, with its content.
fn files(directory: &Path) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut pending = vec![(String::new(), directory.to_owned())];
    while let Some((prefix, directory)) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for entry in entries {
            let entry = entry.expect("an entry");
            let name = entry.file_name().into_string().expect("a UTF-8 name");
            if entry.file_type().expect("its type").is_dir() {
                pending.push((format!("{prefix}{name}/"), entry.path()));
            } else {
                let content = std::fs::read_to_string(entry.path()).expect("the file reads");
                files.insert(format!("{prefix}{name}"), content);
            }
        }
    }
    files
}

/// Returns `value`, sealed to `cloud` as the setting `setting` of `secrets`.
fn sealed(sim: &Sim, setting: &str, value: &str) -> Setting {
    let cloud = schema::test::root(sim.seed()).child(&LOCKET).child(&CLOUD);
    let bytes = Setting::seal(&cloud, SECRETS, setting, value);
    Setting::Sealed(BTreeMap::from([(CLOUD, bytes)]))
}

/// Returns the files of `/run/secrets` on `host`.
fn placed(sim: &Sim, host: &schema::Name) -> BTreeMap<String, String> {
    files(&sim.root(host).join("run/secrets"))
}

#[tokio::test(start_paused = true)]
async fn secrets_writes_each_setting_as_a_file_at_its_path_a_sealed_one_opened_and_removes_the_file_of_a_setting_the_next_declaration_lacks()
 {
    let sim = Sim::builder(locket_test::LOCKET)
        .release(&[SECRETS])
        .start()
        .await;
    let (token, netrc) = (
        sealed(&sim, "token", "re_123"),
        sealed(&sim, "dyl/netrc", "machine a"),
    );
    sim.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut(SECRETS)
            .expect("`secrets` is placed");
        secrets.settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            ("token".to_owned(), token),
            ("dyl/netrc".to_owned(), netrc),
        ]);
    })
    .await;
    let expected = BTreeMap::from([
        ("dyl/netrc".to_owned(), "machine a".to_owned()),
        ("greeting".to_owned(), "hello".to_owned()),
        ("token".to_owned(), "re_123".to_owned()),
    ]);
    sim.until(async || (placed(&sim, &CLOUD) == expected).then_some(()))
        .await;
    sim.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut(SECRETS)
            .expect("`secrets` is placed");
        secrets.settings.remove("greeting");
        secrets.settings.remove("dyl/netrc");
    })
    .await;
    let expected = BTreeMap::from([("token".to_owned(), "re_123".to_owned())]);
    sim.until(async || (placed(&sim, &CLOUD) == expected).then_some(()))
        .await;
}

#[tokio::test(start_paused = true)]
async fn a_secret_sealed_to_one_host_of_its_component_reaches_that_host_alone() {
    let sim = Sim::builder(locket_test::LOCKET)
        .release(&[SECRETS])
        .start()
        .await;
    let token = sealed(&sim, "token", "re_123");
    sim.declare(|declaration| {
        let secrets = declaration
            .components
            .get_mut(SECRETS)
            .expect("`secrets` is placed");
        secrets.settings = BTreeMap::from([
            ("greeting".to_owned(), Setting::Value("hello".into())),
            ("token".to_owned(), token),
        ]);
    })
    .await;
    let greeting = ("greeting".to_owned(), "hello".to_owned());
    let cloud = BTreeMap::from([greeting.clone(), ("token".to_owned(), "re_123".to_owned())]);
    sim.until(async || (placed(&sim, &CLOUD) == cloud).then_some(()))
        .await;
    let guest = BTreeMap::from([greeting]);
    sim.until(async || (placed(&sim, &GUEST) == guest).then_some(()))
        .await;
}
