//! Secrets: the kernel opens the secrets sealed to its host, and `secrets` writes each of its
//! settings as a file in `/run/secrets` and keeps each bucket's token file up to date.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use manifest::{Bucket, Locket};
use schema::test::{CLOUD, GUEST};
use schema::{Hostname, Name};
use tests::vendors::PROJECT;
use tests::{Builder, Sim, each_seed, locket};

/// The directory `secrets` is granted, as configured in its `component.toml`.
const RUN_SECRETS: &str = "run/secrets";

/// The module secret that `cloud` reads, a file in the part `base/host`.
const RESEND_KEY: &str = "modules/base/host/secrets/resend-key.secret";

/// Alice's secret `token`.
const ALICE_TOKEN: &str = "users/alice/secrets/token.secret";

/// How often `secrets` rewrites each token, as set by its `REFRESH`: twice per token lifetime of
/// one hour.
const REFRESH: Duration = Duration::from_secs(30 * 60);

/// The path of a bucket's token file, as `manifest` names it for the bucket `backups`.
const TOKEN: &str = "buckets/backups/token";

/// The canonical project's file, which configures where the project creates a host's buckets.
const BUCKETS: &str = "[buckets]\nlocation = \"australia-southeast1\"\n";

/// The project number of the Google stand-in's project, which IAM uses to name it.
const NUMBER: &str = "123456789";

/// Returns a builder of the canonical locket in which `cloud` reads the module secret `resend-key`, sealed
/// as `re_1`, and alice's `token`, sealed as `alice_1`.
fn secrets() -> Builder {
    Sim::builder(locket())
        .write(RESEND_KEY, "re_1")
        .write(ALICE_TOKEN, "alice_1")
        .evaluate(&CLOUD, |evaluation| {
            let (secrets, alice) = (&mut evaluation.secrets, "alice".parse().expect("a user"));
            secrets.insert("resend-key".parse().expect("a name"), None);
            secrets.insert("token".parse().expect("a name"), Some(alice));
        })
}

/// Returns the files under `host`'s `/run/secrets` once `holds` returns true for them.
async fn placed(
    sim: &Sim,
    host: &Name,
    holds: impl Fn(&BTreeMap<PathBuf, Vec<u8>>) -> bool,
) -> BTreeMap<PathBuf, Vec<u8>> {
    let host = sim.host(host);
    sim.until(async || Some(host.files(RUN_SECRETS)).filter(|files| holds(files)))
        .await
}

#[test]
fn secrets_places_each_setting_as_a_file_and_nothing_else() {
    each_seed(async || {
        let sim = secrets().start().await;
        let cloud = sim.host(&CLOUD);
        let stray = cloud.directories().root.join(RUN_SECRETS).join("stray");
        std::fs::write(&stray, "stray").expect("a stray file");
        cloud.reboot().await;
        let placed = placed(&sim, &CLOUD, |files| {
            !files.is_empty() && !files.contains_key(Path::new("stray"))
        })
        .await;
        let expected = BTreeMap::from([
            (PathBuf::from("alice/token"), b"alice_1".to_vec()),
            (PathBuf::from("resend-key"), b"re_1".to_vec()),
        ]);
        assert_eq!(placed, expected);
    });
}

#[test]
fn a_changed_secret_is_placed_on_the_next_declaration() {
    each_seed(async || {
        let sim = secrets().start().await;
        sim.write(RESEND_KEY, "re_2").await;
        sim.deploy().await;
        let placed = placed(&sim, &CLOUD, |files| {
            files.get(Path::new("resend-key")) == Some(&b"re_2".to_vec())
        })
        .await;
        let expected = BTreeMap::from([
            (PathBuf::from("alice/token"), b"alice_1".to_vec()),
            (PathBuf::from("resend-key"), b"re_2".to_vec()),
        ]);
        assert_eq!(placed, expected);
    });
}

#[test]
fn a_host_lacks_a_setting_sealed_to_another() {
    each_seed(async || {
        let sim = secrets()
            .evaluate(&GUEST, |evaluation| {
                let alice = "alice".parse().expect("a user");
                let token = "token".parse().expect("a name");
                evaluation.secrets.insert(token, Some(alice));
            })
            .start()
            .await;
        let on_cloud = placed(&sim, &CLOUD, |files| files.len() == 2).await;
        let expected = BTreeMap::from([
            (PathBuf::from("alice/token"), b"alice_1".to_vec()),
            (PathBuf::from("resend-key"), b"re_1".to_vec()),
        ]);
        assert_eq!(on_cloud, expected);
        let on_guest = placed(&sim, &GUEST, |files| !files.is_empty()).await;
        let expected = BTreeMap::from([(PathBuf::from("alice/token"), b"alice_1".to_vec())]);
        assert_eq!(on_guest, expected);
    });
}

#[test]
fn a_buckets_token_file_is_kept_fresh() {
    each_seed(async || {
        let relayed = Locket {
            relay: Some(Hostname::from_static("relay.example.org")),
            ..locket()
        };
        let backups = Bucket {
            vendor: Name::from_static("google-cloud"),
            account: PROJECT.to_owned(),
            directory: "/run/buckets/backups".to_owned(),
        };
        let sim = Sim::builder(relayed)
            .write(&format!("accounts/google-cloud/{PROJECT}.toml"), BUCKETS)
            .evaluate(&CLOUD, move |evaluation| {
                evaluation.buckets.insert("backups".to_owned(), backups);
            })
            .start()
            .await;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let pool = &format!("locket-{}", locket.id().to_z32())[..32];
        let audience = format!(
            "//iam.googleapis.com/projects/{NUMBER}/locations/global/workloadIdentityPools/{pool}/providers/locket"
        );
        let claims = |token: &[u8]| -> serde_json::Value {
            let claims = token
                .split(|&byte| byte == b'.')
                .nth(1)
                .expect("a token's claims");
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(claims).expect("base64url"))
                .expect("JSON")
        };
        let cloud = sim.host(&CLOUD);
        let held = || cloud.files(RUN_SECRETS).remove(Path::new(TOKEN));
        let first = sim.until(async || held()).await;
        tokio::time::sleep(REFRESH).await;
        let second = sim
            .until(async || held().filter(|token| *token != first))
            .await;
        let (first, second) = (claims(&first), claims(&second));
        assert_eq!(first["aud"], audience);
        assert_eq!(first["iss"], "https://relay.example.org");
        assert!(
            second["iat"].as_u64() > first["iat"].as_u64(),
            "{first} then {second}"
        );
    });
}
