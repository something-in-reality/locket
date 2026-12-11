//! The command: `deploy` states the declaration, shows the plan, changes nothing before consent,
//! and follows every host to the declaration; `status` reads the hosts from the log.

use std::assert_matches;
use std::time::Duration;

use locket_test::{Exit, LOCKET, Op, Refusal, Sim, Verb, expect, seeds};
use manifest::Bucket;
use schema::Name;
use schema::declaration::Signed;
use schema::kernel::Status;
use schema::test::{CLOUD, GUEST, LAPTOP};
use serde_json::json;

/// The design's ten minutes: a deploy that sees nothing move for them ends unfinished.
const TEN_MINUTES: Duration = Duration::from_secs(600);

/// The canonical project `acme`'s file, `accounts/google-cloud/acme.toml`, stating where it makes
/// a host's buckets.
const BUCKETS: &str = "[buckets]\nlocation = \"australia-southeast1\"\n";

/// The canonical locket with the relay `relay.example.org`, which issues the tokens a bucket's
/// access is federated from.
const RELAYED: &str = r#"
[locket]
name = "test"
relay = "relay.example.org"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
machine = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The canonical locket with its edge, `cloud`, a machine a person brings.
const BROUGHT: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

/// The canonical locket with a second app, `mirror`, at the hostname of `site`.
const TWICE: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["builder"]
modules = ["base"]
users = []

[hosts.cloud]
platform = "aarch64-linux"
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]

[apps.mirror]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

#[tokio::test(start_paused = true)]
async fn nothing_outside_the_locket_changes_before_consent() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let outside = async || {
            let writes = [
                sim.cloudflare().writes(),
                sim.github().writes(),
                sim.google().writes(),
            ];
            let ops = [LAPTOP, GUEST, CLOUD].map(|host| sim.machine(&host).ops());
            (writes, sim.events::<Signed>().await, ops)
        };
        let started = outside().await;
        sim.nix().change(&GUEST);
        let diff = sim.run(Verb::Diff { locket: None }).await;
        assert_matches!(diff.exit, Ok(Exit::Converged));
        assert_eq!(outside().await, started);
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_changes_nothing() {
    let sim = Sim::builder(TWICE).undeclared().start().await;
    let shown = sim
        .run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
    assert_matches!(
        shown.exit,
        Err(Refusal::Manifest(manifest::Error::ServedTwice(_)))
    );
    assert_eq!(sim.cloudflare().writes(), []);
    assert_eq!(sim.github().writes(), []);
}

#[tokio::test(start_paused = true)]
async fn a_deploy_without_a_terminal_needs_yes() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let shown = sim
        .run(Verb::Deploy {
            locket: None,
            yes: false,
        })
        .await;
    assert_matches!(shown.exit, Err(Refusal::Unasked));
}

#[tokio::test(start_paused = true)]
async fn a_deploy_the_person_declines_changes_nothing() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let outside = async || {
            let writes = [
                sim.cloudflare().writes(),
                sim.github().writes(),
                sim.google().writes(),
            ];
            let ops = [LAPTOP, GUEST, CLOUD].map(|host| sim.machine(&host).ops());
            (writes, sim.events::<Signed>().await, ops)
        };
        let started = outside().await;
        sim.nix().change(&GUEST);
        sim.type_line("n");
        let shown = sim
            .run(Verb::Deploy {
                locket: None,
                yes: false,
            })
            .await;
        assert_matches!(shown.exit, Err(Refusal::Cancelled));
        assert_eq!(outside().await, started);
    }
}

