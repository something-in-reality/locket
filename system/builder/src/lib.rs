//! `builder`: builds the system of each host of its own platform, with the components in it, and lets
//! each host copy its own from its store. A host of another platform copies its system's derivation, and
//! builds it. A path has its link once it is there and signed: then a host that asks for it is answered.

use std::collections::BTreeMap;

use bindings::exports::locket::builder::derivations;
use bindings::exports::locket::builder::store::{self as served, Contents};
use controller::{Change, Controller, Facts, Found, Permit, Resources};
use host::log;
use host::store;
use locket::controller::{Build, DERIVATION, Part};
use locket::key::derive::{Kind, derive};
use locket::schema::declaration::System;
use locket::schema::nix::{BUILDER, Kept, PublicKey, SIGNER, StorePath};
use locket::schema::resource::{Resource, Stage};
use locket::schema::setting::HOST;
use locket::types::Error;
use locket::{Process, setting};
use serde_json::Value;
use wit_bindgen::StreamReader;
use zeroize::Zeroizing;

struct Builder;

controller::export!(Builder);

#[derive(Debug, Clone, PartialEq, Eq)]
enum Work {
    Build(System, PublicKey),
    /// The machine that deploys copies the derivation to the builder ([`derivations`]).
    Await(StorePath, PublicKey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Keep(String, Work),
    Drop(String),
}

impl Work {
    /// Returns the work of the resource `name` with its `settings`, a [`Build`].
    fn of(name: &str, settings: Value) -> Result<Work, Error> {
        let build: Result<Build, _> = serde_json::from_value(settings);
        let Build { system, key } = build.map_err(|error| {
            Error::Reject(format!("the settings of `{name}` do not decode: {error}"))
        })?;
        Ok(match name.starts_with(DERIVATION) {
            true => Work::Await(system.derivation, key),
            false => Work::Build(system, key),
        })
    }

    fn path(&self) -> &StorePath {
        match self {
            Work::Build(system, _) => &system.path,
            Work::Await(derivation, _) => derivation,
        }
    }
}

impl Controller for Builder {
    type Place = ();
    type Wanted = BTreeMap<String, Work>;
    type State = Kept;
    type Step = Step;

    async fn wanted(
        &self,
        part: &Part,
        _: &Facts,
    ) -> locket::schema::Result<BTreeMap<String, Self::Wanted>> {
        let places = part.places.clone().into_iter().map(|(host, resources)| {
            let works = resources.into_iter().map(|(name, settings)| {
                let work = Work::of(&name, settings)?;
                Ok((name, work))
            });
            Ok((host, works.collect::<Result<_, Error>>()?))
        });
        places.collect()
    }

    async fn open(&self, _: &str) -> locket::schema::Result<()> {
        Ok(())
    }

    async fn find(&self, _: &(), _: &Self::Wanted) -> locket::schema::Result<Resources<Kept>> {
        let links = store::links(&BUILDER).await?.into_iter();
        let kept = links.map(|(name, path)| (name, Found::ours(Kept { path })));
        Ok(kept.collect())
    }

    /// Returns the derivations first, so that the hosts that wait for them build beside the
    /// builder.
    fn plan(wanted: &Self::Wanted, found: &Resources<Kept>) -> Vec<Change<Kept, Step>> {
        let kept = |name: &str, path: &StorePath| {
            let state = found.get(name).map(|found| &found.state);
            state.is_some_and(|kept| kept.path == *path)
        };
        let lacking = wanted.iter();
        let lacking = lacking.filter(|(name, work)| !kept(name, work.path()));
        let (awaited, built): (Vec<_>, Vec<_>) =
            lacking.partition(|(_, work)| matches!(work, Work::Await(..)));
        let keeps = awaited.into_iter().chain(built).map(|(name, work)| {
            let path = work.path().clone();
            Change::to(
                name,
                Kept { path },
                vec![Step::Keep(name.clone(), work.clone())],
            )
        });
        let gone = found.keys().filter(|name| !wanted.contains_key(*name));
        let drops = gone.map(|name| Change::delete(name, vec![Step::Drop(name.clone())]));
        keeps.chain(drops).collect()
    }

