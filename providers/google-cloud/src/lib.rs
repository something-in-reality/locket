//! `google-cloud`: makes the machines of the locket's Google Cloud projects, and the locket's bucket.
//!
//! A place is a project. The service account whose JSON key the declaration seals to the component needs
//! Compute Admin, Storage Admin and Workload Identity Pool Admin there. What the component makes is the
//! locket's by the label `locket`, the locket's id, or by its [mark](provider::owner) in a description.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use controller::{Change, Controller, Permit, Resources};
use locket::schema::declaration::Declaration;
use locket::schema::{Name, Result};
use locket::{Declared, setting};
use serde::Serialize;

use crate::auth::Access;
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

controller::export!(GoogleCloud::default());

#[derive(Default)]
struct GoogleCloud {
    /// The access token in use, which every look and every step shares.
    access: Rc<RefCell<Option<Access>>>,
}

impl GoogleCloud {
    /// Returns the client of `project`, with the service account's key as the newest declaration has it.
    async fn client(&self, project: &str) -> Result<Client> {
        let key = auth::key(&provider::token().await?)?;
        Ok(Client::new(
            project.to_owned(),
            key,
            Rc::clone(&self.access),
        ))
    }
}

#[derive(Debug, Default)]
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
    /// The pool through which the hosts reach the bucket.
    Pool {},
    /// The locket's bucket.
    Bucket(storage::Stored),
    /// A bucket of another project.
    Elsewhere {},
    /// Whom the pool admits of a host.
    Access(storage::Access),
    /// A folder of the bucket.
    Folder(storage::Folder),
}

#[derive(Debug)]
enum Step {
    Machine(machine::Step),
    Storage(storage::Step),
}

impl Controller for GoogleCloud {
    const NAME: Name = Name::from_static("google-cloud");

    /// A machine may be the database's host.
    const WAITS: bool = false;

    type Wanted = Wanted;
    type State = State;
    type Step = Step;

    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Wanted>> {
        wanted(&declared.declaration)
    }

    async fn find(
        &self,
        project: &str,
        wanted: &Wanted,
        _: &BTreeSet<String>,
    ) -> Result<Resources<State>> {
        let (client, locket) = (self.client(project).await?, locket()?);
        let listed = Listed::read(&client).await?;
        let mut resources = machine::found(&listed, &locket, wanted.machines.keys());
        let storage = wanted.storage.as_ref();
        resources.extend(storage::find(&client, &locket, storage, &listed.buckets).await?);
        Ok(resources)
    }

    fn plan(wanted: &Wanted, found: &Resources<State>) -> Vec<Change<Step>> {
        let machines = machine::plan(&wanted.machines, &wanted.builder, found).into_iter();
        let storage = storage::plan(wanted.storage.as_ref(), found).into_iter();
        let machines = machines.map(|change| change.map(Step::Machine));
        machines
            .chain(storage.map(|change| change.map(Step::Storage)))
            .collect()
    }

    fn remains(name: &str) -> Option<&'static str> {
        match name.split_once(' ')?.0 {
            "machine" => Some("keeps running, and costs"),
            "bucket" => Some("keeps its objects, and costs"),
            _ => None,
        }
    }

    async fn make(&self, project: &str, step: &Step, permit: &Permit) -> Result<()> {
        let (client, locket) = (self.client(project).await?, locket()?);
        let making = Making {
            client: &client,
            locket: &locket,
            permit,
        };
        match step {
            Step::Machine(step) => making.make(step).await?,
            Step::Storage(step) => making.store(step).await?,
        }
        Ok(())
    }
}

fn wanted(declaration: &Declaration) -> Result<BTreeMap<String, Wanted>> {
    let mut wanted: BTreeMap<String, Wanted> = BTreeMap::new();
    let projects = declaration.resources.get(&GoogleCloud::NAME);
    for (project, resources) in projects.into_iter().flatten() {
        let made = wanted.entry(project.clone()).or_default();
        made.builder = declaration.builder.host.to_string();
        for (name, text) in resources {
            match name.split_once(' ') {
                Some(("machine", host)) => {
                    let machine = provider::settings(name, text)?;
                    made.machines.insert(host.to_owned(), machine);
                }
                Some(("bucket", bucket)) => {
                    let (name, bucket) = (bucket.to_owned(), provider::settings(name, text)?);
                    made.storage = Some(storage::Wanted { name, bucket });
                }
                _ => {
                    let why = format!("`{name}` is not a resource of `{}`", GoogleCloud::NAME);
                    return Err(locket::schema::Error::Reject(why));
                }
            }
        }
    }
    Ok(wanted)
}

fn locket() -> Result<Locket> {
    Ok(Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    })
}
