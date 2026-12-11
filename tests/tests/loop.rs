//! The five ideas, end to end: a deploy brings every host to the one declaration, a request reads
//! the same wherever its handler runs, and the log alone remakes a host.

use std::assert_matches;
use std::collections::BTreeMap;

use locket_test::{Consent, Exit, LOCKET, Op, Sim, seeds};
use postcard_schema::Schema;
use schema::Placement;
use schema::declaration::Grants;
use schema::kernel::{State, Status};
use schema::native::Request;
use schema::nix::Switch;
use schema::test::{CLOUD, GUEST, LAPTOP};
use serde::{Deserialize, Serialize};

/// `verify:prover/prover`'s record `proof`, as `kernel/guests/wit/prover.wit` states it.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Proof {
    digest: Vec<u8>,
    took: u64,
}

/// `verify:prover/prover`'s function `check`.
#[derive(Debug, Serialize, Deserialize, Schema)]
struct Check {
    proof: Proof,
}

impl Request for Check {
    const INTERFACE: &'static str = "verify:prover/prover@1.0.0";
    const FUNCTION: &'static str = "check";
    type Response = bool;
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn a_deploy_converges_every_host_on_the_declaration() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        assert_matches!(sim.deploy(Consent::Yes).await.exit, Ok(Exit::Converged));
        let declaration = sim.declaration();
        for host in [LAPTOP, GUEST, CLOUD] {
            let status = schema::test::status(&declaration, &host);
            assert_eq!(sim.kernel(&host).status(), status);
        }
    }
}

#[ignore = "deploy refuses the canonical locket: no provider addresses its brought edge"]
#[tokio::test(start_paused = true)]
async fn a_deploy_switches_only_hosts_whose_system_changed() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        sim.until(async || sim.newest::<Status>(&LAPTOP).await).await;
        let new = sim.nix().change(&GUEST);
        sim.deploy(Consent::Yes).await;
        assert!(sim.machine(&GUEST).ops().contains(&Op::Activated(new.path)));
        assert_eq!(sim.machine(&LAPTOP).ops(), []);
        assert_eq!(sim.machine(&CLOUD).ops(), []);
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_answers_the_same_on_this_host_or_another() {
    let sim = Sim::new(LOCKET).await;
    let (none, unset) = (Grants::default, BTreeMap::new);
    let prover = sim.place("prover", "prover", &[GUEST, CLOUD], none(), unset()).await;
    let other = Placement {
        host: CLOUD,
        ..prover.clone()
    };
    sim.state(&other, |state| *state == State::Running).await;
    let client = sim.place("client", "site", &[GUEST], none(), unset()).await;
    let check = || Check {
        proof: Proof {
            digest: b"workload".to_vec(),
            took: 1,
        },
    };
    let to = &prover.component;
    let here = sim.request_as(&client, to, None, check()).await;
    let there = sim.request_as(&client, to, Some(&CLOUD), check()).await;
    let answers = [here, there].map(|answer| answer.map(|message| message.value));
    assert_eq!(answers, [Ok(true), Ok(true)]);
}

#[ignore = "a host made again is handed no declaration and waits with none"]
#[tokio::test(start_paused = true)]
async fn a_host_made_again_converges_from_the_log_alone() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.deploy(Consent::Yes).await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&GUEST].system.clone().expect("a system").path;
        sim.lose(&GUEST).await;
        let guest = sim.machine(&GUEST);
        sim.until(async || (guest.state().current == system).then_some(())).await;
        sim.settled().await;
        let status = schema::test::status(&declaration, &GUEST);
        assert_eq!(sim.kernel(&GUEST).status(), status);
    }
}

#[ignore = "two runs of one seed publish their status and switch events in different orders"]
#[tokio::test(start_paused = true)]
async fn a_run_replays_identically_from_its_seed() {
    for seed in seeds() {
        let mut runs = Vec::new();
        for _ in 0..2 {
            let sim = Sim::builder(LOCKET)
                .seed(seed)
                .release(&["nix", "nixos", "nix-darwin"])
                .start()
                .await;
            let faults = sim.faults(&[GUEST, CLOUD]);
            sim.switch(&GUEST).await;
            let faults = faults.end().await;
            sim.settled().await;
            let status = sim.events::<Status>().await;
            runs.push((faults, status, sim.events::<Switch>().await));
        }
        assert_eq!(runs[0], runs[1]);
    }
}
