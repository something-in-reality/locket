//! `builder`: builds each app that the newest declaration names, and the system of each host of its
//! own platform, and lets each host copy them from its store.
//!
//! Its `wasi:cli/run` follows its kernel's declarations ([`system::reconcile`]). For the newest it
//! finds what it keeps already and the newest event of each build ([`find`]), plans the changes that
//! are left ([`plan`]), and makes them one at a time ([`make`]).
//!
//! A build is ready once nix has realised it, the builder has signed its closure and rooted it
//! against nix's garbage collector, and `locket.build.v1` says so. A build that failed is published
//! with its reason, and is left alone until a newer declaration names it. A host of another platform
//! builds its own system, so the builder keeps that system's derivation for the host to copy. The
//! collector may delete what the newest declaration does not name.
//!
//! The key that signs is the one it derives through `locket:key` for [`SIGNER`], whose public half
//! the declaration names. nix reads it from its standard input, and it is written nowhere.
//!
//! It exports `locket:builder/store`, over which a host's nix copies a path and its closure:
//! `nix-store --serve`, which reads the store and refuses every write. It exports
//! `locket:builder/derivations`, over which a machine that deploys gives it the derivations it
//! lacks: its own nix copies them from the caller's store, and checks each as any copy does.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bindings::exports::locket::builder::derivations;
use bindings::exports::locket::builder::store::{self as served, Contents};
use bindings::exports::wasi::cli::run;
use locket::key::derive::{Kind, derive};
use locket::schema::Report;
use locket::schema::declaration::System;
use locket::schema::nix::{Build, PublicKey, SIGNER, StorePath};
use locket::types::Error;
use locket::{Declared, Topic};
use system::log::Child;
use system::{Result, store};
use wit_bindgen::StreamReader;
use zeroize::Zeroizing;

/// What the names of the builder's links in [`ROOTS`](store::ROOTS) begin with. The rest is the
/// hash part of the path the link keeps.
const BUILT: &str = "built-";

/// The component: it exports `wasi:cli/run`, `locket:builder/derivations` and
/// `locket:builder/store`.
struct Builder;

impl run::Guest for Builder {
    async fn run() -> std::result::Result<(), ()> {
        let Err(error) = system::reconcile("building the declaration's paths", round).await;
        eprintln!("builder stopped: {}", Report::new(&error));
        Err(())
    }
}

/// Makes what `declared` names, but for what is made already.
async fn round(declared: Arc<Declared>) -> Result<()> {
    let wanted = Wanted::of(&declared);
    let found = find(&wanted).await?;
    for change in plan(&wanted, &found) {
        make(&wanted, change).await?;
    }
    Ok(())
}

/// What the declarations of the builder's host want of it.
#[derive(Debug, Clone)]
struct Wanted {
    /// The serial of the newest declaration.
    serial: u64,
    /// What it builds, each once.
    builds: BTreeSet<System>,
    /// The derivation of the system of each host that builds its own.
    derivations: BTreeSet<StorePath>,
    /// The public key of what it builds.
    key: PublicKey,
}

impl Wanted {
    /// Returns what `declared` wants of the builder. The platform of a host is the one that the
    /// declaration it reads gives, and a host that this declaration lacks builds its own system.
    fn of(declared: &Declared) -> Wanted {
        let declaration = &declared.declaration;
        let mut builds: BTreeSet<System> = system::apps(declared, |_| true).collect();
        let mut derivations = BTreeSet::new();
        for (host, system) in &declared.envelope.systems {
            if declaration.builds_own(host) {
                derivations.insert(system.derivation.clone());
            } else {
                builds.insert(system.clone());
            }
        }
        Wanted {
            serial: declared.envelope.serial,
            builds,
            derivations,
            key: declaration.builder.key.clone(),
        }
    }
}

/// What the builder has made.
#[derive(Debug, Default)]
struct Found {
    /// The name of each link of the builder in [`ROOTS`](store::ROOTS) whose path is in the store.
    links: BTreeSet<String>,
    /// The newest event of each build, by its derivation.
    builds: BTreeMap<StorePath, Build>,
}

/// A change to what the builder has made.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Change {
    /// Builds a path, and publishes that it is ready or why it failed.
    Build(System),
    /// Keeps a derivation for the host that builds it.
    Keep(StorePath),
    /// Removes a link, so that nix's garbage collector may delete the path.
    Drop(String),
}

