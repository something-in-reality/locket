//! Building: `builder` builds each app and the system of each host of its platform, a host of another
//! platform builds its own system, and each build is an event on `locket.build.v1`. A host copies
//! what it lacks from the builder's store, over a call that carries nix's own protocol.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use manifest::Locket;
use manifest::test::host;
use schema::declaration::{Built, Declaration, Platform};
use schema::nix::Stage::{Done, Fetching};
use schema::nix::{Build, BuildError, Exited, PublicKey, StorePath, Switch};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE, path};
use schema::{Event as _, Name, Placement, Principal, Site};
use tests::{Exit, Sim, deploy, each_seed, locket, switch};

/// What the names of the links that keep the builder's paths begin with: `builder`'s `BUILT`.
const BUILT: &str = "built";

/// The directory of locket's garbage-collector roots: `system::store::ROOTS`.
const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// Returns the build of the system of `host` in `declaration`.
fn system<'a>(declaration: &'a Declaration, host: &Name) -> &'a Built {
    let system = declaration.hosts[host].system.as_ref();
    system.expect("a system")
}

/// Returns the build of the app `site` in `declaration`.
fn site(declaration: &Declaration) -> &Built {
    declaration.components[&SITE].built().expect("an app")
}

/// Returns each build of `derivation` in the database, in order, with its author.
async fn builds(sim: &Sim, derivation: &StorePath) -> Vec<(Principal, Build)> {
    let records = sim.records(&Build::TOPIC).await.into_iter();
    let builds = records.filter_map(|record| {
        let build = record.decode::<Build>().ok()?.value?;
        (build.derivation == *derivation).then_some((record.author, build))
    });
    builds.collect()
}

/// Returns the canonical locket with `site` on `laptop` too.
fn on_the_mac() -> Locket {
    let mut locket = locket();
    let site = locket.apps.get_mut(&SITE).expect("the app `site`");
    site.hosts.push(LAPTOP);
    locket
}

#[test]
fn a_system_is_built_once_by_the_builder_or_by_its_host_of_another_platform() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let builders = [
            (&CLOUD, "builder", GUEST),
            (&GUEST, "builder", GUEST),
            (&LAPTOP, "nix-darwin", LAPTOP),
        ];
        for (host, component, builder) in builders {
            sim.ended::<Switch>(host, 1).await;
            let derivation = &system(&sim.declaration(), host).derivation.path;
            let built = sim.nix().builds().into_iter();
            let built = built.filter(|(_, built)| built == derivation);
            assert_eq!(
                built.collect::<Vec<_>>(),
                [(builder.clone(), derivation.clone())]
            );
            let ready = Build {
                derivation: derivation.clone(),
                serial: 1,
                outcome: Ok(()),
            };
            let author = Principal::Component(Placement {
                component: Name::from_static(component),
                site: Site::Host(builder),
            });
            assert_eq!(builds(&sim, derivation).await, [(author, ready)]);
        }
    });
}

#[test]
fn an_app_is_a_build_like_any_other() {
    each_seed(async || {
        let sim = Sim::new(on_the_mac()).await;
        let site = site(&sim.declaration()).clone();
        for host in [CLOUD, LAPTOP] {
            sim.ended::<Switch>(&host, 1).await;
            assert!(sim.nix().copied(&host).contains(&site.path), "{host}");
        }
        let derivation = site.derivation.path;
        let built = sim.nix().builds().into_iter();
        let built = built.filter(|(_, built)| *built == derivation);
        assert_eq!(built.collect::<Vec<_>>(), [(GUEST, derivation.clone())]);
        let builds = builds(&sim, &derivation).await;
        assert_matches!(&builds[..], [(_, build)] if build.outcome == Ok(()));
    });
}

#[test]
fn a_failed_build_is_published_with_what_nix_wrote() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        for host in [CLOUD, LAPTOP] {
            let derivation = sim.change(&host).derivation.path;
            sim.nix().fail(&derivation);
            let deployed = sim.run(deploy()).await;
            assert_matches!(deployed.exit, Ok(Exit::Failed));
            let serial = sim.declaration().serial;
            let failed = BuildError::Exited(Exited {
                program: "nix".to_owned(),
                status: schema::kernel::Exit::Exited(1),
                output: format!("error: builder for '{derivation}' failed with exit code 1"),
            });
            let build = Build {
                derivation: derivation.clone(),
                serial,
                outcome: Err(failed),
            };
            assert_eq!(sim.ended::<Build>(&derivation, serial).await, build);
            sim.change(&host);
        }
    });
}

