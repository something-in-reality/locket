//! Switching: `nixos` and `nix-darwin` switch a host to the system the declaration specifies and
//! publish each stage on `locket.switch.v4`. A switch in place runs under the rollback timer.

use std::assert_matches;
use std::time::Duration;

use schema::declaration::{Envelope, FORMAT};
use schema::kernel::{Declare, State};
use schema::native;
use schema::nix::Stage::{Confirming, Done, Fetching, Rebooting, Switching};
use schema::nix::{Stage, Switch, SwitchError};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE};
use schema::{Event as _, Name};
use tests::{Exit, FAILURE, Op, Refusal, Sim, Verb, each_seed, locket};

/// The confirm timeout configured in `nixos`'s `component.toml`.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(600);

/// A Linux kernel other than the one the stand-in's systems boot, so a switch to a system with it
/// reboots.
const NEW_LINUX: &str = "c-linux-7.3.7";

/// Returns `locket deploy --yes`.
fn deploy() -> Verb {
    Verb::Deploy {
        locket: None,
        yes: true,
    }
}

/// Changes a module of `host` and deploys. Returns how the deploy ended and, once it has ended,
/// `host`'s switch to the signed declaration.
async fn switch(sim: &Sim, host: &Name) -> (Result<Exit, Refusal>, Switch) {
    sim.nix().change(host);
    let deployed = sim.run(deploy()).await;
    let switch = sim.ended::<Switch>(host, sim.declaration().serial).await;
    (deployed.exit, switch)
}

/// Returns each stage published for `host`'s switch to `serial`, in order.
async fn stages(sim: &Sim, host: &Name, serial: u64) -> Vec<Stage> {
    let records = sim.records(&Switch::TOPIC).await.into_iter();
    let switches = records.filter_map(|record| record.decode::<Switch>().ok()?.value);
    let switches = switches.filter(|switch| switch.host == *host && switch.serial == serial);
    switches.map(|switch| switch.stage).collect()
}

#[test]
fn a_kernel_installs_a_declaration_whose_format_it_cannot_read_through_the_system_its_envelope_names()
 {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let first = sim.declaration().systems()[&GUEST].clone();
        sim.nix().change(&GUEST);
        sim.deploy().await;
        let running = sim.declaration();
        let mut systems = running.systems();
        systems.insert(GUEST, first.clone());
        let body = b"a declaration of the next format".to_vec();
        let locket = schema::test::root(sim.seed()).child(&schema::test::LOCKET);
        let format = FORMAT + 1;
        let envelope = Envelope::sign(running.serial + 1, systems, format, &body, &locket);
        let next = Declare { envelope, body };
        sim.operator().publish(&next).await.expect("published");
        let guest = sim.host(&GUEST);
        let installed = async || (guest.machine().state().current == first.path).then_some(());
        sim.until(installed).await;
        assert_eq!(guest.serial(), Some(running.serial));
        let unread = State::Failed(format!("unsupported declaration format {format}"));
        let failed = async || {
            let status = sim.status(&GUEST).await?;
            (status.components.get(&Name::from_static(native::KERNEL)) == Some(&unread))
                .then_some(())
        };
        sim.until(failed).await;
    });
}

#[test]
fn a_switch_is_published_at_each_stage() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let started = guest.ops();
        let (deployed, switch) = switch(&sim, &GUEST).await;
        assert_matches!(deployed, Ok(Exit::Converged));
        let new = switch.system.clone().expect("a system");
        let stages = stages(&sim, &GUEST, switch.serial).await;
        assert_eq!(stages, [Fetching, Switching, Confirming, Done(Ok(()))]);
        let ops = [
            Op::Armed(CONFIRM_TIMEOUT),
            Op::Activated(new.clone()),
            Op::Disarmed,
            Op::Profile(new.clone()),
            Op::Installed(new),
        ];
        assert_eq!(guest.ops(), [started, ops.to_vec()].concat());
    });
}

#[test]
fn an_unconfirmed_switch_reverts_by_itself() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let old = guest.state().current;
        guest.hold();
        sim.nix().change(&GUEST);
        let reverts = async {
            sim.until(async || guest.state().activating).await;
            sim.partition(&GUEST, &CLOUD);
            guest.finish();
            let reverted = Op::Reverted(old.clone());
            sim.until(async || guest.ops().contains(&reverted).then_some(()))
                .await;
            sim.heal(&GUEST, &CLOUD);
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), reverts);
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        assert_eq!(switch.stage, Done(Err(SwitchError::Unconfirmed)));
        assert_eq!(guest.state().current, old);
    });
}

#[test]
fn a_failed_activation_reports_its_logs_last_lines() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let old = guest.state().current;
        guest.fail();
        let (deployed, switch) = switch(&sim, &GUEST).await;
        assert_matches!(deployed, Ok(Exit::Failed));
        let failed = SwitchError::Activation {
            result: FAILURE.to_owned(),
        };
        assert_eq!(switch.stage, Done(Err(failed)));
        assert_eq!(guest.state().current, old);
    });
}

