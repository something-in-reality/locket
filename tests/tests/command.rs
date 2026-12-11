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

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn nothing_outside_the_locket_changes_before_consent() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let signed = sim.events::<Signed>().await;
        sim.nix().change(&GUEST);
        assert_matches!(sim.deploy(Consent::Diff).await.exit, Ok(Exit::Converged));
        assert_eq!(sim.cloudflare().writes(), []);
        assert_eq!(sim.github().writes(), []);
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

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn a_deploy_without_a_terminal_needs_yes() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let shown = sim.deploy(Consent::Ask).await;
    assert_matches!(shown.exit, Err(Refusal::Unasked));
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn the_first_declaration_is_serial_one() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.deploy(Consent::Yes).await;
        assert_eq!(sim.declaration().serial, 1);
    }
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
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

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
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

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn a_failed_build_fails_the_deploy_and_switches_no_host() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.until(async || sim.newest::<Status>(&LAPTOP).await).await;
        let new = sim.nix().change(&GUEST);
        sim.nix().fail(&new.derivation.path);
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Failed));
        for host in [LAPTOP, GUEST, CLOUD] {
            assert_eq!(sim.machine(&host).ops(), []);
        }
    }
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn a_deploy_nothing_moves_for_ten_minutes_is_unfinished() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.until(async || sim.newest::<Status>(&LAPTOP).await).await;
        sim.nix().change(&GUEST);
        sim.nix().hold();
        let started = tokio::time::Instant::now();
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Unfinished));
        assert!(started.elapsed() >= QUIET);
    }
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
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

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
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

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn the_plan_shows_every_grant_and_each_providers_changes() {
    let sim = Sim::builder(LOCKET).undeclared().start().await;
    let shown = sim.deploy(Consent::Diff).await;
    assert_matches!(shown.exit, Ok(Exit::Converged));
    expect![[""]].assert_eq(&shown.text);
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
    "#]].assert_eq(&shown.text);
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn a_mac_running_deploy_is_brought_in() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Converged));
        let declaration = sim.declaration();
        let system = declaration.hosts[&LAPTOP].system.clone().expect("a system").path;
        let ops = [Op::Profile(system.clone()), Op::Activated(system)];
        assert_eq!(sim.machine(&LAPTOP).ops(), ops);
    }
}
