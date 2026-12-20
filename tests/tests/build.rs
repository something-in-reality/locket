//! Building: `nix` on the first builder of each platform realises what the declaration
//! specifies, publishes each build on `locket.build.v3`, and serves its store as a binary cache,
//! signed by its key, to the hosts that fetch from it.

use std::assert_matches;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use aws_lc_rs::digest::{SHA256, digest};
use bytes::Bytes;
use futures::stream;
use kernel::Message;
use manifest::Role;
use schema::declaration::Built;
use schema::nix::BuildStage::{Building, Done};
use schema::nix::narinfo::{CacheKey, Hash, NarInfo};
use schema::nix::{Add, Build, BuildError, Exited, Narinfo, Stage, Switch, SwitchError};
use schema::test::{CLOUD, GUEST, LAPTOP, SITE, path, root};
use schema::{Event as _, Name, Placement, Site};
use tests::{Exit, Sim, deploy, each_seed, locket, switch};

/// The component that builds, as the release names it.
const NIX: Name = Name::from_static("nix");

/// The prefix of the nix root links that keep a builder's outputs alive: `nix`'s `BUILT`.
const BUILT: &str = "built";

/// The directory of locket's garbage-collector roots: `system::store::ROOTS`.
const ROOTS: &str = "/nix/var/nix/gcroots/locket";

/// Returns `nix` on `host`.
fn nix(host: Name) -> Placement {
    Placement {
        component: NIX,
        site: Site::Host(host),
    }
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
        assert_matches!(switch(&sim, &CLOUD).await, (Ok(Exit::Converged), _));
        assert_matches!(switch(&sim, &LAPTOP).await, (Ok(Exit::Converged), _));
        let declaration = sim.declaration();
        let system = |host: &Name| declaration.hosts[host].system.clone().expect("a system");
        let expected = [
            (GUEST, system(&CLOUD).derivation.path),
            (LAPTOP, system(&LAPTOP).derivation.path),
        ];
        let builds = sim.nix().builds().into_iter();
        let builds = builds.filter(|(_, built)| expected.iter().any(|(_, path)| path == built));
        assert_eq!(builds.collect::<Vec<_>>(), expected);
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
        let (deployed, switch) = switch(&sim, &CLOUD).await;
        assert_matches!(deployed, Ok(Exit::Converged));
        let system = switch.system.expect("a system");
        let builds = sim.nix().builds();
        let built_here = builds.iter().any(|(machine, _)| *machine == CLOUD);
        let fetched = sim.nix().holds(&CLOUD, &system);
        assert_eq!((fetched, built_here), (true, false));
    });
}

#[test]
fn a_host_fetches_an_app_from_the_builder_of_the_apps_platform() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.configure(|locket| {
            let site = locket.apps.get_mut(&SITE).expect("the app `site`");
            site.hosts.push(LAPTOP);
        });
        sim.deploy().await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        let builder = declaration.builder(site.derivation.platform);
        let builder = builder.expect("a builder of the app's platform");
        assert_eq!(
            (&builder.host, sim.nix().holds(&LAPTOP, &site.path)),
            (&GUEST, true)
        );
    });
}

#[test]
fn a_second_builder_of_a_platform_fetches_its_system_from_the_first() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        sim.configure(|locket| {
            let cloud = locket.hosts.get_mut(&CLOUD).expect("the host `cloud`");
            cloud.roles.insert(Role::Builder);
        });
        sim.deploy().await;
        let (deployed, switch) = switch(&sim, &GUEST).await;
        assert_matches!(deployed, Ok(Exit::Converged));
        let system = switch.system.expect("a system");
        let declaration = sim.declaration();
        let built = declaration.hosts[&GUEST].system.as_ref().expect("a system");
        let builds = sim.nix().builds();
        let builder = builds
            .iter()
            .find(|(_, derivation)| *derivation == built.derivation.path)
            .map(|(machine, _)| machine);
        assert_eq!(
            (builder, sim.nix().holds(&GUEST, &system)),
            (Some(&CLOUD), true)
        );
    });
}

#[test]
fn a_builder_roots_what_it_makes_and_unroots_the_rest() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        assert_matches!(switch(&sim, &CLOUD).await, (Ok(Exit::Converged), _));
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
fn a_narinfo_signature_verifies_under_the_builders_key() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        let system = declaration.hosts[&GUEST].system.clone().expect("a system");
        sim.ended::<Build>(&site.derivation.path, 1).await;
        sim.nix()
            .refer(&site.path, std::slice::from_ref(&system.path));
        let narinfo = Narinfo {
            serial: declaration.serial,
            path: site.path.clone(),
        };
        let served = sim.operator().call(&nix(GUEST), narinfo).await;
        let served: NarInfo = (served.expect("served").expect("found").parse()).expect("a narinfo");
        assert_eq!(served.path, site.path);
        assert_eq!(served.references, BTreeSet::from([system.path]));
        let key = |host: &Name| {
            let builder = declaration
                .builders
                .iter()
                .find(|builder| builder.host == *host);
            builder.expect("a builder").key.clone()
        };
        assert!(served.verifies(&key(&GUEST)));
        assert!(!served.verifies(&key(&LAPTOP)));
    });
}

