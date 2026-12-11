//! Building: `nix` on the first builder of each platform realises what the declaration states,
//! publishes each build on `locket:build`, and serves its store to the hosts that fetch from it.

use std::assert_matches;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

use kernel::Message;
use locket_test::{LOCKET, Sim, Verb, seeds};
use schema::Name;
use schema::declaration::Built;
use schema::nix::BuildStage::{Building, Done};
use schema::nix::{Build, BuildError, Exited, Export, Import, Requisites};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE, path};

/// The release that builds and switches: `nix` on each builder, `nixos` and `nix-darwin` on each
/// host.
const RELEASE: [&str; 3] = ["nix", "nixos", "nix-darwin"];

/// The component that builds, as the release names it.
const NIX: Name = Name::from_static("nix");

/// The prefix of the links of nix's roots that root what a builder made: `nix`'s `BUILT`.
const BUILT: &str = "built";

/// The directory of locket's roots of the collector: `nix-store`'s `ROOTS`.
const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// Starts the canonical locket whose release builds and switches, each host given serial 1.
async fn building() -> Sim {
    Sim::builder(LOCKET).release(&RELEASE).start().await
}

#[tokio::test(start_paused = true)]
async fn a_derivation_is_built_once_by_the_first_builder_of_its_platform() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET)
            .seed(seed)
            .release(&RELEASE)
            .start()
            .await;
        sim.switch(&CLOUD).await;
        sim.switch(&LAPTOP).await;
        let declaration = sim.declaration();
        let system = |host: &Name| declaration.hosts[host].system.clone().expect("a system");
        let made = [
            (GUEST, system(&CLOUD).derivation.path),
            (LAPTOP, system(&LAPTOP).derivation.path),
        ];
        let builds = sim.nix().builds().into_iter();
        let builds = builds.filter(|(_, built)| made.iter().any(|(_, path)| path == built));
        assert_eq!(builds.collect::<Vec<_>>(), made);
    }
}

#[tokio::test(start_paused = true)]
async fn a_build_is_published_building_then_done() {
    let sim = building().await;
    let declaration = sim.declaration();
    let site = declaration.components[&SITE].built().expect("an app");
    let derivation = site.derivation.path.clone();
    sim.built(&derivation, 1).await;
    let builds = sim.events::<Build>().await.into_iter();
    let builds: Vec<Build> = builds
        .filter(|build| build.derivation == derivation)
        .collect();
    let build = |stage| Build {
        derivation: derivation.clone(),
        serial: 1,
        stage,
    };
    assert_eq!(builds, [build(Building), build(Done(Ok(())))]);
}

#[tokio::test(start_paused = true)]
async fn a_failed_build_is_published_with_what_nix_wrote() {
    let sim = building().await;
    let new = sim.nix().change(&CLOUD);
    let derivation = new.derivation.path.clone();
    sim.nix().fail(&derivation);
    sim.declare(|declaration| declaration.hosts.get_mut(&CLOUD).expect("cloud").system = Some(new))
        .await;
    let serial = sim.declaration().serial;
    let failed = BuildError::Exited(Exited {
        program: "nix".to_owned(),
        status: 1,
        output: format!("error: builder for '{derivation}' failed with exit code 1"),
    });
    let build = Build {
        derivation: derivation.clone(),
        serial,
        stage: Done(Err(failed)),
    };
    assert_eq!(sim.built(&derivation, serial).await, build);
}

