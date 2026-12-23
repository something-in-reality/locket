//! `builder`: builds each app that the newest declaration names, and the system of each host of its
//! own platform, and lets each host copy them from its store.
//!
//! It is a [`Controller`] with one place, its own host, and a thing for each path that it keeps
//! there: `app <name>`, `system <host>`, and `derivation <host>` for a host of another platform,
//! which copies the derivation and builds its system itself. A thing is found if the builder has a
//! link of its name, against nix's garbage collector, and it is made once the link leads to the
//! declared path. A build gets its link once nix has realised it and the builder has signed its
//! closure, so what a host reads of a thing on `locket.thing.v1` is that the path is ready to copy,
//! or why it was refused. The collector may delete what the newest declaration does not name.
//!
//! The key that signs is the one it derives through `locket:key` for [`SIGNER`], whose public half
//! the declaration names. nix reads it from its standard input, and it is written nowhere.
//!
//! It exports `locket:builder/store`, over which a host's nix copies a path and its closure:
//! `nix-store --serve`, which reads the store and refuses every write. It exports
//! `locket:builder/derivations`, over which a machine that deploys gives it the derivations it
//! lacks: its own nix copies them from the caller's store, and checks each as any copy does.

use std::collections::BTreeMap;

use bindings::exports::locket::builder::derivations;
use bindings::exports::locket::builder::store::{self as served, Contents};
use bindings::exports::locket::controller::look;
use bindings::exports::wasi::cli::run;
use controller::{Change, Controller, Found, Permit, Things};
use locket::Declared;
use locket::key::derive::{Kind, derive};
use locket::schema::declaration::System;
use locket::schema::nix::{BUILDER, Kept, PublicKey, SIGNER, StorePath};
use locket::schema::{Name, Report};
use locket::types::Error;
use system::log::Child;
use system::store;
use wit_bindgen::StreamReader;
use zeroize::Zeroizing;

/// The component: it exports `wasi:cli/run`, `locket:builder/derivations` and
/// `locket:builder/store`.
struct Builder;

impl run::Guest for Builder {
    async fn run() -> Result<(), ()> {
        let Err(error) = controller::run(Builder).await;
        eprintln!("builder stopped: {}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Builder {
    async fn look(declaration: Vec<u8>) -> Result<Vec<Vec<u8>>, Error> {
        controller::look(Builder, declaration).await
    }
}

/// What a declaration wants of the builder.
#[derive(Debug, Default)]
struct Wanted {
    /// What it keeps, by the name of the thing.
    keeps: BTreeMap<String, Work>,
    /// Whether that is all, or only what the envelope of a declaration that it does not read names.
    all: bool,
}

/// How the builder comes to keep a path.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Work {
    /// It builds the system, and signs it with the key of this public half.
    Build(System, PublicKey),
    /// A machine that deploys copies the derivation to it.
    Await(StorePath),
}

/// One step of a change.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    /// Does the work, and makes the link of this name.
    Keep(String, Work),
    /// Removes the link of this name.
    Drop(String),
}

impl Work {
    /// Returns the path that the builder keeps.
    fn path(&self) -> &StorePath {
        match self {
            Work::Build(system, _) => &system.path,
            Work::Await(derivation) => derivation,
        }
    }
}

impl Wanted {
    /// Returns what `declared` wants of the builder. The platform of a host is the one that the
    /// declaration it reads gives, and a host that this declaration lacks builds its own system.
    fn of(declared: &Declared) -> Wanted {
        let declaration = &declared.declaration;
        let build = |system| Work::Build(system, declaration.builder.key.clone());
        let systems = declared.envelope.systems.iter().map(|(host, system)| {
            if declaration.builds_own(host) {
                let derivation = system.derivation.clone();
                (system::derivation(host), Work::Await(derivation))
            } else {
                (system::system(host), build(system.clone()))
            }
        });
        let all = !declared.unread();
        let apps = declaration.components.iter().filter(|_| all);
        let apps = apps.filter_map(|(name, component)| {
            let built = System::from(component.built()?);
            Some((system::app(name), build(built)))
        });
        let keeps = systems.chain(apps).collect();
        Wanted { keeps, all }
    }
}