    async fn make(&self, _: &(), step: &Step, _: &Permit) -> locket::schema::Result<()> {
        match step {
            Step::Keep(name, work) => keep(name, work).await?,
            Step::Drop(name) => store::unlink(&BUILDER, name).await?,
        }
        Ok(())
    }
}

async fn keep(name: &str, work: &Work) -> host::Result<()> {
    let key = match work {
        Work::Build(system, key) => {
            store::realise(system).await?;
            key
        }
        Work::Await(derivation, key) => {
            let lacking = store::missing(std::slice::from_ref(derivation)).await?;
            if !lacking.is_empty() {
                return Err(host::Error::Uncopied(derivation.clone()));
            }
            key
        }
    };
    sign(work.path(), key).await?;
    store::link(&BUILDER, name, work.path()).await
}

/// Signs `path` and its closure, so that every host takes them. The builder vouches for what its
/// store records, and compares no path's contents with its name: every build is made from the same
/// store.
async fn sign(path: &StorePath, key: &PublicKey) -> host::Result<()> {
    let secret = Zeroizing::new(derive(SIGNER.to_owned(), Kind::Ed25519).await?);
    let secret = secret.as_slice().try_into();
    let secret = secret.map_err(|_| host::Error::Invalid {
        what: "ed25519 key",
        value: "a secret of another length".to_owned(),
    })?;
    store::sign(path, &key.secret(secret)).await
}

impl served::Guest for Builder {
    async fn built(name: String, path: String, serial: u64) -> Result<(), Error> {
        let path: StorePath = path.parse()?;
        let host: String = setting(HOST)?;
        let built = |resource: &Resource| {
            let found = resource.found.as_deref().map(serde_json::from_str::<Kept>);
            if matches!(found, Some(Ok(kept)) if kept.path == path) {
                return Some(Ok(()));
            }
            match &resource.stage {
                Stage::Refused { why, .. } if resource.serial >= serial => {
                    Some(Err(Error::Reject(why.clone())))
                }
                _ => None,
            }
        };
        controller::until(&host, &name, built).await?
    }

    async fn serve(asked: Contents) -> Result<Contents, Error> {
        let (process, answers) = log::start(store::nix_store(["--serve"]), Some(asked)).await?;
        Ok(contents(process, answers))
    }
}

impl derivations::Guest for Builder {
    async fn add(derivations: Vec<String>, answered: Contents) -> Result<Contents, Error> {
        let paths = derivations.iter().map(|path| path.parse::<StorePath>());
        let paths = paths.collect::<Result<Vec<_>, _>>()?;
        let (process, asks) = store::copy(&paths, None, answered).await?;
        Ok(contents(process, asks))
    }
}

/// Returns `written`, the output of `process`, as contents that end as the program does: a failure of
/// its own is final, and one that was stopped may be run again.
fn contents(process: Process, written: StreamReader<u8>) -> Contents {
    let (end, ended) = bindings::wit_future::new(|| {
        Err(Error::Retry(
            "the program was stopped before it ended".to_owned(),
        ))
    });
    wit_bindgen::spawn_local(async move {
        let ended = process.wait().await.map_err(Error::from);
        drop(end.write(ended).await);
    });
    (written, ended)
}

#[cfg(test)]
mod tests {
    use controller::test::plans_once;
    use locket::schema::test::path;

    use super::*;

    #[test]
    fn the_builder_copies_before_it_builds_and_drops_what_is_not_wanted() {
        let kept = |name: &str| (name.to_owned(), Found::ours(Kept { path: path(name) }));
        let found: Resources<Kept> = ["kept", "gone"].map(kept).into();
        let key = PublicKey::of("builds".to_owned(), &[7; 32]);
        let awaited = |name: &str| (name.to_owned(), Work::Await(path(name), key.clone()));
        let wanted = BTreeMap::from(["kept", "new"].map(awaited));
        plans_once::<Builder>(&wanted, &found);
        let changes = Builder::plan(&wanted, &found).into_iter();
        let changes = changes.map(|change| (change.resource, change.to.is_some()));
        let planned = [("new".to_owned(), true), ("gone".to_owned(), false)];
        assert_eq!(changes.collect::<Vec<_>>(), planned);
    }
}

mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Builder;

    wit_bindgen::generate!({
        inline: "
            package locket:exported;

            world exported {
                export locket:builder/derivations@3.0.0;
                export locket:builder/store@3.0.0;
            }
        ",
        path: ["../../core/locket/wit"],
        with: { "locket:kernel/types@3.0.0": ::locket::types },
    });

    export!(Builder with_types_in self);
}
