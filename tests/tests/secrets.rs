//! Secrets: the kernel opens the items sealed to a component on its host, and the component
//! that places a host's sealed files writes each of them in `/run/secrets` and keeps each
//! bucket's token file up to date.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use identity::{Claims, Credential};
use manifest::{Bucket, Evaluation, Locket, Sealed};
use schema::declaration::Item;
use schema::kernel::State;
use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET};
use schema::{Hostname, Name, Placement, Site, native};
use tests::guests::probe::Open;
use tests::vendors::PROJECT;
use tests::{Builder, Exit, KeyAction, PLAIN, Sim, VM, Verb, app, each_seed, guested, locket};

/// The component that places a NixOS host's sealed files.
const NIXOS: Name = Name::from_static("nixos");

/// The directory of a host's sealed files, below its root.
const RUN_SECRETS: &str = "run/secrets";

/// The module secret that `cloud` reads, a file in the part `base/host`.
const RESEND_KEY: &str = "modules/base/host/secrets/resend-key.secret";

/// Alice's secret `token`.
const ALICE_TOKEN: &str = "users/alice/secrets/token.secret";

/// How often `nixos` rewrites each token, as `system::secrets::REFRESH` sets it: twice per
/// token lifetime of one hour.
const REFRESH: Duration = Duration::from_secs(30 * 60);

/// The path of a bucket's token file, as `manifest` names it for the bucket `backups`.
const TOKEN: &str = "buckets/backups/token";

/// The project number of the Google stand-in's project, which IAM uses to name it.
const NUMBER: &str = "123456789";