impl Controller for Builder {
    const NAME: Name = BUILDER;

    // What it builds may be what repairs the database's host.
    const WAITS: bool = false;
    const OUTSIDE: bool = false;

    type Wanted = Wanted;
    type State = Kept;
    type Step = Step;

    async fn wanted(
        &self,
        declared: &Declared,
    ) -> locket::schema::Result<BTreeMap<String, Wanted>> {
        let host = &declared.declaration.builder.host;
        Ok([(host.to_string(), Wanted::of(declared))].into())
    }

    async fn find(&self, _: &str, _: &Wanted) -> locket::schema::Result<Things<Kept>> {
        let links = store::links(&BUILDER).await?.into_iter();
        let kept = links.map(|(name, path)| (name, Found::ours(Kept { path })));
        Ok(kept.collect())
    }

    /// Returns the derivations to keep, so that the hosts that wait for them build beside the
    /// builder, then the builds, and then what is no longer kept.
    fn plan(wanted: &Wanted, found: &Things<Kept>) -> Vec<Change<Step>> {
        let kept = |name: &str, path: &StorePath| {
            let state = found.get(name).map(|found| &found.state);
            state.is_some_and(|kept| kept.path == *path)
        };
        let lacking = wanted
            .keeps
            .iter()
            .filter(|(name, work)| !kept(name, work.path()));
        let (awaited, built): (Vec<_>, Vec<_>) =
            lacking.partition(|(_, work)| matches!(work, Work::Await(_)));
        let keeps = awaited.into_iter().chain(built).map(|(name, work)| {
            let path = work.path().clone();
            Change::to(
                name,
                &Kept { path },
                vec![Step::Keep(name.clone(), work.clone())],
            )
        });
        let gone = found
            .keys()
            .filter(|name| wanted.all && !wanted.keeps.contains_key(*name));
        let drops = gone.map(|name| Change::delete(name, vec![Step::Drop(name.clone())]));
        keeps.chain(drops).collect()
    }

    async fn make(&self, _: &str, step: &Step, _: &Permit) -> locket::schema::Result<()> {
        match step {
            Step::Keep(name, work) => keep(name, work).await?,
            Step::Drop(name) => store::unlink(&BUILDER, name).await?,
        }
        Ok(())
    }
}

/// Does `work`, and makes the link `name` lead to its path.
///
/// # Errors
///
/// Returns [`system::Error::Uncopied`] where a derivation is not in the store yet, and the errors of
/// nix and of the links.
async fn keep(name: &str, work: &Work) -> system::Result<()> {
    match work {
        Work::Build(system, key) => {
            system::realise(system).await?;
            sign(&system.path, key).await?;
        }
        Work::Await(derivation) => {
            let lacking = store::missing(std::slice::from_ref(derivation)).await?;
            if !lacking.is_empty() {
                return Err(system::Error::Uncopied(derivation.clone()));
            }
        }
    }
    store::link(&BUILDER, name, work.path()).await
}

/// Signs the closure of `path` with the key whose public half is `key`.
async fn sign(path: &StorePath, key: &PublicKey) -> system::Result<()> {
    let secret = Zeroizing::new(derive(SIGNER.to_owned(), Kind::Ed25519).await?);
    let secret = secret.as_slice().try_into();
    let secret = secret.map_err(|_| system::Error::Invalid {
        what: "ed25519 key",
        value: "a secret of another length".to_owned(),
    })?;
    store::sign(path, &key.secret(secret)).await
}

impl served::Guest for Builder {
    async fn serve(asked: StreamReader<u8>) -> Result<Contents, Error> {
        let (child, answers) = Child::start(store::nix_store(["--serve"]), Some(asked)).await?;
        Ok(contents(child, answers))
    }
}

