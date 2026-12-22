//! Secrets: the kernel opens the items sealed to a component on its host, and the component
//! that places a host's sealed files writes each of them in `/run/secrets`.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use identity::Claims;
use manifest::{Bucket, Evaluation, Locket, Sealed};
use schema::declaration::{Item, Writer};
use schema::kernel::State;
use schema::test::{CLOUD, GUEST, LOCKET};
use schema::thing::{Key, Stage, Thing};
use schema::{Hostname, Name};
use serde_json::{Value, json};
use tests::guests::probe::Open;
use tests::vendors::PROJECT;
use tests::{Builder, Exit, KeyAction, PLAIN, Sim, Verb, app, each_seed, locket};

/// The component that places a NixOS host's sealed files.
const NIXOS: Name = Name::from_static("nixos");

/// The directory of a host's sealed files, below its root.
const RUN_SECRETS: &str = "run/secrets";

/// The module secret that `cloud` reads, a file in the part `base/host`.
const RESEND_KEY: &str = "modules/base/host/secrets/resend-key.secret";

/// Alice's secret `token`.
const ALICE_TOKEN: &str = "users/alice/secrets/token.secret";

/// Returns a builder of the canonical locket in which `cloud` reads the module secret `resend-key`,
/// sealed as `re_1`, and alice's `token`, sealed as `alice_1`.
fn secrets() -> Builder {
    Sim::builder(locket())
        .write(RESEND_KEY, "re_1")
        .write(ALICE_TOKEN, "alice_1")
        .evaluate(&CLOUD, |evaluation| {
            let resend_key = Sealed {
                owner: None,
                path: "resend-key".to_owned(),
            };
            let alice = Sealed {
                owner: Some("alice".parse().expect("a user")),
                path: "alice/token".to_owned(),
            };
            let secrets = &mut evaluation.secrets;
            secrets.insert("resend-key".parse().expect("a name"), resend_key);
            secrets.insert("token".parse().expect("a name"), alice);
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
fn nixos_places_each_sealed_file_and_nothing_else() {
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

// The release's `nixos` no longer compiles, so the deploy converges only if no host replaces it.
#[test]
fn a_hosts_changed_sealed_file_is_placed_without_replacing_nixos_on_any_host() {
    each_seed(async || {
        let sim = secrets().start().await;
        sim.break_release(NIXOS.as_str());
        sim.write(RESEND_KEY, "re_2").await;
        sim.deploy().await;
        for host in [CLOUD, GUEST] {
            let status = sim.status(&host).await.expect("the host's status");
            assert_eq!(status.components[&NIXOS], State::Running, "{host}");
        }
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
fn a_file_sealed_in_a_subdirectory_is_written_in_the_lockets_directory() {
    each_seed(async || {
        let sim = secrets().start().await;
        sim.seal_in("modules/base", RESEND_KEY, "re_2").await;
        sim.deploy().await;
        placed(&sim, &CLOUD, |files| {
            files.get(Path::new("resend-key")) == Some(&b"re_2".to_vec())
        })
        .await;
    });
}

#[test]
fn a_host_places_only_the_files_sealed_to_it() {
    each_seed(async || {
        let sim = secrets()
            .evaluate(&GUEST, |evaluation| {
                let alice = Sealed {
                    owner: Some("alice".parse().expect("a user")),
                    path: "alice/token".to_owned(),
                };
                let token = "token".parse().expect("a name");
                evaluation.secrets.insert(token, alice);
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

// `cloud` is named alone, so the command finds its locket in the files; `guest` is named with its
// locket, which the command takes as given.
#[test]
fn a_derived_secret_is_placed_on_its_host_as_locket_key_secret_prints_it() {
    each_seed(async || {
        let derived = |evaluation: &mut Evaluation| {
            let password = Sealed {
                owner: None,
                path: "rustic-password".to_owned(),
            };
            let name = "rustic-password".parse().expect("a name");
            evaluation.derived.insert(name, password);
        };
        let sim = Sim::builder(locket())
            .evaluate(&CLOUD, derived)
            .evaluate(&GUEST, derived)
            .start()
            .await;
        let mut secrets = Vec::new();
        for host in [CLOUD, GUEST] {
            let password = Path::new("rustic-password");
            let mut placed = placed(&sim, &host, |files| files.contains_key(password)).await;
            let secret = Verb::Key {
                action: KeyAction::Secret {
                    host: host.clone(),
                    name: "rustic-password".parse().expect("a name"),
                },
            };
            let shown = sim.run(secret).await;
            assert_matches!(shown.exit, Ok(Exit::Converged));
            let printed = shown.text.strip_suffix('\n').expect("a line");
            let placed = placed.remove(password).expect("the derived secret");
            assert_eq!(placed, printed.as_bytes(), "{host}");
            secrets.push(placed);
        }
        assert_ne!(secrets[0], secrets[1]);
    });
}

/// The bucket `backups` in the Google Cloud project.
fn backups() -> Bucket {
    Bucket {
        vendor: Name::from_static("google-cloud"),
        account: PROJECT.to_owned(),
    }
}

/// Returns the canonical locket with a relay, which issues the tokens of a bucket's writer.
fn relayed() -> Locket {
    Locket {
        relay: Some(Hostname::from_static("relay.example.org")),
        ..locket()
    }
}

/// Starts the locket [`relayed`], whose hosts `cloud` and `guest` both write [`backups`].
async fn two_writers() -> Sim {
    let mut builder = Sim::builder(relayed());
    for host in [CLOUD, GUEST] {
        builder = builder.evaluate(&host, |evaluation| {
            evaluation.buckets.insert("backups".to_owned(), backups());
        });
    }
    builder.start().await
}

#[test]
fn a_bucket_admits_its_own_writer_alone_for_the_audience_that_its_event_gives() {
    each_seed(async || {
        let sim = two_writers().await;
        let declaration = sim.declaration();
        let locket = schema::test::root(sim.seed()).child(&LOCKET);
        // The writer of the bucket of a host, its key, and the audience that the bucket's event gives.
        let access = async |host: Name| {
            let bucket = &declaration.hosts[&host].buckets["backups"];
            let name = format!("bucket {}", bucket.name);
            let made = async || {
                let mut things = sim.table::<Thing>().await.into_iter();
                things.find_map(|(key, thing)| {
                    let made = key.thing.is_some_and(|at| at.name == name);
                    thing.outputs.get("audience").filter(|_| made).cloned()
                })
            };
            let audience = sim.until(made).await;
            let key = locket.child(&host).component(&NIXOS).p256_key();
            (bucket.writer.clone(), key, audience)
        };
        let (ours, our_key, our_audience) = access(CLOUD).await;
        let (theirs, their_key, their_audience) = access(GUEST).await;
        let now = sim.now();
        let claims = |writer: &Writer, audience: &str| {
            let (issuer, subject) = (writer.issuer.clone(), writer.subject.clone());
            Claims::new(issuer, subject, audience.to_owned(), now.as_secs())
        };
        let google = sim.google();
        for (writer, key, audience) in [
            (&ours, &our_key, &our_audience),
            (&theirs, &their_key, &their_audience),
        ] {
            let own = identity::token(key, &claims(writer, audience));
            let admitted = google.admits(audience, &own, now);
            assert_eq!(admitted.as_ref(), Some(&writer.subject));
        }
        for audience in [&their_audience, &our_audience] {
            let forged = identity::token(&our_key, &claims(&theirs, audience));
            assert_eq!(google.admits(audience, &forged, now), None, "{audience}");
        }
    });
}

// The project has the bucket before a file names it: with objects, with what a person set on it, and with
// the locket's pool, whose one provider `locket` admits another component as the bucket's writer. At last no
// file names the bucket, which still has objects.
#[test]
fn a_bucket_that_exists_keeps_its_objects_retention_soft_delete_versions_and_a_strangers_member() {
    each_seed(async || {
        let sim = Sim::builder(relayed()).start().await;
        let locket = schema::test::root(sim.seed()).child(&LOCKET);
        let id = locket.id().to_z32();
        let pool = format!("locket-{id}")[..32].to_owned();
        let bucket = format!("{PROJECT}-{LOCKET}-{CLOUD}-backups");
        let writers = locket.child(&CLOUD);
        let old_key = writers.component(&Name::from_static("secrets")).p256_key();
        let new_key = writers.component(&NIXOS).p256_key();
        let (old, new) = ("component:secrets@cloud", "component:nixos@cloud");
        let issuer = "https://relay.example.org";
        let pooled = {
            let mut google = sim.google();
            let number = google.number.clone();
            let pooled = format!(
                "iam.googleapis.com/projects/{number}/locations/global/workloadIdentityPools/{pool}"
            );
            let owned = json!({ "description": format!("locket {id}"), "state": "ACTIVE" });
            google.pools.insert(pool.clone(), owned);
            let key: Value = serde_json::from_str(&identity::jwk(&old_key)).expect("a JWK");
            let provider = json!({
                "name": format!("projects/{number}/locations/global/workloadIdentityPools/{pool}/providers/locket"),
                "state": "ACTIVE",
                "oidc": { "issuerUri": issuer, "jwksJson": json!({ "keys": [key] }).to_string() },
                "attributeMapping": { "google.subject": "assertion.sub" },
            });
            (google.providers).insert((pool.clone(), "locket".to_owned()), provider);
            let configured = json!({
                "name": bucket,
                "location": "AUSTRALIA-SOUTHEAST1",
                "storageClass": "STANDARD",
                "labels": { "locket": id },
                "retentionPolicy": { "retentionPeriod": "2592000", "isLocked": false },
                "softDeletePolicy": { "retentionDurationSeconds": "604800" },
                "versioning": { "enabled": true },
            });
            google.buckets.insert(bucket.clone(), configured);
            let writer = format!("principal://{pooled}/subject/{old}");
            let policy = json!({
                "etag": "CAI=",
                "bindings": [{
                    "role": "roles/storage.objectAdmin",
                    "members": [writer, "user:alice@example.org"],
                }],
            });
            google.iam.insert(bucket.clone(), policy);
            let snapshot = (bucket.clone(), "snapshots/1".to_owned());
            google.objects.insert(snapshot, b"a snapshot".to_vec());
            pooled
        };
        // The bucket, its objects, and the provider that it had.
        let kept = || {
            let google = sim.google();
            let objects = google.objects.iter().filter(|((of, _), _)| *of == bucket);
            let objects: Vec<(String, Vec<u8>)> = objects
                .map(|((_, name), bytes)| (name.clone(), bytes.clone()))
                .collect();
            let provider = (pool.clone(), "locket".to_owned());
            (
                google.buckets.get(&bucket).cloned(),
                objects,
                google.providers.get(&provider).cloned(),
            )
        };
        // Each member of the bucket's policy.
        let members = || -> Vec<String> {
            let google = sim.google();
            let bindings = google.iam[&bucket]["bindings"].as_array().cloned();
            let bindings = bindings.unwrap_or_default().into_iter();
            let members = bindings
                .flat_map(|binding| binding["members"].as_array().cloned().unwrap_or_default());
            members
                .filter_map(|member| member.as_str().map(str::to_owned))
                .collect()
        };
        let before = kept();
        // The locket's writer alone, of its pool, beside the stranger.
        let granted = [
            "user:alice@example.org".to_owned(),
            format!("principal://{pooled}/subject/{new}"),
        ];
        // The newest event of the bucket.
        let thing = async || {
            let mut things = sim.table::<Thing>().await.into_iter();
            let named = |key: &Key| {
                let at = key.thing.as_ref();
                at.is_some_and(|at| at.name == format!("bucket {bucket}"))
            };
            things.find_map(|(key, thing)| named(&key).then_some(thing))
        };
        sim.evaluate(&CLOUD, |evaluation| {
            evaluation.buckets.insert("backups".to_owned(), backups());
        });
        sim.deploy().await;
        let made = sim
            .until(async || {
                thing().await.filter(|thing| {
                    thing.stage == Stage::Settled && thing.outputs.contains_key("audience")
                })
            })
            .await;
        assert_eq!(made.outputs["url"], format!("gs://{bucket}"));
        assert_eq!(kept(), before);
        assert_eq!(members(), granted);
        let now = sim.now();
        let audience = &made.outputs["audience"];
        let claims = Claims::new(
            issuer.to_owned(),
            new.to_owned(),
            audience.clone(),
            now.as_secs(),
        );
        let token = identity::token(&new_key, &claims);
        let admitted = sim.google().admits(audience, &token, now);
        assert_eq!(admitted.as_deref(), Some(new));
        sim.evaluate(&CLOUD, |evaluation| {
            evaluation.buckets.remove("backups");
        });
        let shown = sim.run(Verb::Deploy { yes: true }).await;
        assert_matches!(shown.exit, Ok(Exit::Failed));
        let refused = thing().await.expect("the bucket's event");
        let Stage::Refused(_, why) = refused.stage else {
            panic!("{refused:?}");
        };
        assert!(why.starts_with("the bucket still has objects: "), "{why}");
        assert_eq!(kept(), before);
        assert_eq!(members(), granted);
    });
}

// Google keeps a deleted provider for 30 days and creates no other of its id meanwhile.
#[test]
fn a_writer_removed_and_added_again_has_its_deleted_provider_undeleted() {
    each_seed(async || {
        let sim = two_writers().await;
        // The state of each provider of the pool, by its id.
        let states = || -> BTreeMap<String, String> {
            let google = sim.google();
            let providers = google.providers.iter();
            let states = providers.map(|((_, id), provider)| {
                let state = provider["state"].as_str().unwrap_or_default().to_owned();
                (id.clone(), state)
            });
            states.collect()
        };
        let first = sim
            .until(async || Some(states()).filter(|states| states.len() == 2))
            .await;
        assert!(first.values().all(|state| state == "ACTIVE"), "{first:?}");
        sim.evaluate(&GUEST, |evaluation| {
            evaluation.buckets.remove("backups");
        });
        sim.deploy().await;
        let removed = states();
        let deleted = removed.values().filter(|state| *state == "DELETED").count();
        assert_eq!(deleted, 1, "{removed:?}");
        sim.evaluate(&GUEST, |evaluation| {
            evaluation.buckets.insert("backups".to_owned(), backups());
        });
        sim.deploy().await;
        assert_eq!(states(), first);
    });
}

// Google keeps a deleted pool for 30 days and creates no other of its id meanwhile.
#[test]
fn a_locket_whose_buckets_are_removed_and_added_again_has_its_deleted_pool_undeleted() {
    each_seed(async || {
        let sim = two_writers().await;
        // The state of the pool, and of each of its providers by id.
        let states = || -> (Vec<String>, BTreeMap<String, String>) {
            let google = sim.google();
            let state =
                |resource: &Value| resource["state"].as_str().unwrap_or_default().to_owned();
            let pools = google.pools.values().map(state).collect();
            let providers = google.providers.iter();
            let providers = providers.map(|((_, id), provider)| (id.clone(), state(provider)));
            (pools, providers.collect())
        };
        let first = sim
            .until(async || Some(states()).filter(|(_, providers)| providers.len() == 2))
            .await;
        assert_eq!(first.0, ["ACTIVE"]);
        for host in [CLOUD, GUEST] {
            sim.evaluate(&host, |evaluation| {
                evaluation.buckets.remove("backups");
            });
        }
        sim.deploy().await;
        assert_eq!(states().0, ["DELETED"]);
        for host in [CLOUD, GUEST] {
            sim.evaluate(&host, |evaluation| {
                evaluation.buckets.insert("backups".to_owned(), backups());
            });
        }
        sim.deploy().await;
        assert_eq!(states(), first);
    });
}

/// The app that opens items, which [`OTHER`] is a second build of.
const PROBE: Name = Name::from_static("probe");

/// A second app built from the guest `probe`.
const OTHER: Name = Name::from_static("other");

/// The item a test seals to [`PROBE`] on `cloud`.
const ITEM: &str = "key";

/// Returns the probe's `open` of [`ITEM`].
fn open() -> Open {
    Open {
        name: ITEM.to_owned(),
    }
}

// No files seal an item to an app, or place an app on two hosts, so the test signs a declaration
// that seals one to `probe` on `cloud` and places it on `guest` too, and asks each component that
// might open it.
#[test]
fn an_item_sealed_by_a_declaration_alone_opens_only_for_its_component_on_its_host() {
    each_seed(async || {
        let mut placed = locket();
        placed.apps.insert(PROBE, app(CLOUD, []));
        placed.apps.insert(OTHER, app(CLOUD, []));
        let sim = Sim::builder(placed)
            .app("github:test/probe", "probe", PLAIN)
            .app("github:test/other", "probe", PLAIN)
            .start()
            .await;
        let cloud = schema::test::root(sim.seed()).child(&LOCKET).child(&CLOUD);
        let sealed = Item::seal(&cloud, &PROBE, ITEM, b"opened");
        let handed = sim.edited(|declaration| {
            declaration.serial += 1;
            let probe = declaration.components.get_mut(&PROBE).expect("the probe");
            let item = Item(BTreeMap::from([(CLOUD, sealed)]));
            probe.sealed.insert(ITEM.to_owned(), item);
            probe.hosts.push(GUEST);
        });
        let serial = handed.declarations[0].envelope.serial;
        let operator = sim.operator();
        for host in [CLOUD, GUEST] {
            assert_matches!(
                operator
                    .call(&tests::kernel(host.clone()), handed.clone())
                    .await,
                Ok(_)
            );
            let declared = || {
                sim.host(&host)
                    .declaration()
                    .map(|declaration| declaration.serial)
            };
            sim.until(async || (declared() == Some(serial)).then_some(()))
                .await;
        }
        let opened = operator.call(&tests::placed("probe", CLOUD), open()).await;
        assert_eq!(opened, Ok(Some(b"opened".to_vec())));
        for elsewhere in [tests::placed("probe", GUEST), tests::placed("other", CLOUD)] {
            let opened = operator.call(&elsewhere, open()).await;
            assert_eq!(opened, Ok(None), "{elsewhere:?}");
        }
    });
}
