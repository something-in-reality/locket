//! Building: `builder` builds each app and the system of each host of its platform, a host of another
//! platform builds its own system. A host copies what it lacks from the builder's store, over a call
//! that carries nix's own protocol.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use manifest::Locket;
use manifest::test::host;
use schema::Name;
use schema::declaration::{Built, Declaration, Platform};
use schema::nix::{PublicKey, StorePath};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE, path};
use tests::{Exit, Sim, deploy, each_seed, locket, switch};

/// The directory of the builder's garbage-collector roots, in `system::store::ROOTS`.
const ROOTS: &str = "/nix/var/nix/gcroots/locket/builder";

/// Returns the build of the system of `host` in `declaration`.
fn system<'a>(declaration: &'a Declaration, host: &Name) -> &'a Built {
    let system = declaration.hosts[host].system.as_ref();
    system.expect("a system")
}

/// Returns the build of the app `site` in `declaration`.
fn site(declaration: &Declaration) -> &Built {
    declaration.components[&SITE].built().expect("an app")
}

/// Returns the canonical locket with the host `name` of `platform`, a machine that a person installs.
fn with(name: &Name, platform: Platform) -> Locket {
    let mut locket = locket();
    locket.hosts.insert(name.clone(), host(platform));
    locket
}

#[test]
fn a_system_is_built_once_by_the_builder_or_by_its_host_of_another_platform() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let builders = [(&CLOUD, GUEST), (&GUEST, GUEST), (&LAPTOP, LAPTOP)];
        for (host, builder) in builders {
            assert_matches!(sim.switched(host, 1).await, Ok(_));
            let declaration = sim.declaration();
            let derivation = &system(&declaration, host).derivation.path;
            let built = sim.nix().builds().into_iter();
            let built = built.filter(|(_, built)| built == derivation);
            assert_eq!(built.collect::<Vec<_>>(), [(builder, derivation.clone())]);
        }
    });
}

#[test]
fn a_builder_that_lost_its_store_builds_again() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let derivation = system(&sim.declaration(), &CLOUD).derivation.path.clone();
        assert_matches!(sim.switched(&CLOUD, 1).await, Ok(_));
        sim.host(&GUEST).lose().await;
        sim.deploy().await;
        let twice = sim
            .until(async || {
                let builds = sim.nix().builds().into_iter();
                let builds: Vec<_> = builds.filter(|(_, built)| *built == derivation).collect();
                (builds.len() > 1).then_some(builds)
            })
            .await;
        assert_eq!(twice, [(GUEST, derivation.clone()), (GUEST, derivation)]);
    });
}

#[test]
fn the_builder_keeps_what_the_newest_declaration_names_and_no_more() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.change(&LAPTOP);
        assert_matches!(switch(&sim, &CLOUD).await, (Ok(Exit::Converged), _));
        let declaration = sim.declaration();
        let kept = [
            ("system cloud", &system(&declaration, &CLOUD).path),
            ("system guest", &system(&declaration, &GUEST).path),
            (
                "derivation laptop",
                &system(&declaration, &LAPTOP).derivation.path,
            ),
            ("app site", &site(&declaration).path),
        ];
        let link =
            |(name, path): (&str, &StorePath)| (PathBuf::from(name), PathBuf::from(path.as_str()));
        let kept: BTreeMap<PathBuf, PathBuf> = kept.into_iter().map(link).collect();
        let links = || sim.host(&GUEST).links(ROOTS);
        sim.until(async || (links() == kept).then_some(())).await;
    });
}

#[test]
fn a_host_copies_each_path_that_it_lacks() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        assert_matches!(sim.switched(&CLOUD, 1).await, Ok(_));
        let site = site(&sim.declaration()).path.clone();
        assert!(sim.nix().holds(&CLOUD, &site));
        let new = sim.change(&CLOUD).path;
        sim.nix().refer(&new, &[site, path("library")]);
        let before = sim.nix().copied(&CLOUD).len();
        sim.deploy().await;
        let copied = sim.nix().copied(&CLOUD);
        assert_eq!(copied[before..], [path("library"), new]);
    });
}

// The command runs on `laptop`, whose store has every derivation that it evaluates.
#[test]
fn a_deploy_gives_the_builder_the_derivations_it_lacks_and_a_mac_copies_its_own() {
    each_seed(async || {
        let studio = Name::from_static("studio");
        let sim = Sim::new(with(&studio, Platform::Aarch64Darwin)).await;
        assert_matches!(sim.switched(&studio, 1).await, Ok(_));
        let before = [&GUEST, &studio].map(|host| sim.nix().copied(host).len());
        let new = [&CLOUD, &studio].map(|host| sim.change(host).derivation.path);
        sim.deploy().await;
        let copied = |host: &Name, before: usize| {
            let copied = sim.nix().copied(host).split_off(before);
            copied.into_iter().collect::<BTreeSet<_>>()
        };
        assert_eq!(copied(&GUEST, before[0]), new.clone().into());
        assert_eq!(copied(&studio, before[1]), [new[1].clone()].into());
    });
}