/// Returns a builder of the canonical locket in which `cloud` reads the module secret `resend-key`, sealed
/// as `re_1`, and alice's `token`, sealed as `alice_1`.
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
        for (host, named) in [
            (CLOUD, "cloud".to_owned()),
            (GUEST, format!("{LOCKET}/guest")),
        ] {
            let password = Path::new("rustic-password");
            let mut placed = placed(&sim, &host, |files| files.contains_key(password)).await;
            let secret = Verb::Key {
                action: KeyAction::Secret {
                    host: named.parse().expect("a host"),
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

#[test]
fn a_buckets_token_file_is_kept_fresh() {
    each_seed(async || {
        let relayed = Locket {
            relay: Some(Hostname::from_static("relay.example.org")),
            ..locket()
        };
        let sim = Sim::builder(relayed)
            .evaluate(&CLOUD, |evaluation| {
                evaluation.buckets.insert("backups".to_owned(), backups());
            })
            .start()
            .await;
        let locket = schema::test::root(sim.seed()).child(&LOCKET);
        let pool = &format!("locket-{}", locket.id().to_z32())[..32];
        let providers = format!(
            "//iam.googleapis.com/projects/{NUMBER}/locations/global/workloadIdentityPools/{pool}/providers/"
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
        let token = || cloud.files(RUN_SECRETS).remove(Path::new(TOKEN));
        let first = sim.until(async || token()).await;
        tokio::time::sleep(REFRESH).await;
        let second = sim
            .until(async || token().filter(|token| *token != first))
            .await;
        let (first, second) = (claims(&first), claims(&second));
        let audience = first["aud"].as_str().expect("an audience");
        assert!(audience.starts_with(&providers), "{audience}");
        assert_eq!(first["iss"], "https://relay.example.org");
        assert!(
            second["iat"].as_u64() > first["iat"].as_u64(),
            "{first} then {second}"
        );
    });
}

/// The bucket `backups` in the Google Cloud project.
fn backups() -> Bucket {
    Bucket {
        vendor: Name::from_static("google-cloud"),
        account: PROJECT.to_owned(),
        directory: "/run/secrets/buckets/backups".to_owned(),
        path: "buckets/backups".to_owned(),
    }
}

/// Starts the locket with a relay, whose hosts `cloud` and `guest` both write [`backups`].
async fn two_writers() -> Sim {
    let relayed = Locket {
        relay: Some(Hostname::from_static("relay.example.org")),
        ..locket()
    };
    let mut builder = Sim::builder(relayed);
    for host in [CLOUD, GUEST] {
        builder = builder.evaluate(&host, |evaluation| {
            evaluation.buckets.insert("backups".to_owned(), backups());
        });
    }
    builder.start().await
}

#[test]
fn a_writers_key_mints_no_token_for_another_writer() {
    each_seed(async || {
        let sim = two_writers().await;
        // Each writer's provider, by the writer's subject: its audience and issuer.
        let providers = || -> BTreeMap<String, (String, String)> {
            let google = sim.google();
            let providers = google.providers.values().filter_map(|provider| {
                let condition = provider["attributeCondition"].as_str()?;
                let subject = condition
                    .strip_prefix("assertion.sub == '")?
                    .strip_suffix('\'')?;
                let audience = format!("//iam.googleapis.com/{}", provider["name"].as_str()?);
                let issuer = provider["oidc"]["issuerUri"].as_str()?.to_owned();
                Some((subject.to_owned(), (audience, issuer)))
            });
            providers.collect()
        };
        let providers = sim
            .until(async || Some(providers()).filter(|providers| providers.len() == 2))
            .await;
        let locket = schema::test::root(sim.seed()).child(&LOCKET);
        let key = |subject: &str| {
            let (component, host) = subject
                .strip_prefix("component:")
                .and_then(|placed| placed.split_once('@'))
                .expect("a writer's subject names its component and host");
            let component: Name = component.parse().expect("a component's name");
            let host: Name = host.parse().expect("a host's name");
            locket.child(&host).component(&component).p256_key()
        };
        let mut writers = providers.iter();
        let (ours, (our_audience, issuer)) = writers.next().expect("two providers");
        let (theirs, (their_audience, _)) = writers.next().expect("two providers");
        let now = sim.now();
        let token = |signer: &str, subject: &str, audience: &str| {
            let (subject, audience) = (subject.to_owned(), audience.to_owned());
            let claims = Claims::new(issuer.clone(), subject, audience, now.as_secs());
            identity::token(&key(signer), &claims)
        };
        let google = sim.google();
        let own = token(theirs, theirs, their_audience);
        assert_eq!(
            google.admits(their_audience, &own, now),
            Some(theirs.clone())
        );
        for audience in [their_audience, our_audience] {
            let forged = token(ours, theirs, audience);
            assert_eq!(google.admits(audience, &forged, now), None, "{audience}");
        }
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
        sim.nix().evaluate(&GUEST, |evaluation| {
            evaluation.buckets.remove("backups");
        });
        sim.deploy().await;
        let removed = states();
        let deleted = removed.values().filter(|state| *state == "DELETED").count();
        assert_eq!(deleted, 1, "{removed:?}");
        sim.nix().evaluate(&GUEST, |evaluation| {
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
            let state = |resource: &serde_json::Value| {
                resource["state"].as_str().unwrap_or_default().to_owned()
            };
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
            sim.nix().evaluate(&host, |evaluation| {
                evaluation.buckets.remove("backups");
            });
        }
        sim.deploy().await;
        assert_eq!(states().0, ["DELETED"]);
        for host in [CLOUD, GUEST] {
            sim.nix().evaluate(&host, |evaluation| {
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

// No files seal an item to an app, so the test signs a declaration that seals one to `probe` on
// `cloud`, and asks each component that might open it.
#[test]
fn an_item_sealed_by_a_declaration_alone_opens_only_for_its_component_on_its_host() {
    each_seed(async || {
        let mut probing = locket();
        probing.apps.insert(PROBE, app([CLOUD, GUEST], []));
        probing.apps.insert(OTHER, app([CLOUD], []));
        let sim = Sim::builder(probing)
            .app("github:test/probe", "probe", PLAIN)
            .app("github:test/other", "probe", PLAIN)
            .start()
            .await;
        let cloud = schema::test::root(sim.seed()).child(&LOCKET).child(&CLOUD);
        let sealed = Item::seal(&cloud, PROBE.as_str(), ITEM, b"opened");
        let handed = sim.edited(|declaration| {
            declaration.serial += 1;
            let probe = declaration.components.get_mut(&PROBE).expect("the probe");
            let item = Item(BTreeMap::from([(CLOUD, sealed)]));
            probe.sealed.insert(ITEM.to_owned(), item);
        });
        let serial = handed.envelope.serial;
        let operator = sim.operator();
        for host in [CLOUD, GUEST] {
            let kernel = Placement {
                component: native::KERNEL,
                site: Site::Host(host.clone()),
            };
            assert_matches!(operator.call(&kernel, handed.clone()).await, Ok(_));
            let declared = || {
                sim.host(&host)
                    .declaration()
                    .map(|declaration| declaration.serial)
            };
            sim.until(async || (declared() == Some(serial)).then_some(()))
                .await;
        }
        let at = |component: &Name, host: &Name| Placement {
            component: component.clone(),
            site: Site::Host(host.clone()),
        };
        let opened = operator.call(&at(&PROBE, &CLOUD), open()).await;
        assert_eq!(opened, Ok(Some(b"opened".to_vec())));
        for elsewhere in [at(&PROBE, &GUEST), at(&OTHER, &CLOUD)] {
            let opened = operator.call(&elsewhere, open()).await;
            assert_eq!(opened, Ok(None), "{elsewhere:?}");
        }
    });
}

#[test]
fn a_guests_credential_is_placed_as_its_encoding() {
    each_seed(async || {
        let sim = Sim::builder(guested()).start().await;
        let file = PathBuf::from(format!("{VM}.cred"));
        let placed = placed(&sim, &LAPTOP, |files| files.contains_key(&file)).await;
        let credential = Credential::<identity::Host>::try_from(&placed[&file][..]);
        let credential = credential.expect("a host's credential, as its encoding");
        let vm = schema::test::root(sim.seed()).child(&LOCKET).child(&VM);
        assert_eq!(credential.seed().id(), vm.id());
    });
}