impl derivations::Guest for Builder {
    async fn add(derivations: Vec<String>, answered: StreamReader<u8>) -> Result<Contents, Error> {
        let paths = derivations.iter().map(|path| path.parse::<StorePath>());
        let paths = paths.collect::<Result<Vec<_>, _>>()?;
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
    use std::sync::Arc;

    use locket::schema::declaration::{Envelope, FORMAT};
    use locket::schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, path, root};

    use super::*;

    /// Returns the canonical declaration, whose envelope has `format`, and where that is a newer one,
    /// a newer serial.
    fn declared(format: u32) -> Declared {
        let mut newest = declaration();
        newest.serial += u64::from(format != FORMAT);
        let mut envelope = Envelope::seal(&newest, &root(0).child(&LOCKET)).envelope;
        envelope.format = format;
        Declared {
            envelope,
            declaration: Arc::new(declaration()),
        }
    }

    /// Returns the links `kept` as they are found, each by its name.
    fn found(kept: &[(&str, &StorePath)]) -> Things<Kept> {
        let kept = kept.iter().map(|&(name, path)| {
            let path = path.clone();
            (name.to_owned(), Found::ours(Kept { path }))
        });
        kept.collect()
    }

    /// Returns the name of each thing that is planned, and whether it is dropped.
    fn planned(wanted: &Wanted, found: &Things<Kept>) -> Vec<(String, bool)> {
        let changes = Builder::plan(wanted, found).into_iter();
        changes
            .map(|change| (change.thing, change.to.is_none()))
            .collect()
    }

    #[test]
    fn the_builder_builds_its_own_platform_and_awaits_the_derivations_of_another() {
        let declared = declared(FORMAT);
        let key = &declared.declaration.builder.key;
        let of = |host: Name| declared.envelope.systems[&host].clone();
        let site = System {
            path: path("site"),
            derivation: path("site.drv"),
        };
        let built = |name: &str, system| (name.to_owned(), Work::Build(system, key.clone()));
        let awaited = Work::Await(of(LAPTOP).derivation);
        let expected = [
            built("app site", site),
            ("derivation laptop".to_owned(), awaited),
            built("system cloud", of(CLOUD)),
            built("system guest", of(GUEST)),
        ];
        assert_eq!(Wanted::of(&declared).keeps, expected.into());
    }

    #[test]
    fn a_thing_is_kept_again_if_its_link_leads_elsewhere_and_dropped_if_it_is_not_declared() {
        let wanted = Wanted::of(&declared(FORMAT));
        let lacking = |names: &[&str]| -> Vec<_> {
            names.iter().map(|&name| (name.to_owned(), false)).collect()
        };
        let all = [
            "derivation laptop",
            "app site",
            "system cloud",
            "system guest",
        ];
        assert_eq!(planned(&wanted, &found(&[])), lacking(&all));
        let made: Vec<_> = wanted
            .keeps
            .iter()
            .map(|(name, work)| (name.as_str(), work.path()))
            .collect();
        assert_eq!(planned(&wanted, &found(&made)), []);
        let old = path("old");
        let mut changed = found(&made);
        changed.extend(found(&[("app site", &old), ("app gone", &old)]));
        let expected = [
            ("app site".to_owned(), false),
            ("app gone".to_owned(), true),
        ];
        assert_eq!(planned(&wanted, &changed), expected);
    }

    #[test]
    fn a_declaration_that_is_not_read_drops_no_app() {
        let wanted = Wanted::of(&declared(FORMAT + 1));
        assert!(!wanted.keeps.contains_key("app site"));
        let site = path("site");
        let planned = planned(&wanted, &found(&[("app site", &site)]));
        assert!(planned.iter().all(|(_, dropped)| !dropped), "{planned:?}");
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
        path: ["../../core/locket/wit", "world.wit"],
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