/// Returns what the builder has made of `wanted`, and its links to anything else.
async fn find(wanted: &Wanted) -> Result<Found> {
    let mut links: BTreeSet<String> = (store::roots().await?.into_iter())
        .filter(|name| name.starts_with(BUILT))
        .collect();
    let paths = wanted.builds.iter().map(|system| &system.path);
    let paths: Vec<StorePath> = paths.chain(&wanted.derivations).cloned().collect();
    for lost in store::missing(&paths).await? {
        links.remove(&link(&lost));
    }
    let topic = Topic::<Build>::new();
    let mut builds = BTreeMap::new();
    for System { derivation, .. } in &wanted.builds {
        let newest = topic.get(derivation).await?;
        let newest = newest.and_then(|event| event.value);
        builds.extend(newest.map(|build| (derivation.clone(), build)));
    }
    Ok(Found { links, builds })
}

/// Returns what is left to make of `wanted`: the derivations to keep, the builds, and then each link
/// to drop. A build is made if it is published as ready and kept, or as failed for this serial.
fn plan(wanted: &Wanted, found: &Found) -> Vec<Change> {
    let kept = |path: &StorePath| found.links.contains(&link(path));
    let keeps = wanted.derivations.iter().filter(|path| !kept(path));
    let builds = wanted.builds.iter().filter(|system| {
        let newest = found.builds.get(&system.derivation);
        !newest.is_some_and(|build| match build.outcome {
            Ok(()) => kept(&system.path),
            Err(_) => build.serial >= wanted.serial,
        })
    });
    let named = wanted.builds.iter().map(|system| &system.path);
    let named: BTreeSet<String> = named.chain(&wanted.derivations).map(link).collect();
    let drops = found.links.difference(&named).cloned();
    let keeps = keeps.cloned().map(Change::Keep);
    let builds = builds.cloned().map(Change::Build);
    keeps.chain(builds).chain(drops.map(Change::Drop)).collect()
}

/// Makes `change`. A build that failed for good is an event, and no error.
///
/// # Errors
///
/// Returns [`system::Error::Uncopied`] where a derivation is not in the store yet, and the errors of
/// the database, of nix and of the links.
async fn make(wanted: &Wanted, change: Change) -> Result<()> {
    match change {
        Change::Build(system) => {
            let signed = async |path: &StorePath| {
                sign(path, &wanted.key).await?;
                store::root(&link(path), path).await
            };
            match system::build(wanted.serial, &system, signed).await {
                Ok(()) | Err(system::Error::Unbuilt(_)) => Ok(()),
                Err(error) => Err(error),
            }
        }
        Change::Keep(derivation) => {
            let lacking = store::missing(std::slice::from_ref(&derivation)).await?;
            if !lacking.is_empty() {
                return Err(system::Error::Uncopied(derivation));
            }
            store::root(&link(&derivation), &derivation).await
        }
        Change::Drop(link) => store::unroot(&link).await,
    }
}

/// Signs the closure of `path` with the key whose public half is `key`.
async fn sign(path: &StorePath, key: &PublicKey) -> Result<()> {
    let secret = Zeroizing::new(derive(SIGNER.to_owned(), Kind::Ed25519).await?);
    let secret = secret.as_slice().try_into();
    let secret = secret.map_err(|_| system::Error::Invalid {
        what: "ed25519 key",
        value: "a secret of another length".to_owned(),
    })?;
    store::sign(path, &key.secret(secret)).await
}

/// Returns the name of the link that keeps `path`.
fn link(path: &StorePath) -> String {
    format!("{BUILT}{}", path.hash_part())
}

impl served::Guest for Builder {
    async fn serve(asked: StreamReader<u8>) -> std::result::Result<Contents, Error> {
        let (child, answers) = Child::start(store::nix_store(["--serve"]), Some(asked)).await?;
        Ok(contents(child, answers))
    }
}

impl derivations::Guest for Builder {
    async fn add(
        derivations: Vec<String>,
        answered: StreamReader<u8>,
    ) -> std::result::Result<Contents, Error> {
        let paths = derivations.iter().map(|path| path.parse::<StorePath>());
        let paths = paths.collect::<std::result::Result<Vec<_>, _>>()?;
        let (child, asks) = store::copy(&paths, None, answered).await?;
        Ok(contents(child, asks))
    }
}

