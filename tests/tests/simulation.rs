//! A person's locket deployed and run on the simulation, under faults, each scenario run for each
//! seed of `LOCKET_SEEDS` and named as the rule it states.
//!
//! Each scenario ends with the same checks: every host runs the newest declaration, `locket
//! status` exits converged and shows it, and every append the ledger had acknowledged is in the
//! log once, in order.

use std::assert_matches;
use std::path::Path;

use locket_test::vendors::ADDRESS;
use locket_test::{Consent, Exit, Shown, Sim, expect, seeds};
use schema::Name;
use schema::certificate::{self, Certificate};
use schema::declaration::Signed;
use schema::kernel::{Diagnostic, State};
use schema::test::{CLOUD, GUEST, HOSTNAME, LAPTOP, SITE};

/// The host that builds nothing.
const YORK: Name = Name::from_static("york");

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

/// The canonical locket with the host `york`, which builds nothing and keeps no log.
const WITH_YORK: &str = r#"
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

[hosts.york]
platform = "aarch64-linux"
roles = []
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

/// The same locket with every host a host of the log.
const REPLICATED: &str = r#"
[locket]
name = "test"

[hosts.laptop]
platform = "aarch64-darwin"
roles = ["log", "builder"]
modules = ["base"]
users = []

[hosts.guest]
platform = "aarch64-linux"
roles = ["log", "builder"]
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

/// Runs `deploy --yes` of the locket's files in `files` from the state directory `state`.
async fn deploy_from(sim: &Sim, files: &Path, state: &str) -> Shown {
    let mut out = Vec::new();
    let root = schema::test::root(sim.seed());
    let within = locket_cli::Within::Named(files.to_owned());
    let deploy = locket_cli::deploy(
        &root,
        &within,
        None,
        sim.command(state),
        Consent::Yes,
        &mut out,
    );
    let exit = deploy
        .await
        .map_err(|error| error.downcast::<locket_cli::Refusal>().expect("a refusal"));
    let text = anstream::adapter::strip_str(&String::from_utf8_lossy(&out)).to_string();
    Shown { exit, text }
}

