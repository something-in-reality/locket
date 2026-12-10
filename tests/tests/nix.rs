//! `nix` on the canonical locket, each test named as the rule it states.
//!
//! `guest` and `laptop` are the builders of their platforms; a build is the stand-in nix's, which
//! realises a derivation its builder's store holds, or fails it.

use std::assert_matches;

use locket_test::{LOCKET, QUIET, Sim};
use schema::declaration::Built;
use schema::nix::{Build, BuildStage, StorePath};
use schema::test::{CLOUD, GUEST, LAPTOP};

/// Returns the stages of the builds of `derivation` for `serial`, in order.
fn progress(builds: &[Build], derivation: &StorePath, serial: u64) -> Vec<BuildStage> {
    let of = builds
        .iter()
        .filter(|build| build.derivation == *derivation && build.serial == serial);
    of.map(|build| build.stage.clone()).collect()
}

/// Returns whether a build that ran `stages` ended.
fn ended(stages: &[BuildStage]) -> bool {
    matches!(stages.last(), Some(BuildStage::Done(_)))
}

/// Returns how many times the builder `host` realised `derivation`.
fn realised(sim: &Sim, host: &schema::Name, derivation: &StorePath) -> usize {
    let builds = sim.nix().builds();
    builds
        .iter()
        .filter(|(builder, built)| builder == host && built == derivation)
        .count()
}

#[tokio::test(start_paused = true)]
async fn the_first_builder_of_a_platform_makes_what_the_declaration_states_once_roots_it_and_publishes_it_built_for_its_serial()
 {
    let sim = Sim::builder(LOCKET).release(&["nix"]).start().await;
    let new = sim.nix().change(&GUEST);
    sim.declare(|declaration| {
        let host = declaration
            .hosts
            .get_mut(&GUEST)
            .expect("guest is declared");
        host.system = Some(new.clone());
    })
    .await;
    let stages = sim
        .until(async || {
            let builds = sim.events::<Build>().await;
            let stages = progress(&builds, &new.derivation.path, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_eq!(stages, [BuildStage::Building, BuildStage::Done(Ok(()))]);
    assert_eq!(realised(&sim, &GUEST, &new.derivation.path), 1);
    assert_eq!(realised(&sim, &LAPTOP, &new.derivation.path), 0);
    assert!(sim.nix().holds(&GUEST, &new.path));
}

#[tokio::test(start_paused = true)]
async fn a_build_that_fails_is_published_and_begun_again_at_the_next_serial_alone() {
    let sim = Sim::builder(LOCKET).release(&["nix"]).start().await;
    let new = sim.nix().change(&GUEST);
    sim.nix().fail(&new.derivation.path);
    sim.declare(|declaration| {
        let host = declaration
            .hosts
            .get_mut(&GUEST)
            .expect("guest is declared");
        host.system = Some(new.clone());
    })
    .await;
    let stages = sim
        .until(async || {
            let stages = progress(&sim.events::<Build>().await, &new.derivation.path, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_matches!(
        &stages[..],
        [BuildStage::Building, BuildStage::Done(Err(_))]
    );
    sim.hand(sim.sign(&sim.declaration())).await;
    tokio::time::advance(QUIET).await;
    assert_eq!(realised(&sim, &GUEST, &new.derivation.path), 1);
    assert!(!sim.nix().holds(&GUEST, &new.path));
    sim.declare(|_| ()).await;
    let again = sim
        .until(async || {
            let stages = progress(&sim.events::<Build>().await, &new.derivation.path, 3);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_matches!(&again[..], [BuildStage::Building, BuildStage::Done(Err(_))]);
    assert_eq!(realised(&sim, &GUEST, &new.derivation.path), 2);
}

#[tokio::test(start_paused = true)]
async fn a_path_the_builder_holds_is_not_built() {
    let sim = Sim::builder(LOCKET).release(&["nix"]).start().await;
    let held: Built = sim.declaration().hosts[&GUEST]
        .system
        .clone()
        .expect("guest's system");
    let control = sim.nix().change(&LAPTOP);
    sim.declare(|declaration| {
        let cloud = declaration
            .hosts
            .get_mut(&CLOUD)
            .expect("cloud is declared");
        cloud.system = Some(held.clone());
        let laptop = declaration
            .hosts
            .get_mut(&LAPTOP)
            .expect("laptop is declared");
        laptop.system = Some(control.clone());
    })
    .await;
    sim.until(async || {
        let stages = progress(&sim.events::<Build>().await, &control.derivation.path, 2);
        ended(&stages).then_some(())
    })
    .await;
    assert_eq!(realised(&sim, &GUEST, &held.derivation.path), 0);
    assert_eq!(
        progress(&sim.events::<Build>().await, &held.derivation.path, 2),
        []
    );
}
