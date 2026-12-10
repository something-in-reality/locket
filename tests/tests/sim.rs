//! The simulation's own rule, and tests of the old suite as the library writes them: a scenario
//! under seeds, a rule that crosses a component, and one that crosses the edge over TLS.

use std::assert_matches;

use bytes::Bytes;
use locket_test::{Consent, Exit, LOCKET, Op, Sim, expect, seeds};
use schema::certificate::{self, Certificate};
use schema::nix::{Stage, Switch};
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP};

/// The canonical locket, its host `cloud` a machine Google Cloud makes.
const MADE: &str = r#"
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
machine = { google-cloud = { account = "acme", zone = "australia-southeast1-b", machine-type = "c4a-standard-1" } }
roles = ["log", "object", "edge"]
modules = ["base"]
users = []

[apps.site]
source = "github:example/site"
hosts = ["cloud"]
hostnames = ["example.org"]
"#;

#[tokio::test(start_paused = true)]
async fn the_canonical_files_declare_the_canonical_declaration() {
    let sim = Sim::builder(LOCKET).seed(0).release(&[]).start().await;
    assert_eq!(sim.declaration(), schema::test::declaration());
}

#[tokio::test(start_paused = true)]
async fn a_deploy_that_changes_one_host_s_module_switches_that_host_alone() {
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let ledger = sim.ledger();
        let running =
            |sim: &Sim| [LAPTOP, GUEST, CLOUD].map(|host| sim.machine(&host).state().current);
        let [laptop, _, cloud] = running(&sim);
        let guest = sim.nix().change(&GUEST).path;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        assert_eq!(running(&sim), [laptop, guest, cloud]);
        sim.held(ledger).await;
        expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 2, 8 of 8 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
async fn a_trial_the_host_cannot_confirm_reverts_by_itself_and_the_revert_is_published_once_the_host_can_publish()
 {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
    let old = guest.state().current;
    guest.hold();
    let new = sim.nix().change(&GUEST);
    sim.declare(|declaration| {
        let host = declaration
            .hosts
            .get_mut(&GUEST)
            .expect("guest is declared");
        host.system = Some(new.clone());
    })
    .await;
    sim.until(async || guest.state().activating).await;
    sim.partition(&GUEST, &CLOUD);
    guest.finish();
    sim.until(async || (guest.state().current == old).then_some(()))
        .await;
    sim.heal(&GUEST, &CLOUD);
    sim.until(async || {
        let switch = sim.newest::<Switch>(&GUEST).await?;
        (switch.serial == 2 && switch.attempt().ended.is_some()).then_some(())
    })
    .await;
    let switches = sim.events::<Switch>().await.into_iter();
    let switches = switches.filter(|switch| switch.host == GUEST && switch.serial == 2);
    let stages: Vec<Stage> = switches.map(|switch| switch.stage).collect();
    assert_matches!(
        &stages[..],
        [Stage::Fetching, Stage::Switching, Stage::Done(Err(_))]
    );
    assert_eq!(guest.state().profile, old);
    assert!(!guest.ops().contains(&Op::Profile(new.path)));
}

#[tokio::test(start_paused = true)]
async fn a_request_for_a_hostname_over_tls_reaches_the_app_it_belongs_to_and_its_answer_returns() {
    let sim = Sim::builder(LOCKET)
        .release(&["reverse-proxy"])
        .start()
        .await;
    let key = certificate::Key {
        host: CLOUD,
        name: HOSTNAME.to_owned(),
    };
    sim.until(async || sim.newest::<Certificate>(&key).await?.chain)
        .await;
    let request = http::Request::get("https://example.org/served?page=2").body(Bytes::new());
    let response = sim.https(request.expect("a request")).await;
    assert_eq!(response.status(), http::StatusCode::OK);
    assert_eq!(&response.body()[..], b"/served?page=2");
}