#[tokio::test(start_paused = true)]
async fn the_first_declaration_is_serial_one() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        assert_eq!(sim.declaration().serial, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_declaration_is_not_signed_again() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let signed = sim.events::<Signed>().await;
        assert_matches!(
            sim.run(Verb::Deploy {
                locket: None,
                yes: true
            })
            .await
            .exit,
            Ok(Exit::Converged)
        );
        assert_eq!(sim.events::<Signed>().await, signed);
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_deploy_hands_hosts_the_declaration_before_the_log() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        assert_matches!(
            sim.run(Verb::Deploy {
                locket: None,
                yes: true
            })
            .await
            .exit,
            Ok(Exit::Converged)
        );
        for host in [LAPTOP, GUEST, CLOUD] {
            let kept = sim.kernel(&host).declaration().map(|kept| kept.serial);
            assert_eq!(kept, Some(1));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_missed_first_hand_is_recovered() {
    let logs = LOCKET.replace(r#"roles = ["builder"]"#, r#"roles = ["builder", "log"]"#);
    for seed in seeds() {
        let sim = Sim::builder(&logs).seed(seed).undeclared().start().await;
        let deploy = || Verb::Deploy {
            locket: None,
            yes: true,
        };
        for host in [LAPTOP, GUEST] {
            sim.stop(&host).await;
        }
        let first = sim.run(deploy()).await;
        assert_matches!(
            first.exit,
            Ok(Exit::Failed | Exit::Unfinished) | Err(Refusal::Unreachable(_))
        );
        let kept = |host: &Name| sim.kernel(host).declaration().map(|kept| kept.serial);
        assert_eq!(kept(&CLOUD), Some(1));
        for host in [LAPTOP, GUEST] {
            sim.start(&host).await;
            assert_eq!(kept(&host), None);
        }
        assert_matches!(sim.run(deploy()).await.exit, Ok(Exit::Converged));
        for host in [LAPTOP, GUEST, CLOUD] {
            assert_eq!(kept(&host), Some(1));
        }
        let logged = sim.events::<Signed>().await;
        assert_eq!(logged.len(), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_build_fails_the_deploy_and_switches_no_host() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let ops = [LAPTOP, GUEST, CLOUD].map(|host| sim.machine(&host).ops());
        let new = sim.nix().change(&GUEST);
        sim.nix().fail(&new.derivation.path);
        let deploy = sim
            .run(Verb::Deploy {
                locket: None,
                yes: true,
            })
            .await;
        assert_matches!(deploy.exit, Ok(Exit::Failed));
        assert_eq!(
            [LAPTOP, GUEST, CLOUD].map(|host| sim.machine(&host).ops()),
            ops
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_deploy_nothing_moves_for_ten_minutes_is_unfinished() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.nix().change(&GUEST);
        sim.nix().hold();
        let started = tokio::time::Instant::now();
        assert_matches!(
            sim.run(Verb::Deploy {
                locket: None,
                yes: true
            })
            .await
            .exit,
            Ok(Exit::Unfinished)
        );
        assert!(started.elapsed() >= TEN_MINUTES);
    }
}

#[tokio::test(start_paused = true)]
async fn one_deploy_runs_at_a_time_on_a_machine() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let (first, second) = tokio::join!(
        sim.run(Verb::Deploy {
            locket: None,
            yes: true
        }),
        sim.run(Verb::Deploy {
            locket: None,
            yes: true
        })
    );
    assert_matches!(
        (first.exit, second.exit),
        (Ok(Exit::Converged), Err(Refusal::Locked(_)))
            | (Err(Refusal::Locked(_)), Ok(Exit::Converged))
    );
}

#[tokio::test(start_paused = true)]
async fn a_deploy_after_another_published_is_superseded() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        sim.nix().change(&GUEST);
        let (first, second) = tokio::join!(
            sim.run_from(
                "first",
                Verb::Deploy {
                    locket: None,
                    yes: true
                }
            ),
            sim.run_from(
                "second",
                Verb::Deploy {
                    locket: None,
                    yes: true
                }
            ),
        );
        assert_matches!(
            (first.exit, second.exit),
            (Ok(_), Err(Refusal::Superseded)) | (Err(Refusal::Superseded), Ok(_))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_command_learns_the_running_declaration_from_the_hosts() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.declare(|_| ()).await;
        let running = sim.declaration().serial;
        sim.nix().change(&GUEST);
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        assert_eq!(sim.declaration().serial, running + 1);
    }
}

#[tokio::test(start_paused = true)]
async fn the_plan_shows_every_grant_and_each_providers_changes() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let shown = sim.run(Verb::Diff { locket: None }).await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[r#"
        + host cloud: aarch64-linux, made by `google-cloud` in `acme` { machine-type = "c4a-standard-1", zone = "australia-southeast1-b" }
        + host guest: aarch64-linux
        + host laptop: aarch64-darwin
        + component hypervisor: on laptop
        + component kernel: on cloud, guest, laptop
        + component log: on cloud, guest, laptop
        + component nix: on guest, laptop
        + component nix-darwin: on laptop
        + component nixos: on cloud, guest
        + component object: on cloud, guest, laptop
        + component proc: on cloud, guest, laptop
        + component reverse-proxy: on cloud
        + component secrets: on cloud, guest, laptop
        + component site: on cloud
        + component ssh: on cloud, guest, laptop
        + topic locket:build@2: keeps 30 days
        + topic locket:certificate@2: compacted: keeps the newest of each key
        + topic locket:declaration@3: keeps every event
        + topic locket:diagnostic@2: keeps 30 days
        + topic locket:order@1: compacted: keeps the newest of each key
        + topic locket:status@4: compacted: keeps the newest of each key
        + topic locket:switch@3: keeps 30 days
        + hypervisor reaches filesystem /Library/Application Support/locket/guests write
        + nix reaches filesystem /nix/var/nix/gcroots write; proc nix, nix-store; topics locket:build@2 write, locket:declaration@3 read
        + nix-darwin reaches filesystem /nix/var/nix/gcroots write, /var/log/locket read; proc nix, nix-store, nix-env, readlink, launchctl; topics locket:declaration@3 read, locket:switch@3 write
        + nixos reaches filesystem /nix/store read, /nix/var/nix/gcroots write, /proc/sys/kernel/random read; proc nix, nix-store, nix-env, readlink, systemctl, systemd-run, journalctl, systemd-bless-boot; topics locket:declaration@3 read, locket:switch@3 write
        + reverse-proxy reaches state; listen 25350, 25349; loopback 25352; connect 127.0.0.1:25351; http acme.example.org; keys account-key, relay-key; topics locket:certificate@2 write, locket:declaration@3 read, locket:order@1 write
        + secrets reaches filesystem /run/secrets write
        + site reaches nothing
        + google-cloud acme: machine cloud aarch64-linux { zone = "australia-southeast1-b", machine-type = "c4a-standard-1" }
        + cloudflare example.org: example.org -> cloud, once it is made
        + build app site: /nix/store/dpwr4m3frkjnzy0n4bmcyrd66kr74cgc-site.drv on aarch64-linux
        + build system of cloud: /nix/store/3j66va3v1jai8v16s7jh0hr3y56ryh5m-system-cloud-1.drv on aarch64-linux
        + build system of guest: /nix/store/3ld4qmacqz88jyindxdp4pz1w3smmhl6-system-guest-1.drv on aarch64-linux
        + build system of laptop: /nix/store/pc38ikzx72b0vzymvh9f7qv9nxpca5q1-system-laptop-1.drv on aarch64-darwin
        + bring in laptop: this Mac, its system built and activated here
    "#]]
    .assert_eq(&shown.text);
}

#[tokio::test(start_paused = true)]
async fn status_shows_each_hosts_serial_and_components() {
    let sim = Sim::new(LOCKET).await;
    for host in [LAPTOP, GUEST, CLOUD] {
        sim.switched(&host, 1).await;
    }
    let status = Verb::Status {
        locket: None,
        watch: false,
        long: false,
    };
    let shown = sim.run(status).await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[r#"
        ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
        ✓ guest: 1.0.0, serial 1, 8 of 8 components running
        ✓ laptop: 1.0.0, serial 1, 9 of 9 components running
    "#]]
    .assert_eq(&shown.text);
}

#[tokio::test(start_paused = true)]
async fn a_mac_running_deploy_is_brought_in() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        assert_matches!(
            sim.run(Verb::Deploy {
                locket: None,
                yes: true
            })
            .await
            .exit,
            Ok(Exit::Converged)
        );
        let declaration = sim.declaration();
        let system = declaration.hosts[&LAPTOP]
            .system
            .clone()
            .expect("a system")
            .path;
        let ops = [Op::Profile(system.clone()), Op::Activated(system)];
        assert_eq!(sim.machine(&LAPTOP).ops(), ops);
    }
}

#[tokio::test(start_paused = true)]
async fn cost_notes_an_account_with_no_billing_export() {
    let sim = Sim::new(LOCKET).await;
    let shown = sim.run(Verb::Cost { locket: None }).await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[r#"
        google-cloud acme
          no billing export
          help: name it in `accounts/google-cloud/acme.toml`
    "#]]
    .assert_eq(&shown.text);
}

#[tokio::test(start_paused = true)]
async fn a_change_that_fails_stops_only_what_follows_from_it() {
    for seed in seeds() {
        let backup = Bucket {
            vendor: Name::from_static("google-cloud"),
            account: "acme".to_owned(),
            directory: "/run/buckets/backup".to_owned(),
        };
        let sim = Sim::builder(RELAYED)
            .seed(seed)
            .write("accounts/google-cloud/acme.toml", BUCKETS)
            .evaluate(&CLOUD, move |evaluation| {
                evaluation.buckets.insert("backup".to_owned(), backup);
            })
            .start()
            .await;
        for bucket in sim.google().buckets.values_mut() {
            bucket["location"] = json!("US");
        }
        sim.nix().change(&GUEST);
        let deploy = sim
            .run(Verb::Deploy {
                locket: None,
                yes: true,
            })
            .await;
        assert_matches!(deploy.exit, Ok(Exit::Failed));
        let declaration = sim.declaration();
        assert_eq!(declaration.serial, 2);
        for host in [LAPTOP, GUEST, CLOUD] {
            let status = Status {
                addresses: sim.addresses(&host),
                ..schema::test::status(&declaration, &host)
            };
            assert_eq!(sim.kernel(&host).status(), status);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_brought_edge_is_addressed_by_its_hand() {
    for seed in seeds() {
        let sim = Sim::builder(BROUGHT).seed(seed).undeclared().start().await;
        let deploy = sim
            .run(Verb::Deploy {
                locket: None,
                yes: true,
            })
            .await;
        assert_matches!(deploy.exit, Ok(Exit::Converged));
        let locket = schema::test::root(seed).child(&schema::test::LOCKET);
        let address = sim
            .addresses(&CLOUD)
            .into_iter()
            .next()
            .expect("an address");
        let record = json!({ "id": "r1", "zone_id": "z1", "type": "A", "name": "example.org",
            "content": address.to_string(), "ttl": 1, "comment": provider::owner(&locket.id()) });
        assert_eq!(sim.cloudflare().records, [record]);
    }
}
