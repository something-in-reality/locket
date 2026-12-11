//! Switching: `nixos` and `nix-darwin` bring a host to the system the declaration states, each
//! stage published on `locket:switch`, a switch in place tried under the rollback timer.

use std::assert_matches;
use std::time::Duration;

use locket_test::{LOCKET, Op, Sim, seeds};
use schema::nix::Stage::{Confirming, Done, Fetching, Rebooting, Switching};
use schema::nix::{Stage, SwitchError};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE};

/// The confirm timeout `nixos`'s `component.toml` states.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(600);

/// Starts the canonical locket whose release is what switches a host and what builds its system.
async fn switching() -> Sim {
    Sim::builder(LOCKET)
        .release(&["nix", "nixos", "nix-darwin"])
        .start()
        .await
}

#[tokio::test(start_paused = true)]
async fn a_switch_is_published_at_each_stage() {
    let sim = switching().await;
    let switch = sim.switch(&GUEST).await;
    let new = switch.system.clone().expect("a system");
    let stages = sim.stages(&GUEST, switch.serial).await;
    assert_eq!(stages, [Fetching, Switching, Confirming, Done(Ok(()))]);
    let ops = [
        Op::Armed(CONFIRM_TIMEOUT),
        Op::Activated(new.clone()),
        Op::Disarmed,
        Op::Profile(new.clone()),
        Op::Installed(new),
    ];
    assert_eq!(sim.machine(&GUEST).ops(), ops);
}

#[tokio::test(start_paused = true)]
async fn an_unconfirmed_switch_reverts_by_itself() {
    let sim = switching().await;
    let guest = sim.machine(&GUEST);
    let old = guest.state().current;
    guest.hold();
    let new = sim.nix().change(&GUEST);
    sim.declare(|declaration| declaration.hosts.get_mut(&GUEST).expect("guest").system = Some(new))
        .await;
    sim.until(async || guest.state().activating).await;
    sim.partition(&GUEST, &CLOUD);
    guest.finish();
    let reverted = Op::Reverted(old.clone());
    sim.until(async || guest.ops().contains(&reverted).then_some(()))
        .await;
    sim.heal(&GUEST, &CLOUD);
    let switch = sim.switched(&GUEST, sim.declaration().serial).await;
    assert_eq!(switch.stage, Done(Err(SwitchError::Unconfirmed)));
    assert_eq!(guest.state().current, old);
}

#[tokio::test(start_paused = true)]
async fn a_failed_activation_is_published_with_its_result() {
    let sim = switching().await;
    let guest = sim.machine(&GUEST);
    let old = guest.state().current;
    guest.fail();
    let switch = sim.switch(&GUEST).await;
    assert_matches!(switch.stage, Done(Err(SwitchError::Activation { .. })));
    assert_eq!(guest.state().current, old);
}

#[tokio::test(start_paused = true)]
async fn a_system_changing_linux_reboots_and_confirms() {
    let sim = switching().await;
    let guest = sim.machine(&GUEST);
    let from = guest.state().boot_id;
    let new = sim.nix().change(&GUEST);
    sim.nix().kernel(&new.path, "c-linux-7.3.7");
    let path = new.path.clone();
    sim.declare(|declaration| declaration.hosts.get_mut(&GUEST).expect("guest").system = Some(new))
        .await;
    let switch = sim.switched(&GUEST, sim.declaration().serial).await;
    assert_eq!(switch.stage, Done(Ok(())));
    let stages = sim.stages(&GUEST, switch.serial).await;
    let rebooting = Rebooting { boot_id: from };
    assert_eq!(stages, [Fetching, rebooting, Confirming, Done(Ok(()))]);
    let ops = [
        Op::Profile(path.clone()),
        Op::Installed(path),
        Op::Rebooted,
        Op::Confirmed,
    ];
    assert_eq!(guest.ops(), ops);
}