#[test]
fn a_builder_that_lost_its_store_builds_again() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let derivation = system(&sim.declaration(), &CLOUD).derivation.path.clone();
        sim.ended::<Build>(&derivation, 1).await;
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
            &system(&declaration, &CLOUD).path,
            &system(&declaration, &GUEST).path,
            &system(&declaration, &LAPTOP).derivation.path,
            &site(&declaration).path,
        ];
        let link = |path: &StorePath| {
            let name = PathBuf::from(format!("{BUILT}-{}", path.hash_part()));
            (name, PathBuf::from(path.as_str()))
        };
        let kept: BTreeMap<PathBuf, PathBuf> = kept.into_iter().map(link).collect();
        let links = || sim.host(&GUEST).links(ROOTS);
        sim.until(async || (links() == kept).then_some(())).await;
    });
}

#[test]
fn a_host_copies_each_path_that_it_lacks() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.ended::<Switch>(&CLOUD, 1).await;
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

#[test]
fn a_deploy_gives_the_builder_the_derivations_it_lacks_and_a_mac_copies_its_own() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.ended::<Switch>(&LAPTOP, 1).await;
        let before = [GUEST, LAPTOP].map(|host| sim.nix().copied(&host).len());
        let new = [CLOUD, LAPTOP].map(|host| sim.change(&host).derivation.path);
        sim.deploy().await;
        let copied = |host: &Name, before: usize| {
            let copied = sim.nix().copied(host).split_off(before);
            copied.into_iter().collect::<BTreeSet<_>>()
        };
        assert_eq!(copied(&GUEST, before[0]), new.clone().into());
        assert_eq!(copied(&LAPTOP, before[1]), [new[1].clone()].into());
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
        let sim = Sim::new(on_the_mac()).await;
        for host in [CLOUD, LAPTOP] {
            sim.ended::<Switch>(&host, 1).await;
        }
        let new = [CLOUD, LAPTOP].map(|host| sim.change(&host));
        sim.nix().hold_copies(&GUEST, 0);
        let both = async {
            sim.until(async || (sim.nix().waiting() == 2).then_some(()))
                .await;
            sim.nix().release();
        };
        let (deployed, ()) = tokio::join!(sim.run(deploy()), both);
        assert_matches!(deployed.exit, Ok(Exit::Converged));
        assert!(sim.nix().copied(&CLOUD).contains(&new[0].path));
        assert!(
            sim.nix()
                .copied(&LAPTOP)
                .contains(&new[1].derivation.path)
        );
    });
}

#[test]
fn a_host_that_was_away_copies_only_the_newest() {
    each_seed(async || {
        let away = Name::from_static("away");
        let mut locket = locket();
        let plain = host(Platform::Aarch64Linux, []);
        locket.hosts.insert(away.clone(), plain);
        let sim = Sim::new(locket).await;
        sim.ended::<Switch>(&away, 1).await;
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
        let switch = sim.ended::<Switch>(&away, serial).await;
        assert_eq!(switch.stage, Done(Ok(())));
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
        sim.ended::<Switch>(&LAPTOP, 1).await;
        let site = site(&sim.declaration()).path.clone();
        let key = sim.declaration().builder.key;
        let declare = async |serial: u64, key: PublicKey| {
            let edited = sim.edited(|declaration| {
                declaration.serial = serial;
                declaration.builder.key = key;
                let site = declaration.components.get_mut(&SITE).expect("the site");
                site.hosts = vec![CLOUD, LAPTOP];
            });
            sim.operator().publish(&edited).await.expect("published");
        };
        declare(2, PublicKey::of(key.name.clone(), &[7; 32])).await;
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(!sim.nix().holds(&LAPTOP, &site));
        let switch = sim.table::<Switch>().await.remove(&LAPTOP);
        let switch = switch.expect("a switch");
        assert_eq!((switch.serial, switch.stage), (2, Fetching));
        declare(3, key).await;
        let switch = sim.ended::<Switch>(&LAPTOP, 3).await;
        assert_eq!(switch.stage, Done(Ok(())));
        assert!(sim.nix().holds(&LAPTOP, &site));
    });
}
