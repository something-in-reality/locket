//! `google-cloud`: makes the machines of the locket's Google Cloud projects, and buckets in them.
//!
//! It is a [`Maker`] whose place is a project, `accounts.google-cloud.<project>`, and whose things are
//! the machines of the hosts whose `machine.google-cloud.account` is the project, and the locket's
//! network there ([`machine`]). It runs on the builder's host, and calls Google's APIs through
//! `wasi:http/client` as the service account whose JSON key the declaration seals to it, which needs
//! Compute Admin and Storage Admin in each project. It obtains the service account's access token for each
//! step.
//!
//! A new machine's disk is its platform's image with its host's credential written on it
//! ([`infrastructure::disk`]). The instance boots, reads its credential, and joins the locket.
//!
//! It also exports `locket:infrastructure/bucket`, for the command's kernel, where it makes nothing. A
//! host's bucket is a Cloud Storage bucket, `<project>-<locket>-<host>-<name>`.
//!
//! What it makes is labelled `locket` with the locket's id in z-base-32, or names the locket as its
//! [owner](infrastructure::owner) in its description. A name that it needs and that exists in the project
//! without the mark is someone else's, which it never changes.

use std::collections::BTreeMap;

use bindings::exports::locket::infrastructure::bucket::Guest as Buckets;
use bindings::exports::locket::maker::look;
use bindings::exports::wasi::cli::run;
use locket::schema::provider::bucket::{Bucket, BucketAccess};
use locket::schema::provider::{Account, Change, Outcome};
use locket::schema::setting::{HOST, TOKEN};
use locket::schema::{Name, Report, Result};
use locket::{Declared, setting, types};
use maker::{Maker, Permit, Things};

use crate::account::Settings;
use crate::bucket::Stored;
use crate::client::Client;
use crate::error::Error;
use crate::machine::{Listed, Locket, Making, State, Step, Wanted};
use crate::project::{Project, Stores};

mod account;
mod archive;
mod auth;
mod bucket;
mod client;
mod error;
mod machine;
mod pool;
mod project;
mod settings;
mod wire;

/// The component: the maker of the projects' machines, and `locket:infrastructure/bucket`.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
        if setting::<String>(HOST).is_err() {
            // The command's kernel is no host. It only calls `locket:infrastructure/bucket`.
            return std::future::pending().await;
        }
        let Err(error) = maker::run(GoogleCloud).await;
        eprintln!("google-cloud stopped: {}", Report::new(&error));
        Err(())
    }
}

impl look::Guest for Component {
    async fn look(declaration: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        maker::look(GoogleCloud, declaration).await
    }
}

/// The maker of the projects' machines.
struct GoogleCloud;

impl Maker for GoogleCloud {
    const NAME: Name = Name::from_static("google-cloud");

    /// A machine may be the database's host.
    const WAITS: bool = false;

    type Wanted = BTreeMap<String, Wanted>;
    type State = State;
    type Step = Step;

    /// Returns the machines that `declared` places in each project, by host.
    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Self::Wanted>> {
        let declaration = &declared.declaration;
        let projects = declaration.accounts.get(&Self::NAME).into_iter().flatten();
        let mut wanted: BTreeMap<String, Self::Wanted> = projects
            .map(|(project, _)| (project.clone(), BTreeMap::new()))
            .collect();
        for (host, declared) in &declaration.hosts {
            let machine = declared.machine.as_ref();
            let Some(machine) = machine.filter(|machine| machine.provider == Self::NAME) else {
                continue;
            };
            let made = Wanted {
                platform: declared.platform,
                settings: infrastructure::settings(
                    &format!("machine `{host}`"),
                    &machine.settings,
                )?,
                ports: machine.ports.clone(),
                image: machine.image.clone(),
            };
            let project = wanted.entry(machine.place.clone()).or_default();
            project.insert(host.to_string(), made);
        }
        Ok(wanted)
    }

    async fn find(&self, project: &str, wanted: &Self::Wanted) -> Result<Things<State>> {
        let listed = Listed::read(&client(project).await?).await?;
        Ok(machine::found(&listed, &locket()?, wanted.keys()))
    }