#[tokio::test(start_paused = true)]
async fn a_boot_that_fails_falls_back_and_is_published() {
    let sim = switching().await;
    let guest = sim.machine(&GUEST);
    let old = guest.state().current;
    guest.fail_boots();
    let new = sim.nix().change(&GUEST);
    sim.nix().kernel(&new.path, "c-linux-7.3.7");
    sim.declare(|declaration| declaration.hosts.get_mut(&GUEST).expect("guest").system = Some(new))
        .await;
    let switch = sim.switched(&GUEST, sim.declaration().serial).await;
    assert_eq!(
        switch.stage,
        Done(Err(SwitchError::Runs {
            current: old.clone()
        }))
    );
    let state = guest.state();
    assert_eq!((state.current, state.profile), (old.clone(), old));
}

#[tokio::test(start_paused = true)]
async fn a_host_already_running_its_system_switches_without_activating() {
    let sim = switching().await;
    sim.declare(|_| ()).await;
    let switch = sim.switched(&GUEST, sim.declaration().serial).await;
    assert_eq!(switch.stage, Done(Ok(())));
    assert_eq!(sim.machine(&GUEST).ops(), []);
}

#[tokio::test(start_paused = true)]
async fn a_restarted_nixos_resumes_its_switch() {
    let sim = switching().await;
    let guest = sim.machine(&GUEST);
    guest.hold();
    let new = sim.nix().change(&GUEST);
    let path = new.path.clone();
    sim.declare(|declaration| declaration.hosts.get_mut(&GUEST).expect("guest").system = Some(new))
        .await;
    sim.until(async || guest.state().activating).await;
    sim.reboot(&GUEST).await;
    guest.finish();
    let switch = sim.switched(&GUEST, sim.declaration().serial).await;
    assert_eq!(switch.stage, Done(Ok(())));
    let activated = guest
        .ops()
        .into_iter()
        .filter(|op| *op == Op::Activated(path.clone()));
    assert_eq!(activated.count(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_mac_switches_with_no_rollback_timer() {
    let sim = switching().await;
    let switch = sim.switch(&LAPTOP).await;
    assert_eq!(switch.stage, Done(Ok(())));
    let ops = sim.machine(&LAPTOP).ops();
    assert!(!ops.iter().any(|op| matches!(op, Op::Armed(_))), "{ops:?}");
}

#[tokio::test(start_paused = true)]
async fn a_host_with_no_system_fetches_its_apps_and_runs_its_image() {
    let sim = switching().await;
    let image = sim.machine(&CLOUD).state().current;
    sim.declare(|declaration| declaration.hosts.get_mut(&CLOUD).expect("cloud").system = None)
        .await;
    let switch = sim.switched(&CLOUD, sim.declaration().serial).await;
    assert_eq!((switch.system, switch.stage), (None, Done(Ok(()))));
    let declaration = sim.declaration();
    let site = declaration.components[&SITE]
        .built()
        .expect("the site is built");
    assert!(sim.nix().holds(&CLOUD, &site.path));
    assert_eq!(sim.machine(&CLOUD).state().current, image);
}

#[tokio::test(start_paused = true)]
async fn a_builders_refusal_ends_the_switch() {
    let sim = switching().await;
    let new = sim.nix().change(&GUEST);
    sim.nix().fail(&new.derivation.path);
    sim.declare(|declaration| declaration.hosts.get_mut(&GUEST).expect("guest").system = Some(new))
        .await;
    let switch = sim.switched(&GUEST, sim.declaration().serial).await;
    assert_matches!(switch.stage, Done(Err(SwitchError::Rejected(_))));
}

#[tokio::test(start_paused = true)]
async fn an_unreached_builder_leaves_the_switch_fetching() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET)
            .seed(seed)
            .release(&["nix", "nixos", "nix-darwin"])
            .start()
            .await;
        sim.partition(&CLOUD, &GUEST);
        let new = sim.nix().change(&CLOUD);
        sim.declare(|declaration| {
            declaration.hosts.get_mut(&CLOUD).expect("cloud").system = Some(new);
        })
        .await;
        let serial = sim.declaration().serial;
        tokio::time::sleep(Duration::from_secs(60)).await;
        let stages: Vec<Stage> = sim.stages(&CLOUD, serial).await;
        assert_eq!(stages, [Fetching]);
        sim.heal(&CLOUD, &GUEST);
        assert_eq!(sim.switched(&CLOUD, serial).await.stage, Done(Ok(())));
    }
}