/// Returns `written`, the standard output of `child`, as contents that end as the program does. The
/// caller may call again after any failure, as one of a call that was cut short.
fn contents(child: Child, written: StreamReader<u8>) -> Contents {
    let (end, ended) = bindings::wit_future::new(|| {
        Err(Error::Retry(
            "the program was stopped before it ended".to_owned(),
        ))
    });
    wit_bindgen::spawn_local(async move {
        let ended = child.wait().await;
        let ended = ended.map_err(|error| Error::Retry(Report::new(&error).to_string()));
        drop(end.write(ended).await);
    });
    (written, ended)
}

#[cfg(test)]
mod tests {
    use locket::schema::Name;
    use locket::schema::declaration::Envelope;
    use locket::schema::nix::BuildError;
    use locket::schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, path, root};

    use super::*;

    /// Returns the build `name` that a declaration names.
    fn system(name: &str) -> System {
        System {
            path: path(name),
            derivation: path(&format!("{name}.drv")),
        }
    }

    /// Returns what a declaration of `serial` wants that names each build of `builds`.
    fn wanted(serial: u64, builds: &[&str]) -> Wanted {
        Wanted {
            serial,
            builds: builds.iter().map(|name| system(name)).collect(),
            derivations: BTreeSet::new(),
            key: declaration().builder.key,
        }
    }

    /// Returns what is found where `events` are the newest builds, each the name, the serial and
    /// whether it is ready, and the builder has a link to each path of `linked`.
    fn found(events: &[(&str, u64, bool)], linked: &[&str]) -> Found {
        let build = |&(name, serial, ready): &(&str, u64, bool)| {
            let System { derivation, .. } = system(name);
            let failure = BuildError::Rejected("refused".to_owned());
            let build = Build {
                derivation: derivation.clone(),
                serial,
                outcome: if ready { Ok(()) } else { Err(failure) },
            };
            (derivation, build)
        };
        Found {
            links: linked.iter().map(|name| link(&path(name))).collect(),
            builds: events.iter().map(build).collect(),
        }
    }

    #[test]
    fn the_builder_builds_its_own_platform_and_keeps_the_derivations_of_another() {
        let declaration = declaration();
        let seed = root(0).child(&LOCKET);
        let declared = Declared {
            envelope: Envelope::seal(&declaration, &seed).envelope,
            declaration: Arc::new(declaration.clone()),
        };
        let wanted = Wanted::of(&declared);
        let of = |host: &Name| declared.envelope.systems[host].clone();
        let builds = [of(&CLOUD), of(&GUEST), system("site")];
        assert_eq!(wanted.builds, builds.into());
        assert_eq!(wanted.derivations, [of(&LAPTOP).derivation].into());
    }

    #[test]
    fn a_build_that_is_kept_and_published_is_made() {
        let wanted = wanted(2, &["app", "system"]);
        let all = ["app", "system"].map(|name| Change::Build(system(name)));
        assert_eq!(plan(&wanted, &Found::default()), all);
        // Nothing says that a path is signed until its build is published.
        assert_eq!(plan(&wanted, &found(&[], &["app", "system"])), all);
        // The store lost the paths that were ready.
        let ready = [("app", 1, true), ("system", 2, true)];
        assert_eq!(plan(&wanted, &found(&ready, &[])), all);
        assert_eq!(plan(&wanted, &found(&ready, &["app", "system"])), []);
    }

    #[test]
    fn a_failed_build_is_built_again_for_a_newer_declaration_alone() {
        let failed = found(&[("system", 2, false)], &[]);
        assert_eq!(plan(&wanted(2, &["system"]), &failed), []);
        let again = [Change::Build(system("system"))];
        assert_eq!(plan(&wanted(3, &["system"]), &failed), again);
    }

    #[test]
    fn a_link_to_nothing_that_the_newest_declaration_names_is_dropped() {
        let mut wanted = wanted(2, &["system"]);
        wanted.derivations.insert(path("mac.drv"));
        let ready = [("system", 1, true)];
        let old = found(&ready, &["system", "old"]);
        let changes = [
            Change::Keep(path("mac.drv")),
            Change::Drop(link(&path("old"))),
        ];
        assert_eq!(plan(&wanted, &old), changes);
        assert_eq!(plan(&wanted, &found(&ready, &["system", "mac.drv"])), []);
    }
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Builder`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Builder;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "world.wit"],
        world: "locket:builder-component/builder",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:programs/unsafe@3.0.0": ::locket::programs,
            "locket:key/derive@3.0.0": ::locket::key::derive,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Builder with_types_in self);
}
