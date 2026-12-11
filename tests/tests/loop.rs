//! The five ideas, end to end: a deploy brings every host to the one declaration, a request reads
//! the same wherever its handler runs, and a host made again converges at the next deploy.

use std::assert_matches;

use locket_test::guests::verify::prover::prover::{Check, Proof};
use locket_test::{Exit, LOCKET, Op, Sim, Verb, seeds};
use schema::Placement;
use schema::kernel::{State, Status};
use schema::nix::Switch;
use schema::test::{CLOUD, GUEST, LAPTOP};

#[tokio::test(start_paused = true)]
async fn a_deploy_converges_every_host_on_the_declaration() {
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
async fn a_deploy_switches_only_hosts_whose_system_changed() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).start().await;
        let started = [LAPTOP, CLOUD].map(|host| sim.machine(&host).ops());
        let new = sim.nix().change(&GUEST);
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        assert!(sim.machine(&GUEST).ops().contains(&Op::Activated(new.path)));
        assert_eq!(
            [LAPTOP, CLOUD].map(|host| sim.machine(&host).ops()),
            started
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_request_answers_the_same_on_this_host_or_another() {
    let sim = Sim::new(LOCKET).await;
    let prover = sim
        .place("prover", sim.guest("prover", &[GUEST, CLOUD]))
        .await;
    let other = Placement {
        host: CLOUD,
        ..prover.clone()
    };
    sim.state(&other, |state| *state == State::Running).await;
    let client = sim.place("client", sim.guest("site", &[GUEST])).await;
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

#[tokio::test(start_paused = true)]
async fn a_host_made_again_converges_at_the_next_deploy() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET).seed(seed).undeclared().start().await;
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&GUEST]
            .system
            .clone()
            .expect("a system")
            .path;
        sim.lose(&GUEST).await;
        sim.run(Verb::Deploy {
            locket: None,
            yes: true,
        })
        .await;
        let guest = sim.machine(&GUEST);
        sim.until(async || (guest.state().current == system).then_some(()))
            .await;
        sim.settled().await;
        let status = Status {
            addresses: sim.addresses(&GUEST),
            ..schema::test::status(&declaration, &GUEST)
        };
        assert_eq!(sim.kernel(&GUEST).status(), status);
    }
}

#[test]
fn a_run_replays_identically_from_its_seed() {
    for seed in seeds() {
        let runs = [(); 2].map(|()| {
            locket_test::run(seed, async {
                let sim = Sim::builder(LOCKET).seed(seed).start().await;
                let faults = sim.faults(&[GUEST, CLOUD]);
                sim.switch(&GUEST).await;
                let faults = faults.end().await;
                sim.settled().await;
                let status = sim.events::<Status>().await;
                (faults, status, sim.events::<Switch>().await)
            })
        });
        assert_eq!(runs[0], runs[1]);
    }
}
