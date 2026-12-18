//! Building: `nix` on the first builder of each platform realises what the declaration
//! specifies, publishes each build on `locket:build`, and serves its store to the hosts that
//! fetch from it.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use kernel::Message;
use schema::declaration::Built;
use schema::nix::BuildStage::{Building, Done};
use schema::nix::{Build, BuildError, Exited, Export, Import, Requisites, Switch};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE, path};
use schema::{Event as _, Name, Placement};
use tests::{Exit, Sim, Verb, each_seed, locket};

/// The component that builds, as the release names it.
const NIX: Name = Name::from_static("nix");

/// The prefix of the nix root links that keep a builder's outputs alive: `nix`'s `BUILT`.
const BUILT: &str = "built";

/// The directory of locket's garbage-collector roots: `system::store::ROOTS`.
const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// Returns `locket deploy --yes`.
fn deploy() -> Verb {
    Verb::Deploy {
        locket: None,
        yes: true,
    }
}

/// Returns `nix` on `host`.
fn nix(host: Name) -> Placement {
    Placement {
        component: NIX,
        host,
    }
}

/// Changes a module of `host`, deploys, and returns `host`'s switch to the signed declaration.
///
/// # Panics
///
/// Panics if the deploy does not converge.
async fn switch(sim: &Sim, host: &Name) -> Switch {
    sim.nix().change(host);
    sim.deploy().await;
    sim.ended::<Switch>(host, sim.declaration().serial).await
}

/// Returns each build in the database, in order.
async fn builds(sim: &Sim) -> Vec<Build> {
    let records = sim.records(&Build::TOPIC).await.into_iter();
    let builds = records.filter_map(|record| record.decode::<Build>().ok()?.value);
    builds.collect()
}

#[test]
fn a_derivation_is_built_once_by_the_first_builder_of_its_platform() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        switch(&sim, &CLOUD).await;
        switch(&sim, &LAPTOP).await;
        let declaration = sim.declaration();
        let system = |host: &Name| declaration.hosts[host].system.clone().expect("a system");
        let made = [
            (GUEST, system(&CLOUD).derivation.path),
            (LAPTOP, system(&LAPTOP).derivation.path),
        ];
        let builds = sim.nix().builds().into_iter();
        let builds = builds.filter(|(_, built)| made.iter().any(|(_, path)| path == built));
        assert_eq!(builds.collect::<Vec<_>>(), made);
    });
}

#[test]
fn a_build_is_published_building_then_done() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        let derivation = site.derivation.path.clone();
        sim.ended::<Build>(&derivation, 1).await;
        let builds = builds(&sim).await.into_iter();
        let builds: Vec<Build> = builds
            .filter(|build| build.derivation == derivation)
            .collect();
        let build = |stage| Build {
            derivation: derivation.clone(),
            serial: 1,
            stage,
        };
        assert_eq!(builds, [build(Building), build(Done(Ok(())))]);
    });
}

#[test]
fn a_failed_build_is_published_with_what_nix_wrote() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let new = sim.nix().change(&CLOUD);
        let derivation = new.derivation.path.clone();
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
            stage: Done(Err(failed)),
        };
        assert_eq!(sim.ended::<Build>(&derivation, serial).await, build);
    });
}

#[test]
fn a_builder_that_lost_an_output_builds_it_again() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let derivation = system.derivation.path;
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
fn a_host_fetches_what_it_lacks_from_its_builder() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let system = switch(&sim, &CLOUD).await.system.expect("a system");
        let builds = sim.nix().builds();
        let built_here = builds.iter().any(|(machine, _)| *machine == CLOUD);
        let held = sim.nix().holds(&CLOUD, &system);
        assert_eq!((held, built_here), (true, false));
    });
}

#[test]
fn a_builder_roots_what_it_makes_and_unroots_the_rest() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        switch(&sim, &CLOUD).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let declaration = sim.declaration();
        let link = |built: &Built| {
            let name = PathBuf::from(format!("{BUILT}-{}", built.path.hash_part()));
            (name, PathBuf::from(built.path.as_str()))
        };
        let links: BTreeMap<PathBuf, PathBuf> =
            declaration.builds(GUEST.as_str()).map(link).collect();
        assert_eq!(sim.host(&GUEST).links(ROOTS), links);
    });
}

#[test]
fn requisites_return_a_closure_each_path_once() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        let system = declaration.hosts[&GUEST].system.clone().expect("a system");
        sim.ended::<Build>(&site.derivation.path, 1).await;
        let operator = sim.operator();
        let paths = vec![system.path.clone(), site.path.clone(), system.path.clone()];
        let serial = declaration.serial;
        let closure = operator
            .call(&nix(GUEST), Requisites { serial, paths })
            .await;
        assert_eq!(closure, Ok(vec![system.path, site.path.clone()]));
        let unmade = Requisites {
            serial,
            paths: vec![path("unmade")],
        };
        let refused = operator.call(&nix(GUEST), unmade).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
    });
}

#[test]
fn a_builder_holding_an_older_declaration_than_the_requesters_answers_retry() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial;
        let unmade = |serial| Requisites {
            serial,
            paths: vec![path("unmade")],
        };
        let operator = sim.operator();
        let refused = operator.call(&nix(GUEST), unmade(serial)).await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
        let behind = operator.call(&nix(GUEST), unmade(serial + 1)).await;
        assert_matches!(behind, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn an_export_writes_each_path_after_its_references() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        let system = declaration.hosts[&GUEST].system.clone().expect("a system");
        sim.ended::<Build>(&site.derivation.path, 1).await;
        sim.nix()
            .refer(&site.path, std::slice::from_ref(&system.path));
        let operator = sim.operator();
        let paths = vec![site.path.clone(), system.path];
        let export = Export {
            serial: declaration.serial,
            paths: paths.clone(),
        };
        let exported = operator.request::<Export>(&nix(GUEST), export).await;
        let content = Message {
            value: Import,
            streams: exported.expect("held").streams,
        };
        let imported = operator.request::<Import>(&nix(LAPTOP), content).await;
        assert_matches!(imported, Ok(_));
        let held = paths.iter().map(|path| sim.nix().holds(&LAPTOP, path));
        assert_eq!(held.collect::<Vec<_>>(), [true, true]);
    });
}

#[test]
fn an_import_adds_only_what_the_store_lacks() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        let system = declaration.hosts[&GUEST].system.clone().expect("a system");
        sim.ended::<Build>(&site.derivation.path, 1).await;
        let store = sim.nix().store(&GUEST);
        let operator = sim.operator();
        let paths = vec![system.path, site.path.clone()];
        let serial = declaration.serial;
        let exported = operator
            .request::<Export>(&nix(GUEST), Export { serial, paths })
            .await;
        let content = Message {
            value: Import,
            streams: exported.expect("held").streams,
        };
        let imported = operator.request::<Import>(&nix(GUEST), content).await;
        assert_matches!(imported, Ok(_));
        assert_eq!(sim.nix().store(&GUEST), store);
    });
}
