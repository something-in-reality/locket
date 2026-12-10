//! `nixos` and `nix-darwin` on the canonical locket, each test named as the rule it states.
//!
//! `guest` is the NixOS host switched and `laptop` the Mac; `nix`, which exports
//! `locket:nix/store`, builds on both, and a host's machine is the stand-in the switch's programs
//! act on.

use std::assert_matches;
use std::time::Duration;

use locket_test::{LOCKET, Op, QUIET, Sim};
use schema::Name;
use schema::nix::{Stage, Switch};
use schema::test::{GUEST, LAPTOP};

/// The trial's period: `nixos`'s setting `confirm-timeout`.
const TRIAL: Duration = Duration::from_mins(10);

/// Returns the stages of `host`'s switches of `serial`, in order.
fn history(switches: &[Switch], host: &Name, serial: u64) -> Vec<Stage> {
    let of = switches
        .iter()
        .filter(|switch| switch.host == *host && switch.serial == serial);
    of.map(|switch| switch.stage.clone()).collect()
}

/// Returns whether a switch that ran `stages` ended.
fn ended(stages: &[Stage]) -> bool {
    matches!(stages.last(), Some(Stage::Done(_)))
}

#[tokio::test(start_paused = true)]
async fn a_host_told_a_new_system_fetches_switches_confirms_and_publishes_each_stage_and_the_system_it_runs()
 {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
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
            let stages = history(&sim.events::<Switch>().await, &GUEST, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_eq!(
        stages,
        [
            Stage::Fetching,
            Stage::Switching,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    let state = guest.state();
    assert_eq!(
        (state.current, state.profile),
        (new.path.clone(), new.path.clone())
    );
    let published = sim.newest::<Switch>(&GUEST).await.expect("a switch");
    assert_eq!(published.system, Some(new.path.clone()));
    let ops = [
        Op::Armed(TRIAL),
        Op::Activated(new.path.clone()),
        Op::Disarmed,
        Op::Profile(new.path.clone()),
        Op::Installed(new.path),
    ];
    assert_eq!(guest.ops(), ops);
}

#[tokio::test(start_paused = true)]
async fn a_host_that_already_runs_the_declared_system_publishes_that_it_runs_it_once_a_serial_and_changes_nothing()
 {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos", "nix-darwin"])
        .start()
        .await;
    sim.declare(|_| ()).await;
    for host in [GUEST, LAPTOP] {
        for serial in [1, 2] {
            let stages = sim
                .until(async || {
                    let stages = history(&sim.events::<Switch>().await, &host, serial);
                    ended(&stages).then_some(stages)
                })
                .await;
            assert_eq!(
                stages,
                [Stage::Fetching, Stage::Done(Ok(()))],
                "{host} at {serial}"
            );
        }
        assert_eq!(sim.machine(&host).ops(), []);
    }
    sim.hand(sim.sign(&sim.declaration())).await;
    tokio::time::advance(QUIET).await;
    let switches = sim.events::<Switch>().await;
    assert_eq!(history(&switches, &GUEST, 2).len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_declaration_the_locket_s_key_did_not_sign_switches_no_host() {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
    let new = sim.nix().change(&GUEST);
    let mut forged = sim.declaration();
    forged.serial += 1;
    let host = forged.hosts.get_mut(&GUEST).expect("guest is declared");
    host.system = Some(new.clone());
    sim.hand(sim.forge(&forged)).await;
    tokio::time::advance(QUIET).await;
    let switches = sim.events::<Switch>().await;
    assert_eq!(history(&switches, &GUEST, forged.serial), []);
    assert_eq!(guest.ops(), []);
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
            let stages = history(&sim.events::<Switch>().await, &GUEST, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_eq!(stages.last(), Some(&Stage::Done(Ok(()))));
    assert_eq!(guest.state().current, new.path);
}

#[tokio::test(start_paused = true)]
async fn a_switch_whose_activation_fails_publishes_why_and_the_host_runs_the_system_it_ran() {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
    let old = guest.state().current;
    guest.fail();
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
            let stages = history(&sim.events::<Switch>().await, &GUEST, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_matches!(
        &stages[..],
        [Stage::Fetching, Stage::Switching, Stage::Done(Err(_))]
    );
    let state = guest.state();
    assert_eq!((state.current, state.profile), (old.clone(), old.clone()));
    assert_eq!(guest.ops(), [Op::Armed(TRIAL), Op::Reverted(old)]);
}

#[tokio::test(start_paused = true)]
async fn a_system_that_changes_the_kernel_or_a_filesystem_is_booted_into_and_its_counted_boot_confirmed_once_the_log_acknowledges_it()
 {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
    let from = guest.state().boot_id;
    let new = sim.nix().change(&GUEST);
    sim.nix().kernel(&new.path, "c-linux-7.3.7");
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
            let stages = history(&sim.events::<Switch>().await, &GUEST, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    let rebooting = Stage::Rebooting { boot_id: from };
    assert_eq!(
        stages,
        [
            Stage::Fetching,
            rebooting,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    let state = guest.state();
    assert!(state.confirmed);
    assert_eq!(
        (state.current, state.profile),
        (new.path.clone(), new.path.clone())
    );
    let ops = [
        Op::Profile(new.path.clone()),
        Op::Installed(new.path),
        Op::Rebooted,
        Op::Confirmed,
    ];
    assert_eq!(guest.ops(), ops);
}

#[tokio::test(start_paused = true)]
#[ignore = "the machine's fall_back keeps the system the host booted, and its reboot cannot be intercepted"]
async fn a_host_whose_counted_boot_fell_back_sets_its_profile_back_publishes_the_failure_once_and_does_not_reboot_again()
 {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
    let old = guest.state().current;
    let from = guest.state().boot_id;
    let new = sim.nix().change(&GUEST);
    sim.nix().kernel(&new.path, "c-linux-7.3.7");
    sim.declare(|declaration| {
        let host = declaration
            .hosts
            .get_mut(&GUEST)
            .expect("guest is declared");
        host.system = Some(new.clone());
    })
    .await;
    sim.until(async || guest.ops().contains(&Op::Rebooted).then_some(()))
        .await;
    guest.fall_back().await;
    let stages = sim
        .until(async || {
            let stages = history(&sim.events::<Switch>().await, &GUEST, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    let rebooting = Stage::Rebooting { boot_id: from };
    assert_matches!(&stages[..], [Stage::Fetching, _, Stage::Done(Err(_))]);
    assert_eq!(stages[1], rebooting);
    tokio::time::advance(QUIET).await;
    let switches = sim.events::<Switch>().await;
    assert_eq!(history(&switches, &GUEST, 2).len(), 3);
    let state = guest.state();
    assert_eq!((state.current, state.profile), (old.clone(), old.clone()));
    assert!(!state.confirmed);
    let ops = [
        Op::Profile(new.path.clone()),
        Op::Installed(new.path),
        Op::Rebooted,
        Op::Profile(old.clone()),
        Op::Installed(old),
    ];
    assert_eq!(guest.ops(), ops);
}

#[tokio::test(start_paused = true)]
async fn a_counted_boot_of_the_system_a_host_was_switched_to_in_place_is_confirmed_once_the_log_is_read()
 {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
    guest.boot().await;
    sim.until(async || guest.state().confirmed.then_some(()))
        .await;
    assert_eq!(guest.ops(), [Op::Confirmed]);
}

#[tokio::test(start_paused = true)]
async fn a_component_restarted_while_the_trial_runs_resumes_and_confirms_and_does_not_switch_twice()
{
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nixos"])
        .start()
        .await;
    let guest = sim.machine(&GUEST);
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
    sim.declare(|declaration| {
        let nixos = declaration
            .components
            .get_mut("nixos")
            .expect("nixos is placed");
        nixos.memory += 1 << 20;
    })
    .await;
    tokio::time::advance(Duration::from_secs(1)).await;
    guest.finish();
    let stages = sim
        .until(async || {
            let stages = history(&sim.events::<Switch>().await, &GUEST, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_eq!(
        stages,
        [
            Stage::Fetching,
            Stage::Switching,
            Stage::Confirming,
            Stage::Done(Ok(()))
        ]
    );
    let state = guest.state();
    assert_eq!(
        (state.current, state.profile),
        (new.path.clone(), new.path.clone())
    );
    let ops = [
        Op::Armed(TRIAL),
        Op::Activated(new.path.clone()),
        Op::Disarmed,
        Op::Profile(new.path.clone()),
        Op::Installed(new.path),
    ];
    assert_eq!(guest.ops(), ops);
}

#[tokio::test(start_paused = true)]
async fn nix_darwin_fetches_sets_the_profile_activates_and_publishes_the_outcome() {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nix-darwin"])
        .start()
        .await;
    let laptop = sim.machine(&LAPTOP);
    let new = sim.nix().change(&LAPTOP);
    sim.declare(|declaration| {
        let host = declaration
            .hosts
            .get_mut(&LAPTOP)
            .expect("laptop is declared");
        host.system = Some(new.clone());
    })
    .await;
    let stages = sim
        .until(async || {
            let stages = history(&sim.events::<Switch>().await, &LAPTOP, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_eq!(
        stages,
        [Stage::Fetching, Stage::Switching, Stage::Done(Ok(()))]
    );
    let state = laptop.state();
    assert_eq!(
        (state.current, state.profile),
        (new.path.clone(), new.path.clone())
    );
    assert_eq!(
        laptop.ops(),
        [Op::Profile(new.path.clone()), Op::Activated(new.path)]
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_activation_of_nix_darwin_is_published() {
    let sim = Sim::builder(LOCKET)
        .release(&["nix", "nix-darwin"])
        .start()
        .await;
    let laptop = sim.machine(&LAPTOP);
    let old = laptop.state().current;
    laptop.fail();
    let new = sim.nix().change(&LAPTOP);
    sim.declare(|declaration| {
        let host = declaration
            .hosts
            .get_mut(&LAPTOP)
            .expect("laptop is declared");
        host.system = Some(new.clone());
    })
    .await;
    let stages = sim
        .until(async || {
            let stages = history(&sim.events::<Switch>().await, &LAPTOP, 2);
            ended(&stages).then_some(stages)
        })
        .await;
    assert_matches!(
        &stages[..],
        [Stage::Fetching, Stage::Switching, Stage::Done(Err(_))]
    );
    assert_eq!(laptop.state().current, old);
}