#[tokio::test(start_paused = true)]
async fn a_builder_that_lost_an_output_builds_it_again() {
    for seed in seeds() {
        let sim = Sim::builder(LOCKET)
            .seed(seed)
            .release(&RELEASE)
            .start()
            .await;
        let declaration = sim.declaration();
        let system = declaration.hosts[&CLOUD].system.clone().expect("a system");
        let derivation = system.derivation.path;
        sim.built(&derivation, 1).await;
        sim.lose(&GUEST).await;
        sim.run(Verb::Deploy { locket: None, yes: true }).await;
        let twice = sim
            .until(async || {
                let builds = sim.nix().builds().into_iter();
                let builds: Vec<_> = builds.filter(|(_, built)| *built == derivation).collect();
                (builds.len() > 1).then_some(builds)
            })
            .await;
        assert_eq!(twice, [(GUEST, derivation.clone()), (GUEST, derivation)]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_fetches_what_it_lacks_from_its_builder() {
    let sim = building().await;
    let system = sim.switch(&CLOUD).await.system.expect("a system");
    let builds = sim.nix().builds();
    let built_here = builds.iter().any(|(machine, _)| *machine == CLOUD);
    let held = sim.nix().holds(&CLOUD, &system);
    assert_eq!((held, built_here), (true, false));
}

#[tokio::test(start_paused = true)]
async fn a_builder_roots_what_it_makes_and_unroots_the_rest() {
    let sim = building().await;
    sim.switch(&CLOUD).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let declaration = sim.declaration();
    let link = |built: &Built| {
        let name = PathBuf::from(format!("{BUILT}-{}", built.path.hash_part()));
        (name, PathBuf::from(&built.path.0))
    };
    let links: BTreeMap<PathBuf, PathBuf> = declaration.builds(GUEST.as_str()).map(link).collect();
    assert_eq!(sim.links(&GUEST, ROOTS), links);
}

#[tokio::test(start_paused = true)]
async fn requisites_return_a_closure_each_path_once() {
    let sim = building().await;
    let declaration = sim.declaration();
    let site = declaration.components[&SITE].built().expect("an app");
    let system = declaration.hosts[&GUEST].system.clone().expect("a system");
    sim.built(&site.derivation.path, 1).await;
    let paths = vec![system.path.clone(), site.path.clone(), system.path.clone()];
    let requisites = Requisites { paths };
    let closure = sim.request(&NIX, Some(&GUEST), requisites).await;
    assert_eq!(
        closure.expect("held").value,
        [system.path, site.path.clone()]
    );
    let unmade = Requisites {
        paths: vec![path("unmade")],
    };
    let refused = sim.request(&NIX, Some(&GUEST), unmade).await;
    assert_matches!(refused, Err(schema::Error::Reject(_)));
}

#[tokio::test(start_paused = true)]
async fn an_export_writes_each_path_after_its_references() {
    let sim = building().await;
    let declaration = sim.declaration();
    let site = declaration.components[&SITE].built().expect("an app");
    let system = declaration.hosts[&GUEST].system.clone().expect("a system");
    sim.built(&site.derivation.path, 1).await;
    sim.nix()
        .refer(&site.path, std::slice::from_ref(&system.path));
    let paths = vec![site.path.clone(), system.path];
    let export = Export {
        paths: paths.clone(),
    };
    let exported = sim.request(&NIX, Some(&GUEST), export).await;
    let content = Message {
        value: Import,
        streams: exported.expect("held").streams,
    };
    let imported = sim.request::<Import>(&NIX, Some(&LAPTOP), content).await;
    assert_matches!(imported, Ok(_));
    let held = paths.iter().map(|path| sim.nix().holds(&LAPTOP, path));
    assert_eq!(held.collect::<Vec<_>>(), [true, true]);
}

#[tokio::test(start_paused = true)]
async fn an_import_adds_only_what_the_store_lacks() {
    let sim = building().await;
    let declaration = sim.declaration();
    let site = declaration.components[&SITE].built().expect("an app");
    let system = declaration.hosts[&GUEST].system.clone().expect("a system");
    sim.built(&site.derivation.path, 1).await;
    let store = sim.nix().store(&GUEST);
    let paths = vec![system.path, site.path.clone()];
    let exported = sim.request(&NIX, Some(&GUEST), Export { paths }).await;
    let content = Message {
        value: Import,
        streams: exported.expect("held").streams,
    };
    let imported = sim.request::<Import>(&NIX, Some(&GUEST), content).await;
    assert_matches!(imported, Ok(_));
    assert_eq!(sim.nix().store(&GUEST), store);
}