    fn plan(wanted: &Self::Wanted, found: &Things<State>) -> Vec<maker::Change<Step>> {
        machine::plan(wanted, found)
    }

    async fn make(&self, project: &str, step: &Step, _: &Permit) -> Result<()> {
        let (client, locket) = (client(project).await?, locket()?);
        let making = Making {
            client: &client,
            locket: &locket,
        };
        Ok(making.make(step).await?)
    }
}

/// Returns a client of `project`, as the service account whose key the declaration seals to the component.
async fn client(project: &str) -> Result<Client> {
    let key = auth::key(&infrastructure::token().await?)?;
    Ok(Client::new(project.to_owned(), key))
}

impl Buckets for Component {
    async fn plan(
        account: Account,
        buckets: Vec<Bucket>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        let (project, stores) = stores(&account, &buckets)?;
        infrastructure::plan::<project::Buckets>(&project, &stores).await
    }

    async fn apply(
        account: Account,
        buckets: Vec<Bucket>,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let (project, stores) = stores(&account, &buckets)?;
        infrastructure::apply::<project::Buckets>(&project, &stores, &consented, ()).await
    }

    async fn access(
        account: Account,
        buckets: Vec<Bucket>,
    ) -> std::result::Result<Vec<BucketAccess>, types::Error> {
        if buckets.is_empty() {
            return Ok(Vec::new());
        }
        let (project, stored) = stored(&account, &buckets)?;
        let number = project.number().await?;
        let locket = locket()?;
        let access = buckets.iter().zip(&stored).flat_map(|(bucket, stored)| {
            let writers = bucket.writers.iter();
            writers.map(|writer| bucket::access(bucket, writer, stored, &number, &locket))
        });
        Ok(access.collect())
    }
}

/// Returns the locket named by the settings.
fn locket() -> Result<Locket> {
    Ok(Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    })
}

/// Returns the project `account`, accessed as the service account whose key is in the settings.
fn project(account: &Account) -> Result<Project> {
    let key = auth::key(&setting::<String>(TOKEN)?)?;
    Ok(Project::new(account.name.clone(), key, locket()?))
}

/// Returns the project `account`, and what it needs for `buckets`: the Cloud Storage bucket for
/// each, then the locket's pool with a provider for each writer, then each writer's binding to
/// its bucket ([`pool`]).
///
/// # Errors
///
/// Returns the errors of [`stored`] and of [`pool::configured`].
fn stores(account: &Account, buckets: &[Bucket]) -> Result<(Project, Vec<Stores>)> {
    let (project, stored) = stored(account, buckets)?;
    let pools = pool::configured(buckets, &locket()?)?;
    let bindings = pool::bindings(buckets, &stored);
    let stores = (stored.into_iter().map(Stores::Bucket))
        .chain(pools.into_iter().map(Stores::Pool))
        .chain(bindings.into_iter().map(Stores::Binding));
    Ok((project, stores.collect()))
}

/// Returns the project `account`, and the Cloud Storage bucket in that project for each of
/// `buckets`.
///
/// # Errors
///
/// Returns [`infrastructure::Error::Settings`] if the account's settings are malformed, and
/// [`Error::NoBuckets`] if they have no `buckets` and `buckets` is not empty.
fn stored(account: &Account, buckets: &[Bucket]) -> Result<(Project, Vec<Stored>)> {
    let what = format!("project `{}`", account.name);
    let settings: Settings = infrastructure::settings(&what, &account.settings)?;
    let locket = locket()?;
    let stored = buckets.iter().map(|configured| {
        bucket::configured(
            configured,
            &account.name,
            &locket,
            settings.buckets.as_ref(),
        )
    });
    Ok((project(account)?, stored.collect::<Result<_, Error>>()?))
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "world.wit"],
        world: "locket:google-cloud-component/google-cloud",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:kernel/host@3.0.0": ::locket::host,
            "locket:database/types@3.0.0": ::locket::database::types,
            "locket:database/read@3.0.0": ::locket::database::read,
            "locket:database/write@3.0.0": ::locket::database::write,
            "locket:key/open@3.0.0": ::locket::key::open,
            "locket:infrastructure/types@3.0.0": ::locket::schema::provider::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
        },
    });

    export!(Component with_types_in self);
}