#[test]
fn a_path_the_builder_lacks_has_no_narinfo() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let unmade = Narinfo {
            serial: sim.declaration().serial,
            path: path("unmade"),
        };
        let served = sim.operator().call(&nix(GUEST), unmade).await;
        assert_eq!(served, Ok(None));
    });
}

#[test]
fn a_builder_holding_an_older_declaration_than_the_requesters_answers_retry() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial;
        let unmade = |serial| Narinfo {
            serial,
            path: path("unmade"),
        };
        let operator = sim.operator();
        let behind = operator.call(&nix(GUEST), unmade(serial + 1)).await;
        assert_matches!(behind, Err(schema::Error::Retry(_)));
    });
}

#[test]
fn a_host_writes_only_the_nars_it_lacks() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let declaration = sim.declaration();
        let site = declaration.components[&SITE].built().expect("an app");
        assert!(sim.nix().holds(&CLOUD, &site.path));
        let new = sim.nix().change(&CLOUD);
        sim.nix().refer(&new.path, std::slice::from_ref(&site.path));
        let before = sim.nix().written(&CLOUD).len();
        sim.deploy().await;
        let written = sim.nix().written(&CLOUD);
        assert_eq!(written[before..], [new.path]);
    });
}

#[test]
fn a_fetch_whose_copy_fails_is_attempted_again() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let new = sim.nix().change(&CLOUD);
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

#[test]
fn a_narinfo_signed_by_no_trusted_key_ends_the_switch() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let serial = sim.declaration().serial;
        let new = sim.nix().change(&CLOUD);
        sim.nix().hold();
        let forged = async {
            sim.until(async || (sim.declaration().serial > serial).then_some(()))
                .await;
            let forged = sim.edited(|declaration| {
                declaration.serial += 1;
                for builder in &mut declaration.builders {
                    builder.key = CacheKey::of(builder.key.name.clone(), &[7; 32]);
                }
            });
            sim.operator().publish(&forged).await.expect("published");
            sim.nix().release();
        };
        let (_unconverged, ()) = tokio::join!(sim.run(deploy()), forged);
        tokio::time::sleep(Duration::from_secs(600)).await;
        assert!(!sim.nix().holds(&CLOUD, &new.path));
        let switches = sim.records(&Switch::TOPIC).await.into_iter();
        let mut switches = switches.filter_map(|record| record.decode::<Switch>().ok()?.value);
        let last = switches.rfind(|switch| switch.host == CLOUD);
        let refused = (last.as_ref()).is_some_and(|switch| {
            let failed = matches!(switch.stage, Stage::Done(Err(SwitchError::Rejected(_))));
            switch.serial == serial + 2 && failed
        });
        assert!(refused, "{last:?}");
    });
}

#[test]
fn a_builder_adds_through_copy_only_what_the_command_signed() {
    each_seed(async || {
        let sim = Sim::new(locket()).await;
        let planted = path("planted");
        let nar = format!("nix-archive-1 {planted}\n").into_bytes();
        let digest = digest(&SHA256, &nar);
        let nar_hash = Hash(digest.as_ref().try_into().expect("a SHA-256 is 32 bytes"));
        let unsigned = NarInfo {
            path: planted.clone(),
            url: NarInfo::file(&nar_hash),
            compression: "none".to_owned(),
            file_hash: None,
            file_size: None,
            nar_hash,
            nar_size: u64::try_from(nar.len()).expect("a short NAR"),
            references: BTreeSet::new(),
            deriver: None,
            signatures: Vec::new(),
            ca: None,
        };
        let add = |narinfo: &NarInfo| Message {
            value: Add {
                narinfos: vec![narinfo.to_string()],
            },
            streams: vec![Box::pin(stream::iter([Ok(Bytes::from(nar.clone()))]))],
        };
        let refused = sim
            .operator()
            .request::<Add>(&nix(GUEST), add(&unsigned))
            .await;
        assert_matches!(refused, Err(schema::Error::Reject(_)));
        assert!(!sim.nix().holds(&GUEST, &planted));
        let declaration = sim.declaration();
        let mut signed = unsigned.clone();
        let secret = manifest::copier(&root(sim.seed()).child(&declaration.locket));
        signed.sign(&declaration.operator_key.name, &secret);
        let added = sim
            .operator()
            .request::<Add>(&nix(GUEST), add(&signed))
            .await;
        assert_matches!(added, Ok(_));
        assert!(sim.nix().holds(&GUEST, &planted));
    });
}