// The builder sends two paths of the four, and is then cut off from the host.
#[test]
fn a_copy_that_is_cut_short_continues_where_it_ended() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let new = sim.change(&CLOUD).path;
        let parts = ["first", "second", "third"].map(path);
        sim.nix().refer(&new, &parts);
        sim.nix().hold_copies(&GUEST, 2);
        let before = sim.nix().copied(&CLOUD).len();
        let copied = || sim.nix().copied(&CLOUD).split_off(before);
        let cut = async {
            sim.until(async || (sim.nix().waiting() == 1).then_some(()))
                .await;
            assert_eq!(copied(), parts[..2]);
            sim.partition(&CLOUD, &GUEST);
            tokio::time::sleep(Duration::from_secs(120)).await;
            sim.nix().release();
            assert_eq!(copied(), parts[..2]);
            sim.heal(&CLOUD, &GUEST);
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), cut);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        let [first, second, third] = parts;
        assert_eq!(copied(), [first, second, third, new]);
    });
}

#[test]
fn two_hosts_copy_at_once() {
    each_seed(async || {
        let other = Name::from_static("other");
        let sim = Sim::new(with(&other, Platform::Aarch64Linux)).await;
        let hosts = [&CLOUD, &other];
        for host in hosts {
            assert_matches!(sim.switched(host, 1).await, Ok(_));
        }
        let new = hosts.map(|host| sim.change(host).path);
        sim.nix().hold_copies(&GUEST, 0);
        let both = async {
            sim.until(async || (sim.nix().waiting() == 2).then_some(()))
                .await;
            sim.nix().release();
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), both);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        for (host, path) in hosts.into_iter().zip(&new) {
            assert!(sim.nix().copied(host).contains(path));
        }
    });
}

#[test]
fn a_host_that_was_away_copies_only_the_newest() {
    each_seed(async || {
        let away = Name::from_static("away");
        let sim = Sim::new(with(&away, Platform::Aarch64Linux)).await;
        assert_matches!(sim.switched(&away, 1).await, Ok(_));
        let before = sim.nix().copied(&away).len();
        sim.host(&away).stop().await;
        let mut newest = None;
        for _ in 0..3 {
            newest = Some(sim.change(&away));
            let deployed = sim.run(deploy()).await;
            assert_matches!(deployed.exit, Ok(Exit::Failed | Exit::Unfinished));
        }
        sim.host(&away).start().await;
        let serial = sim.declaration().serial;
        assert_matches!(sim.switched(&away, serial).await, Ok(_));
        let copied = sim.nix().copied(&away).split_off(before);
        assert_eq!(copied, [newest.expect("a system").path]);
    });
}

#[test]
fn a_copy_that_fails_is_attempted_again() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let new = sim.change(&CLOUD);
        sim.nix().answer_copies(&CLOUD, false);
        let answered = async {
            tokio::time::sleep(Duration::from_secs(120)).await;
            assert!(!sim.nix().holds(&CLOUD, &new.path));
            sim.nix().answer_copies(&CLOUD, true);
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), answered);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        assert!(sim.nix().holds(&CLOUD, &new.path));
    });
}

// The builder signed `site` with the key that the first declaration names. The second names another,
// and puts `site` on the Mac.
#[test]
fn a_path_that_the_declared_key_did_not_sign_is_not_added() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        assert_matches!(sim.switched(&LAPTOP, 1).await, Ok(_));
        let site = site(&sim.declaration()).path.clone();
        let key = sim.declaration().builder.key;
        let declare = async |serial: u64, key: PublicKey| {
            let edited = sim.edited(|declaration| {
                declaration.serial = serial;
                declaration.builder.key = key;
                let site = declaration.components.get_mut(&SITE).expect("the site");
                site.hosts = vec![CLOUD, LAPTOP];
            });
            sim.hand(edited).await;
        };
        declare(2, PublicKey::of(key.name.clone(), &[7; 32])).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(!sim.nix().holds(&LAPTOP, &site));
        declare(3, key).await;
        assert_matches!(sim.switched(&LAPTOP, 3).await, Ok(_));
        assert!(sim.nix().holds(&LAPTOP, &site));
    });
}

#[test]
fn a_build_that_fails_is_refused_and_no_host_switches_to_it() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        for host in [CLOUD, LAPTOP] {
            let runs = sim.host(&host).machine().state().current;
            let new = sim.change(&host);
            sim.nix().fail(&new.derivation.path);
            assert_matches!(sim.run(deploy()).await.exit, Ok(Exit::Failed));
            let serial = sim.declaration().serial;
            assert_matches!(sim.switched(&host, serial).await, Err(_));
            assert_eq!(sim.host(&host).machine().state().current, runs);
        }
    });
}
