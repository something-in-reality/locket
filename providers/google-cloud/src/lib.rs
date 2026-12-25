//! `google-cloud`: makes the machines of the locket's Google Cloud projects, and the locket's bucket.
//!
//! A place is a project. The service account whose JSON key the declaration seals to the component needs
//! Compute Admin and Storage Admin there. What the component makes is the
//! locket's by the label `locket`, the locket's id, or by its [mark](provider::owner) in a description.

use std::collections::BTreeMap;

use controller::{Change, Controller, Facts, Permit, Resources};
use locket::schema::Result;
use locket::schema::setting::{LOCKET, LOCKET_ID};
use locket::{Declared, setting};
use serde::Serialize;

use crate::client::Client;
use crate::machine::{Listed, Locket, Making};

mod archive;
mod auth;
mod client;
mod error;
mod machine;
mod settings;
mod storage;
mod wire;

controller::export!(GoogleCloud);

struct GoogleCloud;

/// A project that is open.
struct Place {
    client: Client,
    locket: Locket,
}

#[derive(Debug, Default, PartialEq)]
struct Wanted {
    /// The locket's builder, on which this controller runs.
    builder: String,
    /// By host.
    machines: BTreeMap<String, machine::Wanted>,
    /// The locket's bucket, if it is in the project.
    storage: Option<storage::Wanted>,
}

/// What a resource is like. Its name says which kind it is of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum State {
    /// The network of the locket's machines.
    Network {},
    /// A host's machine, or what is left of one.
    Machine(machine::Machine),
    /// The locket's bucket.
    Bucket(storage::Stored),
    /// A bucket of another project.
    Elsewhere {},
}

#[derive(Debug)]
enum Step {
    Machine(machine::Step),
    Storage(storage::Step),
}

impl Controller for GoogleCloud {
    type Place = Place;
    type Wanted = Wanted;
    type State = State;
    type Step = Step;

    async fn wanted(&self, declared: &Declared, _: &Facts) -> Result<BTreeMap<String, Wanted>> {
        wanted(declared)
    }

    async fn open(&self, project: &str) -> Result<Place> {
        let key = auth::key(&provider::token().await?)?;
        let client = Client::open(project.to_owned(), &key).await?;
        let locket = Locket {
            name: setting(LOCKET)?,
            id: setting(LOCKET_ID)?,
        };
        Ok(Place { client, locket })
    }

    async fn find(&self, place: &Place, wanted: &Wanted) -> Result<Resources<State>> {
        let Place { client, locket } = place;
        let storage = wanted.storage.as_ref();
        let listed = Listed::read(client).await?;
        let mut resources = machine::found(&listed, locket, wanted.machines.keys());
        resources.extend(storage::buckets(client, locket, storage, &listed.buckets).await?);
        Ok(resources)
    }

    fn plan(wanted: &Wanted, found: &Resources<State>) -> Vec<Change<State, Step>> {
        let machines = machine::plan(&wanted.machines, &wanted.builder, found).into_iter();
        let storage = storage::plan(wanted.storage.as_ref(), found).into_iter();
        let machines = machines.map(|change| change.map(Step::Machine));
        machines
            .chain(storage.map(|change| change.map(Step::Storage)))
            .collect()
    }

    async fn make(&self, place: &Place, step: &Step, permit: &Permit) -> Result<()> {
        let Place { client, locket } = place;
        let making = Making {
            client,
            locket,
            permit,
        };
        match step {
            Step::Machine(step) => making.make(step).await?,
            Step::Storage(step) => making.store(step).await?,
        }
        Ok(())
    }
}

fn wanted(declared: &Declared) -> Result<BTreeMap<String, Wanted>> {
    let mut wanted: BTreeMap<String, Wanted> = BTreeMap::new();
    let projects = provider::places(declared)?;
    for (project, resources) in projects.into_iter().flatten() {
        let made = wanted.entry(project.clone()).or_default();
        made.builder = declared.declaration.builder.host.to_string();
        for (name, settings) in resources {
            match name.split_once(' ') {
                Some(("machine", host)) => {
                    let machine = provider::settings(name, settings)?;
                    made.machines.insert(host.to_owned(), machine);
                }
                Some(("bucket", bucket)) => {
                    let (name, settings) = (bucket.to_owned(), provider::settings(name, settings)?);
                    made.storage = Some(storage::Wanted { name, settings });
                }
                _ => {
                    let why = format!("`{name}` is not a resource of `{project}`");
                    return Err(locket::schema::Error::Reject(why));
                }
            }
        }
    }
    Ok(wanted)
}