#[test]
fn a_system_changing_linux_reboots_and_confirms() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let (from, started) = (guest.state().boot_id, guest.ops());
        let new = sim.nix().change(&GUEST);
        sim.nix().kernel(&new.path, NEW_LINUX);
        sim.deploy().await;
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        assert_eq!(switch.stage, Done(Ok(())));
        let stages = stages(&sim, &GUEST, switch.serial).await;
        let rebooting = Rebooting { boot_id: from };
        assert_eq!(stages, [Fetching, rebooting, Confirming, Done(Ok(()))]);
        let ops = [
            Op::Profile(new.path.clone()),
            Op::Installed(new.path),
            Op::Rebooted,
        ];
        assert_eq!(guest.ops(), [started, ops.to_vec()].concat());
    });
}

#[test]
fn a_counted_boot_is_confirmed_by_its_file() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let new = sim.nix().change(&GUEST);
        sim.nix().kernel(&new.path, NEW_LINUX);
        sim.deploy().await;
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        assert_eq!(switch.stage, Done(Ok(())));
        assert!(guest.state().confirmed);
        guest.boot().await;
        assert!(!guest.state().confirmed);
        assert_eq!(guest.state().current, new.path);
    });
}

#[test]
fn a_boot_that_fails_falls_back_and_is_published() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let old = guest.state().current;
        guest.fail_boots();
        let new = sim.nix().change(&GUEST);
        sim.nix().kernel(&new.path, NEW_LINUX);
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        let fell_back = SwitchError::Runs {
            current: old.clone(),
        };
        assert_eq!(switch.stage, Done(Err(fell_back)));
        let state = guest.state();
        assert_eq!((state.current, state.profile), (old.clone(), old));
    });
}

#[test]
fn a_host_already_running_its_system_switches_without_activating() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let guest = sim.host(&GUEST).machine();
        let started = guest.ops();
        sim.nix().change(&CLOUD);
        sim.deploy().await;
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        assert_eq!(switch.stage, Done(Ok(())));
        assert_eq!(guest.ops(), started);
    });
}

#[test]
fn a_restarted_nixos_resumes_its_switch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let host = sim.host(&GUEST);
        let guest = host.machine();
        guest.hold();
        let new = sim.nix().change(&GUEST);
        let restarted = async {
            sim.until(async || guest.state().activating).await;
            host.reboot().await;
            guest.finish();
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), restarted);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        assert_eq!(switch.stage, Done(Ok(())));
        let activated = guest.ops().into_iter();
        let activated = activated.filter(|op| *op == Op::Activated(new.path.clone()));
        assert_eq!(activated.count(), 1);
    });
}

#[test]
fn a_mac_switches_with_no_rollback_timer() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let (deployed, switch) = switch(&sim, &LAPTOP).await;
        assert_matches!(deployed, Ok(Exit::Converged));
        assert_eq!(switch.stage, Done(Ok(())));
        let ops = sim.host(&LAPTOP).machine().ops();
        assert!(!ops.iter().any(|op| matches!(op, Op::Armed(_))), "{ops:?}");
    });
}

#[test]
fn a_host_with_no_system_fetches_its_apps_and_runs_its_image() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let cloud = sim.host(&CLOUD);
        let image = cloud.machine().state().current;
        let serial = sim.declaration().serial + 1;
        let systemless = sim.unstated(|declaration| {
            declaration.serial = serial;
            let host = declaration.hosts.get_mut(&CLOUD).expect("cloud");
            host.system = None;
        });
        sim.operator()
            .publish(&systemless)
            .await
            .expect("published");
        let switch = sim.ended::<Switch>(&CLOUD, serial).await;
        assert_eq!((switch.system, switch.stage), (None, Done(Ok(()))));
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built();
        let site = site.expect("the site is built");
        assert!(sim.nix().holds(&CLOUD, &site.path));
        assert_eq!(cloud.machine().state().current, image);
    });
}

#[test]
fn a_builders_refusal_ends_the_switch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let new = sim.nix().change(&GUEST);
        sim.nix().fail(&new.derivation.path);
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        let switch = sim.ended::<Switch>(&GUEST, sim.declaration().serial).await;
        assert_matches!(switch.stage, Done(Err(SwitchError::Rejected(_))));
    });
}

#[test]
fn an_unreached_builder_leaves_the_switch_fetching() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.partition(&CLOUD, &GUEST);
        sim.nix().change(&CLOUD);
        let serial = sim.declaration().serial + 1;
        let fetching = async {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let fetching = stages(&sim, &CLOUD, serial).await;
            sim.heal(&CLOUD, &GUEST);
            fetching
        };
        let (deployed, fetching) = tokio::join!(sim.run(deploy()), fetching);
        assert_eq!(fetching, [Fetching]);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let switch = sim.ended::<Switch>(&CLOUD, serial).await;
        assert_eq!(switch.stage, Done(Ok(())));
    });
}
