//! The command: `deploy` states the declaration, shows the plan, changes nothing before consent,
//! and follows every host to the declaration; `status` reads the hosts from the log.

use std::assert_matches;

use locket_test::{Consent, Exit, LOCKET, Op, QUIET, Refusal, Sim, expect, seeds};
use schema::declaration::Signed;
use schema::kernel::Status;
use schema::test::{CLOUD, GUEST, LAPTOP};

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
        let signed = sim.events::<Signed>().await;
        sim.nix().change(&GUEST);
        assert_matches!(sim.deploy(Consent::Diff).await.exit, Ok(Exit::Converged));
        assert_eq!(sim.cloudflare().writes(), []);
        assert_eq!(sim.github().writes(), []);
        assert_eq!(sim.google().writes(), []);
        assert_eq!(sim.events::<Signed>().await, signed);
        for host in [LAPTOP, GUEST, CLOUD] {
            assert_eq!(sim.machine(&host).ops(), []);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_changes_nothing() {
    let sim = Sim::builder(TWICE).undeclared().start().await;
    let shown = sim.deploy(Consent::Yes).await;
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
    let shown = sim.deploy(Consent::Ask).await;
    assert_matches!(shown.exit, Err(Refusal::Unasked));
}

#[tokio::test(start_paused = true)]
async fn the_first_declaration_is_serial_one() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.deploy(Consent::Yes).await;
        assert_eq!(sim.declaration().serial, 1);
    }
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_declaration_is_not_signed_again() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.deploy(Consent::Yes).await;
        let signed = sim.events::<Signed>().await;
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Converged));
        assert_eq!(sim.events::<Signed>().await, signed);
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_deploy_hands_hosts_the_declaration_before_the_log() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Converged));
        for host in [LAPTOP, GUEST, CLOUD] {
            let kept = sim.kernel(&host).declaration().map(|kept| kept.serial);
            assert_eq!(kept, Some(1));
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_failed_build_fails_the_deploy_and_switches_no_host() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.until(async || sim.newest::<Status>(&LAPTOP).await)
            .await;
        let new = sim.nix().change(&GUEST);
        sim.nix().fail(&new.derivation.path);
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Failed));
        for host in [LAPTOP, GUEST, CLOUD] {
            assert_eq!(sim.machine(&host).ops(), []);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_deploy_nothing_moves_for_ten_minutes_is_unfinished() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.until(async || sim.newest::<Status>(&LAPTOP).await)
            .await;
        sim.nix().change(&GUEST);
        sim.nix().hold();
        let started = tokio::time::Instant::now();
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Unfinished));
        assert!(started.elapsed() >= QUIET);
    }
}

#[tokio::test(start_paused = true)]
async fn one_deploy_runs_at_a_time_on_a_machine() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let (first, second) = tokio::join!(sim.deploy(Consent::Yes), sim.deploy(Consent::Yes));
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
        sim.deploy(Consent::Yes).await;
        sim.nix().change(&GUEST);
        let (first, second) = tokio::join!(
            sim.deploy_from("first", Consent::Yes),
            sim.deploy_from("second", Consent::Yes),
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
        sim.deploy(Consent::Yes).await;
        assert_eq!(sim.declaration().serial, running + 1);
    }
}

#[tokio::test(start_paused = true)]
async fn the_plan_shows_every_grant_and_each_providers_changes() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let shown = sim.deploy(Consent::Diff).await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[r#"
        + host cloud: aarch64-linux, made by `google-cloud` in `acme` { machine-type = "c4a-standard-1", zone = "australia-southeast1-b" }
        + host guest: aarch64-linux
        + host laptop: aarch64-darwin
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
        + topic locket:certificate@1: compacted: keeps the newest of each key
        + topic locket:declaration@2: keeps every event
        + topic locket:diagnostic@1: keeps 30 days
        + topic locket:status@4: compacted: keeps the newest of each key
        + topic locket:switch@3: keeps 30 days
        + nix reaches filesystem /nix/var/nix/gcroots write; proc nix, nix-store; topics locket:build@2 produce+read, locket:declaration@2 read+watch
        + nix-darwin reaches filesystem /nix/var/nix/gcroots write, /var/log/locket read; proc nix, nix-store, nix-env, readlink, launchctl; topics locket:declaration@2 watch, locket:switch@3 produce+read
        + nixos reaches filesystem /nix/store read, /nix/var/nix/gcroots write, /proc/sys/kernel/random read; proc nix, nix-store, nix-env, readlink, systemctl, systemd-run, journalctl, systemd-bless-boot; topics locket:declaration@2 watch, locket:switch@3 produce+read
        + reverse-proxy reaches state; listen 25350, 25349; loopback 25352; connect 127.0.0.1:25351; http acme.example.org; key; topics locket:certificate@1 produce+read+watch, locket:declaration@2 read+watch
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
    let shown = sim.status().await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[r#"
        ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
        ✓ guest: 1.0.0, serial 1, 8 of 8 components running
        ✓ laptop: 1.0.0, serial 1, 8 of 8 components running
    "#]]
    .assert_eq(&shown.text);
}

#[tokio::test(start_paused = true)]
async fn a_mac_running_deploy_is_brought_in() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Converged));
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
    let shown = sim.cost().await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[r#"
        google-cloud acme
          no billing export
          help: name it in `accounts/google-cloud/acme.toml`
    "#]]
    .assert_eq(&shown.text);
}
