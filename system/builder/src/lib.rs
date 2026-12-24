//! `builder`: builds each app, and the system of each host of its own platform, and lets each host
//! copy them from its store. A host of another platform copies its system's derivation, and builds
//! it. A path has its link once it is there and signed: then a host that asks for it is answered.

use std::collections::BTreeMap;

use bindings::exports::locket::builder::derivations;
use bindings::exports::locket::builder::store::{self as served, Contents};
use controller::{Change, Controller, Facts, Found, Permit, Resources};
use host::log;
use host::store;
use locket::key::derive::{Kind, derive};
use locket::schema::declaration::System;
use locket::schema::nix::{BUILDER, Kept, PublicKey, SIGNER, StorePath};
use locket::schema::resource::{Resource, Stage};
use locket::schema::setting::HOST;
use locket::schema::{Name, Report};
use locket::types::Error;
use locket::{Declared, Process, setting};
use wit_bindgen::StreamReader;
use zeroize::Zeroizing;

struct Builder;

controller::export!(Builder);

#[derive(Debug, Default, PartialEq, Eq)]
struct Wanted {
    keeps: BTreeMap<String, Work>,
    /// Whether that is all, or only what is named by the envelope of a declaration of another
    /// release.
    all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Work {
    Build(System, PublicKey),
    /// The machine that deploys copies the derivation to the builder ([`derivations`]).
    Await(StorePath),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Step {
    Keep(String, Work),
    Drop(String),
}

impl Work {
    fn path(&self) -> &StorePath {
        match self {
            Work::Build(system, _) => &system.path,
            Work::Await(derivation) => derivation,
        }
    }
}

impl Wanted {
    /// Returns what `declared` wants. A host that only its envelope names, which another release
    /// made, builds its own system.
    fn of(declared: &Declared) -> Wanted {
        let declaration = &declared.declaration;
        let build = |system| Work::Build(system, declaration.builder.key.clone());
        let systems = declared.envelope.systems.iter().map(|(host, system)| {
            if declaration.builds_own(host) {
                let derivation = system.derivation.clone();
                (host::derivation(host), Work::Await(derivation))
            } else {
                (host::system(host), build(system.clone()))
            }
        });
        let all = !declared.by_another_release();
        let apps = declaration.components.iter().filter(|_| all);
        let apps = apps.filter_map(|(name, component)| {
            let built = System::from(component.built()?);
            Some((host::app(name), build(built)))
        });
        let keeps = systems.chain(apps).collect();
        Wanted { keeps, all }
    }
}

impl Controller for Builder {
    const NAME: Name = BUILDER;

    type Wanted = Wanted;
    type State = Kept;
    type Step = Step;

    async fn wanted(
        &self,
        declared: &Declared,
        _: &Facts,
    ) -> locket::schema::Result<BTreeMap<String, Wanted>> {
        let host = &declared.declaration.builder.host;
        Ok([(host.to_string(), Wanted::of(declared))].into())
    }

    async fn find(&self, _: &str, _: &Wanted) -> locket::schema::Result<Resources<Kept>> {
        let links = store::links(&BUILDER).await?.into_iter();
        let kept = links.map(|(name, path)| (name, Found::ours(Kept { path })));
        Ok(kept.collect())
    }

    /// Returns the derivations first, so that the hosts that wait for them build beside the
    /// builder.
    fn plan(wanted: &Wanted, found: &Resources<Kept>) -> Vec<Change<Kept, Step>> {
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
                Kept { path },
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

async fn keep(name: &str, work: &Work) -> host::Result<()> {
    match work {
        Work::Build(system, key) => {
            host::realise(system).await?;
            sign(&system.path, key).await?;
        }
        Work::Await(derivation) => {
            let lacking = store::missing(std::slice::from_ref(derivation)).await?;
            if !lacking.is_empty() {
                return Err(host::Error::Uncopied(derivation.clone()));
            }
        }
    }
    store::link(&BUILDER, name, work.path()).await
}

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
                Stage::Refused(_, why) if resource.serial >= serial => {
                    Some(Err(Error::Reject(why.clone())))
                }
                _ => None,
            }
        };
        controller::until::<Builder, _>(&host, &name, built).await?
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

/// Returns `written`, the output of `process`, as contents that end as the program does. Any failure
/// may pass, as that of a call that was cut short does.
fn contents(process: Process, written: StreamReader<u8>) -> Contents {
    let (end, ended) = bindings::wit_future::new(|| {
        Err(Error::Retry(
            "the program was stopped before it ended".to_owned(),
        ))
    });
    wit_bindgen::spawn_local(async move {
        let ended = process.wait().await;
        let ended = ended.map_err(|error| Error::Retry(Report::new(&error).to_string()));
        drop(end.write(ended).await);
    });
    (written, ended)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use controller::test::plans_once;
    use locket::schema::declaration::{Declaration, Envelope};
    use locket::schema::test::{LOCKET, path, root};

    use super::*;

    /// Returns the apps that the builder drops, of `site` and one that is gone, where the newest
    /// declaration is `serial`.
    fn dropped(serial: u64) -> Vec<String> {
        let newest = Declaration {
            serial,
            ..Declaration::default()
        };
        let declared = Declared {
            envelope: Envelope::seal(&newest, &root(0).child(&LOCKET)).envelope,
            declaration: Arc::new(Declaration::default()),
        };
        let kept = |name: &str| (name.to_owned(), Found::ours(Kept { path: path("old") }));
        let found: Resources<Kept> = ["app site", "app gone"].map(kept).into();
        let wanted = Wanted::of(&declared);
        plans_once::<Builder>(&wanted, &found);
        let changes = Builder::plan(&wanted, &found).into_iter();
        let dropped = changes.filter(|change| change.to.is_none());
        dropped.map(|change| change.resource).collect()
    }

    #[test]
    fn the_builder_drops_what_has_gone_and_no_app_where_it_cannot_read_the_newest() {
        assert_eq!(dropped(1), ["app gone"]);
        assert!(dropped(2).is_empty());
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