/// Copies the directory `from` to `to`.
fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("the directory is made");
    for entry in std::fs::read_dir(from)
        .expect("the directory reads")
        .flatten()
    {
        let (path, target) = (entry.path(), to.join(entry.file_name()));
        if path.is_dir() {
            copy(&path, &target);
        } else {
            std::fs::copy(&path, &target).expect("the file is copied");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_deploy_makes_the_cloud_machine_builds_and_switches_every_host_and_serves_the_name()
{
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let ledger = sim.ledger();
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let declaration = sim.declaration();
        assert_eq!(declaration.serial, 1);
        assert_eq!(
            sim.events::<Signed>().await.len(),
            1,
            "one declaration, stated before the build"
        );
        for host in [LAPTOP, GUEST, CLOUD] {
            let system = declaration.hosts[&host].system.clone().expect("a system");
            assert_eq!(
                sim.machine(&host).state().current,
                system.path,
                "{host} switched"
            );
        }
        let site = declaration.components[&SITE]
            .built()
            .expect("the app is built");
        let built = sim.nix().builds();
        assert!(
            built
                .iter()
                .any(|(_, derivation)| *derivation == site.derivation.path)
        );
        let pointed = sim
            .cloudflare()
            .records
            .iter()
            .any(|record| record["name"] == HOSTNAME && record["content"] == ADDRESS);
        assert!(pointed, "the name points at the machine's address");
        let key = certificate::Key {
            host: CLOUD,
            name: HOSTNAME.to_owned(),
        };
        let held: Certificate = sim
            .until(async || {
                let held = sim.newest::<Certificate>(&key).await?;
                held.chain.is_some().then_some(held)
            })
            .await;
        assert_eq!(held.name, HOSTNAME);
        assert!(!sim.acme().issued().is_empty());
        sim.settled().await;
        sim.held(ledger).await;
        expect![[r#"
            ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
            ✓ guest: 1.0.0, serial 1, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 1, 8 of 8 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
async fn a_deploy_with_a_host_stopped_is_unfinished_and_the_host_started_converges_with_no_command()
{
    for seed in seeds() {
        let sim = Sim::builder(WITH_YORK)
            .seed(seed)
            .undeclared()
            .start()
            .await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        sim.stop(&YORK).await;
        let changed = sim.nix().change(&GUEST);
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Unfinished), "{}", deployed.text);
        assert_eq!(sim.machine(&GUEST).state().current, changed.path);
        sim.start(&YORK).await;
        let serial = sim.declaration().serial;
        sim.until(async || {
            let held = sim.kernel(&YORK).declaration()?;
            (held.serial == serial).then_some(())
        })
        .await;
        sim.settled().await;
        expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 2, 8 of 8 components running
            ✓ york: 1.0.0, serial 2, 7 of 7 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
async fn the_store_host_restarted_during_a_deploy_loses_nothing_acknowledged_and_the_deploy_converges_or_is_unfinished_and_converges_next()
 {
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let ledger = sim.ledger();
        sim.nix().change(&GUEST);
        let faults = sim.faults(&[CLOUD]);
        let deployed = sim.deploy(Consent::Yes).await;
        faults.end().await;
        match deployed.exit {
            Ok(Exit::Converged) => {}
            Ok(Exit::Unfinished) => {
                let next = sim.deploy(Consent::Yes).await;
                assert_matches!(next.exit, Ok(Exit::Converged), "{}", next.text);
            }
            _ => panic!("the deploy ended: {}", deployed.text),
        }
        sim.settled().await;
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
async fn a_host_partitioned_from_the_store_host_keeps_running_what_it_ran_reverts_a_switch_it_cannot_confirm_holds_the_newest_declaration_healed_and_the_next_change_of_its_system_converges_it()
 {
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let guest = sim.machine(&GUEST);
        let before = guest.state().current;
        sim.nix().change(&GUEST);
        guest.hold();
        let partitioned = async {
            sim.until(async || guest.state().activating.map(|_| ()))
                .await;
            sim.partition(&GUEST, &CLOUD);
            guest.finish();
            sim.until(async || (guest.state().current == before).then_some(()))
                .await;
            let status = sim.kernel(&GUEST).status();
            assert!(
                status
                    .components
                    .values()
                    .all(|state| *state == State::Running),
                "the guest runs what it ran"
            );
            sim.heal(&GUEST, &CLOUD);
        };
        let (deployed, ()) = tokio::join!(sim.deploy(Consent::Yes), partitioned);
        assert_matches!(
            deployed.exit,
            Ok(Exit::Unfinished | Exit::Failed),
            "{}",
            deployed.text
        );
        let serial = sim.declaration().serial;
        sim.until(async || {
            let held = sim.kernel(&GUEST).declaration()?;
            (held.serial == serial).then_some(())
        })
        .await;
        assert_eq!(
            guest.state().current,
            before,
            "healed, the guest runs its old system"
        );
        let changed = sim.nix().change(&GUEST);
        let next = sim.deploy(Consent::Yes).await;
        assert_matches!(next.exit, Ok(Exit::Converged), "{}", next.text);
        assert_eq!(guest.state().current, changed.path);
        expect![[r#"
            ✓ cloud: 1.0.0, serial 3, 9 of 9 components running
            ✓ guest: 1.0.0, serial 3, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 3, 8 of 8 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
async fn a_builder_lost_while_it_builds_is_made_again_and_builds_and_the_derivation_is_built_by_it_alone()
 {
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let new = sim.nix().change(&GUEST);
        sim.nix().hold();
        let lost = async {
            sim.until(async || {
                let building = sim.nix().builds();
                building
                    .iter()
                    .any(|(host, built)| *host == GUEST && *built == new.derivation.path)
                    .then_some(())
            })
            .await;
            sim.lose(&GUEST).await;
            sim.nix().release();
        };
        let (deployed, ()) = tokio::join!(sim.deploy(Consent::Yes), lost);
        assert_matches!(
            deployed.exit,
            Ok(Exit::Converged | Exit::Unfinished | Exit::Failed)
        );
        let next = sim.deploy(Consent::Yes).await;
        assert_matches!(next.exit, Ok(Exit::Converged), "{}", next.text);
        let builders: Vec<Name> = sim
            .nix()
            .builds()
            .into_iter()
            .filter(|(_, built)| *built == new.derivation.path)
            .map(|(host, _)| host)
            .collect();
        assert!(builders.iter().all(|host| *host == GUEST), "{builders:?}");
        assert!(sim.nix().holds(&GUEST, &new.path));
        sim.settled().await;
        expect![[r#"
            ✓ cloud: 1.0.0, serial 2, 9 of 9 components running
            ✓ guest: 1.0.0, serial 2, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 2, 8 of 8 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
#[ignore = "a machine made again is never switched: nix-store's `target` is none where the log's newest switch of the host is of the serial"]
async fn the_cloud_machine_made_again_keeps_its_address_and_its_name_s_certificate_is_not_ordered_again()
 {
    for seed in seeds() {
        let sim = Sim::builder(REPLICATED)
            .seed(seed)
            .undeclared()
            .start()
            .await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let issued = sim.acme().issued().len();
        let records = sim.cloudflare().records.clone();
        sim.lose(&CLOUD).await;
        let again = sim.deploy(Consent::Yes).await;
        assert_matches!(again.exit, Ok(Exit::Converged), "{}", again.text);
        assert_eq!(
            sim.cloudflare().records,
            records,
            "the name points at the same address"
        );
        assert_eq!(
            sim.acme().issued().len(),
            issued,
            "no certificate is ordered again"
        );
        sim.settled().await;
        expect![[r#"
            ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
            ✓ guest: 1.0.0, serial 1, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 1, 8 of 8 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
#[ignore = "a log host made again does not take over its share: with the leader stopped, no append is acknowledged by the two left, though the same run with no host lost acknowledges"]
async fn with_three_log_hosts_one_lost_then_the_leader_stopped_a_new_leader_acknowledges_throughout_and_the_lost_host_rejoins_holding_every_event()
 {
    for seed in seeds() {
        let sim = Sim::builder(REPLICATED)
            .seed(seed)
            .undeclared()
            .start()
            .await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let ledger = sim.ledger();
        sim.lose(&GUEST).await;
        let again = sim.deploy(Consent::Yes).await;
        assert_matches!(again.exit, Ok(Exit::Converged), "{}", again.text);
        let serial = sim.declaration().serial;
        sim.until(async || {
            let held = sim.kernel(&GUEST).declaration()?;
            (held.serial == serial).then_some(())
        })
        .await;
        let leader = sim.declaration().logs[0].clone();
        assert_ne!(leader, GUEST, "the host lost does not lead");
        let appended = async || {
            let lines = sim.events::<Diagnostic>().await;
            lines
                .iter()
                .filter(|line| line.component.as_str() == "ledger")
                .count()
        };
        let before = appended().await;
        sim.stop(&leader).await;
        sim.until(async || (appended().await > before).then_some(()))
            .await;
        sim.start(&leader).await;
        sim.settled().await;
        sim.held(ledger).await;
        expect![[r#"
            ✓ cloud: 1.0.0, serial 1, 9 of 9 components running
            ✓ guest: 1.0.0, serial 1, 8 of 8 components running
            ✓ laptop: 1.0.0, serial 1, 8 of 8 components running
        "#]]
        .assert_eq(&sim.status().await.text);
    }
}

#[tokio::test(start_paused = true)]
async fn a_deploy_from_a_second_machine_while_the_first_s_build_runs_signs_nothing_and_both_converge_on_one_declaration()
 {
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let ledger = sim.ledger();
        let files = sim.directory().join("command/locket");
        let derivation = sim.nix().change(&GUEST).derivation.path;
        sim.nix().hold();
        let first = deploy_from(&sim, &files, "first");
        let second = async {
            sim.until(async || {
                let building = sim.nix().builds();
                building
                    .iter()
                    .any(|(_, built)| *built == derivation)
                    .then_some(())
            })
            .await;
            let published = sim.declaration().serial;
            let released = async {
                tokio::time::advance(std::time::Duration::from_secs(1)).await;
                sim.nix().release();
            };
            let (shown, ()) = tokio::join!(deploy_from(&sim, &files, "second"), released);
            (shown, published)
        };
        let (first, (second, published)) = tokio::join!(first, second);
        for shown in [first, second] {
            assert_matches!(shown.exit, Ok(Exit::Converged), "{}", shown.text);
        }
        assert_eq!(
            sim.declaration().serial,
            published,
            "the second signed nothing"
        );
        sim.settled().await;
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
async fn the_locket_moved_with_its_key_and_files_to_a_new_directory_and_state_deploys_and_changes_nothing()
 {
    for seed in seeds() {
        let sim = Sim::builder(MADE).seed(seed).undeclared().start().await;
        let deployed = sim.deploy(Consent::Yes).await;
        assert_matches!(deployed.exit, Ok(Exit::Converged), "{}", deployed.text);
        let declared = sim.declaration();
        let moved = sim.directory().join("moved");
        copy(&sim.directory().join("command/locket"), &moved);
        let ledger = sim.ledger();
        let again = deploy_from(&sim, &moved, "moved-state").await;
        assert_matches!(again.exit, Ok(Exit::Converged), "{}", again.text);
        let unchanged = again
            .text
            .lines()
            .filter(|line| !line.starts_with("= reverse-proxy reaches"));
        let unchanged: String = unchanged.map(|line| format!("{line}\n")).collect();
        expect![[r#"
            = 3 hosts unchanged
            = 11 components unchanged
            = 6 topics unchanged
            = nix reaches filesystem /nix/var/nix/gcroots write; proc nix, nix-store; topics locket:build@1 produce+read, locket:declaration@2 read+watch
            = nix-darwin reaches filesystem /nix/var/nix/gcroots write, /var/log/locket read; proc nix, nix-store, nix-env, readlink, launchctl; topics locket:declaration@2 watch, locket:switch@2 produce+read
            = nixos reaches filesystem /nix/store read, /nix/var/nix/gcroots write, /proc/sys/kernel/random read; proc nix, nix-store, nix-env, readlink, systemctl, systemd-run, journalctl, systemd-bless-boot; topics locket:declaration@2 watch, locket:switch@2 produce+read
            = secrets reaches filesystem /run/secrets write
            = site reaches nothing
            ✓ cloud: runs it
            ✓ guest: runs it
            ✓ laptop: runs it
        "#]].assert_eq(&unchanged);
        assert_eq!(
            sim.declaration().serial,
            declared.serial,
            "no declaration is signed again"
        );
        sim.held(ledger).await;
    }
}
