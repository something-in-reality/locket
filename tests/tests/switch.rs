//! Switching: `nixos` and `nix-darwin` switch a host to the system that the declaration names. A
//! switch in place runs under the rollback timer, and is kept once another host answers this one.

use std::assert_matches;
use std::time::Duration;

use schema::declaration::{Declaration, Signed};
use schema::kernel::{Declare, State};
use schema::native;
use schema::test::{CLOUD, GUEST, LAPTOP};
use tests::{Exit, FAILURE, Op, Sim, deploy, each_seed, locket, newer, switch};

/// The confirm timeout configured in `nixos`'s `component.toml`.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(600);

#[test]
fn a_host_keeps_its_switch_while_the_databases_host_is_down() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let started = guest.ops();
        let new = sim.change(&GUEST).path;
        sim.nix().hold();
        let cut = async {
            sim.until(async || (sim.nix().waiting() > 0).then_some(()))
                .await;
            sim.host(&CLOUD).stop().await;
            sim.nix().release();
            tokio::time::sleep(CONFIRM_TIMEOUT + Duration::from_secs(60)).await;
            let ops = [
                Op::Armed(CONFIRM_TIMEOUT),
                Op::Activated(new.clone()),
                Op::Disarmed,
                Op::Profile(new.clone()),
                Op::Installed(new.clone()),
            ];
            assert_eq!(guest.ops(), [started, ops.to_vec()].concat());
            sim.host(&CLOUD).start().await;
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), cut);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let switched = sim.switched(&GUEST, sim.declaration().serial).await;
        assert_eq!(switched.map(|systems| systems.runs), Ok(new));
    });
}

#[test]
fn a_switch_after_which_no_other_host_answers_reverts_by_itself() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let old = guest.state().current;
        guest.hold();
        sim.change(&GUEST);
        let reverts = async {
            sim.until(async || guest.state().activating).await;
            for other in [CLOUD, LAPTOP] {
                sim.partition(&GUEST, &other);
            }
            guest.finish().expect("the activation ends");
            let reverted = Op::Reverted(old.clone());
            sim.until(async || guest.ops().contains(&reverted).then_some(()))
                .await;
            for other in [CLOUD, LAPTOP] {
                sim.heal(&GUEST, &other);
            }
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), reverts);
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let switched = sim.switched(&GUEST, sim.declaration().serial).await;
        assert_matches!(switched, Err(why) if why.contains("not confirmed"));
        assert_eq!(guest.state().current, old);
    });
}

#[test]
fn a_kernel_installs_a_declaration_whose_format_it_cannot_read_through_the_system_its_envelope_names()
 {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let first = sim.declaration().systems()[&GUEST].clone();
        sim.change(&GUEST);
        sim.deploy().await;
        let running = sim.declaration();
        let newer = Declaration {
            serial: running.serial + 1,
            ..running.clone()
        };
        let mut next = Signed::draft(&newer, None);
        next.envelope.systems.insert(GUEST, first.clone());
        next.envelope.format += 1;
        let format = next.envelope.format;
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        next.envelope = next.envelope.sign(None, &locket);
        sim.hand(Declare {
            declarations: vec![next],
        })
        .await;
        let guest = sim.host(&GUEST);
        let installed = async || (guest.machine().state().current == first.path).then_some(());
        sim.until(installed).await;
        assert_eq!(guest.serial(), Some(running.serial));
        let unread = State::Failed(format!("unsupported declaration format {format}"));
        let failed = async || {
            let status = sim.status(&GUEST).await?;
            (status.components.get(&native::KERNEL) == Some(&unread)).then_some(())
        };
        sim.until(failed).await;
    });
}

#[test]
fn a_failed_activation_is_reverted_and_refused_with_its_last_lines() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let old = guest.state().current;
        guest.fail();
        let (deployed, switched) = switch(&sim, &GUEST).await;
        assert_matches!(deployed, Ok(Exit::Failed));
        assert_matches!(switched, Err(why) if why.contains(FAILURE));
        assert_eq!(guest.state().current, old);
    });
}

#[test]
fn a_host_that_lost_its_disk_takes_the_system_that_it_had_given_up() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST);
        guest.machine().fail();
        assert_matches!(switch(&sim, &GUEST).await, (Ok(Exit::Failed), Err(_)));
        guest.lose().await;
        sim.deploy().await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&GUEST].system.as_ref();
        let switched = sim.switched(&GUEST, declaration.serial).await;
        let runs = switched.map(|systems| systems.runs);
        assert_eq!(runs.as_ref(), Ok(&system.expect("a system").path));
    });
}

#[test]
fn a_system_changing_linux_is_booted_into_and_the_boot_confirmed() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let started = guest.ops();
        let new = sim.change(&GUEST).path;
        sim.nix().boot(&new, newer());
        sim.deploy().await;
        let switched = sim.switched(&GUEST, sim.declaration().serial).await;
        assert_eq!(switched.map(|systems| systems.runs), Ok(new.clone()));
        assert!(guest.state().confirmed);
        let ops = [Op::Profile(new.clone()), Op::Installed(new), Op::Rebooted];
        assert_eq!(guest.ops(), [started, ops.to_vec()].concat());
    });
}

#[test]
fn a_boot_that_fails_falls_back_and_the_system_is_refused() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let old = guest.state().current;
        guest.fail_boots();
        let new = sim.change(&GUEST);
        sim.nix().boot(&new.path, newer());
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let switched = sim.switched(&GUEST, sim.declaration().serial).await;
        assert_matches!(switched, Err(why) if why.contains(old.as_str()));
        let state = guest.state();
        assert_eq!((state.current, state.profile), (old.clone(), old));
    });
}

#[test]
fn a_restarted_nixos_resumes_its_switch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let host = sim.host(&GUEST);
        let guest = host.machine();
        guest.hold();
        let new = sim.change(&GUEST).path;
        let restarted = async {
            sim.until(async || guest.state().activating).await;
            host.reboot().await;
            guest.finish().expect("the activation ends");
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), restarted);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let activated = guest.ops().into_iter();
        let activated = activated.filter(|op| *op == Op::Activated(new.clone()));
        assert_eq!(activated.count(), 1);
    });
}

#[test]
fn a_mac_switches_with_no_rollback_timer() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let (deployed, switched) = switch(&sim, &LAPTOP).await;
        assert_matches!((deployed, switched), (Ok(Exit::Converged), Ok(_)));
        let ops = sim.host(&LAPTOP).machine().ops();
        assert!(!ops.iter().any(|op| matches!(op, Op::Armed(_))), "{ops:?}");
    });
}
