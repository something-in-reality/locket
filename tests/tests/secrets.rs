//! Secrets: the kernel opens what is sealed to its host, and `secrets` places each of its
//! settings as a file in `/run/secrets`, keeping each bucket's token file fresh.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use locket_test::{LOCKET, Sim, Verb};
use schema::Name;
use schema::declaration::Setting;
use schema::test::{CLOUD, GUEST};

/// The component that places the secrets.
const SECRETS: Name = Name::from_static("secrets");

/// The directory `secrets` is granted, as its `component.toml` states.
const RUN_SECRETS: &str = "run/secrets";

/// The module's secret `cloud` reads, a file of the part `base/host`.
const RESEND_KEY: &str = "modules/base/host/secrets/resend-key.secret";

/// How often `secrets` writes each token again, as its `REFRESH` states: twice in its hour.
const REFRESH: Duration = Duration::from_secs(30 * 60);

/// The file of a bucket's token, as `manifest` names it for the bucket `backups`.
const TOKEN: &str = "buckets/backups/token";

/// The audience of a bucket's token, as a vendor's workload identity pool names itself.
const AUDIENCE: &str = "https://iam.googleapis.com/projects/1/pool";

/// Starts [`LOCKET`], whose `cloud` reads the module's secret `resend-key`, sealed as
/// `re_1`, and alice's `token`, sealed as `alice_1`.
async fn secrets() -> Sim {
    secrets_of(LOCKET).await
}

/// Starts the locket `locket` states, its `cloud` reading the secrets [`secrets`] states.
async fn secrets_of(locket: &str) -> Sim {
    Sim::builder(locket)
        .write(RESEND_KEY, "re_1")
        .write("users/alice/secrets/token.secret", "alice_1")
        .evaluate(&CLOUD, |evaluation| {
            let (secrets, alice) = (&mut evaluation.secrets, "alice".parse().expect("a user"));
            secrets.insert("resend-key".parse().expect("a name"), None);
            secrets.insert("token".parse().expect("a name"), Some(alice));
        })
        .start()
        .await
}

#[tokio::test(start_paused = true)]
async fn secrets_places_each_setting_as_a_file_and_nothing_else() {
    let sim = secrets().await;
    let stray = sim.root(&CLOUD).join(RUN_SECRETS).join("stray");
    std::fs::write(&stray, "stray").expect("a stray file");
    sim.reboot(&CLOUD).await;
    let placed = async || {
        let files = sim.files(&CLOUD, RUN_SECRETS);
        (!files.is_empty() && !files.contains_key(Path::new("stray"))).then_some(files)
    };
    let placed = sim.until(placed).await;
    let expected = BTreeMap::from([
        (PathBuf::from("alice/token"), b"alice_1".to_vec()),
        (PathBuf::from("resend-key"), b"re_1".to_vec()),
    ]);
    assert_eq!(placed, expected);
}

#[tokio::test(start_paused = true)]
async fn a_changed_secret_is_placed_on_the_next_declaration() {
    let sim = secrets().await;
    sim.write(RESEND_KEY, "re_2").await;
    sim.run(Verb::Deploy {
        locket: None,
        yes: true,
    })
    .await;
    let placed = async || {
        let files = sim.files(&CLOUD, RUN_SECRETS);
        (files.get(Path::new("resend-key")) == Some(&b"re_2".to_vec())).then_some(files)
    };
    let expected = BTreeMap::from([
        (PathBuf::from("alice/token"), b"alice_1".to_vec()),
        (PathBuf::from("resend-key"), b"re_2".to_vec()),
    ]);
    assert_eq!(sim.until(placed).await, expected);
}

#[tokio::test(start_paused = true)]
async fn a_host_lacks_a_setting_sealed_to_another() {
    let sim = secrets().await;
    let cloud = schema::test::root(sim.seed())
        .child(&schema::test::LOCKET)
        .child(&CLOUD);
    let sealed = Setting::seal(&cloud, SECRETS.as_str(), "sealed", "for cloud");
    sim.declare(|declaration| {
        let settings = &mut declaration
            .components
            .get_mut(&SECRETS)
            .expect("secrets")
            .settings;
        settings.insert(
            "sealed".into(),
            Setting::Sealed(BTreeMap::from([(CLOUD, sealed)])),
        );
        settings.insert("value".into(), Setting::Value("for both".into()));
    })
    .await;
    let opened = async || sim.files(&CLOUD, RUN_SECRETS).remove(Path::new("sealed"));
    assert_eq!(sim.until(opened).await, b"for cloud");
    let placed = async || Some(sim.files(&GUEST, RUN_SECRETS)).filter(|files| !files.is_empty());
    let expected = BTreeMap::from([(PathBuf::from("value"), b"for both".to_vec())]);
    assert_eq!(sim.until(placed).await, expected);
}

#[tokio::test(start_paused = true)]
async fn a_buckets_token_file_is_kept_fresh() {
    let relayed = LOCKET.replacen("[locket]\n", "[locket]\nrelay = \"relay.example.org\"\n", 1);
    let sim = secrets_of(&relayed).await;
    sim.declare(|declaration| {
        let secrets = declaration.components.get_mut(&SECRETS).expect("secrets");
        let tokens = Setting::Value(format!("{TOKEN} {AUDIENCE}"));
        secrets.settings.insert("tokens".into(), tokens);
        secrets.grants.audiences.push(AUDIENCE.into());
    })
    .await;
    let claims = |token: &[u8]| -> serde_json::Value {
        let claims = token
            .split(|&byte| byte == b'.')
            .nth(1)
            .expect("a token's claims");
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).expect("base64url")).expect("JSON")
    };
    let held = || sim.files(&CLOUD, RUN_SECRETS).remove(Path::new(TOKEN));
    let first = sim.until(async || held()).await;
    tokio::time::sleep(REFRESH).await;
    let second = sim
        .until(async || held().filter(|token| *token != first))
        .await;
    let (first, second) = (claims(&first), claims(&second));
    assert_eq!(first["aud"], AUDIENCE);
    assert_eq!(first["iss"], "https://relay.example.org");
    assert!(
        second["iat"].as_u64() > first["iat"].as_u64(),
        "{first} then {second}"
    );
}
