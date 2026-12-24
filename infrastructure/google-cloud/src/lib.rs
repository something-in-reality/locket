//! `google-cloud`: makes the machines and the buckets of the locket's Google Cloud projects.
//!
//! A place is a project. The service account whose JSON key the declaration seals to the component needs
//! Compute Admin, Storage Admin, Workload Identity Pool Admin and Browser there. What the component makes
//! is the locket's by the label `locket`, the locket's id, or by its [mark](provider::owner) in a
//! description.

use std::collections::{BTreeMap, BTreeSet};

use controller::{Change, Controller, Permit, Things};
use locket::schema::declaration::Declaration;
use locket::schema::{Name, Result};
use locket::{Declared, setting};
use serde::Serialize;

use crate::client::Client;
use crate::machine::{Listed, Locket, Making};

mod account;
mod archive;
mod auth;
mod bucket;
mod client;
mod error;
mod machine;
mod settings;
mod wire;

controller::export!(GoogleCloud);

struct GoogleCloud;

#[derive(Debug, Default)]
struct Wanted {
    /// The locket's builder, on which this controller runs.
    builder: String,
    /// By host.
    machines: BTreeMap<String, machine::Wanted>,
    /// By name.
    buckets: BTreeMap<String, bucket::Wanted>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum State {
    /// The network of the locket's machines.
    Network,
    /// A host's machine, or what is left of one.
    Machine(machine::Machine),
    /// The pool through which hosts write their buckets.
    Pool,
    /// A host's bucket, or what is left of one.
    Bucket(bucket::Bucket),
}

#[derive(Debug)]
enum Step {
    Machine(machine::Step),
    Bucket(bucket::Step),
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
    ) -> Result<Things<State>> {
        let (client, locket) = (client(project).await?, locket()?);
        let listed = Listed::read(&client).await?;
        let mut things = machine::found(&listed, &locket, wanted.machines.keys());
        let buckets = wanted.buckets.keys();
        things.extend(bucket::find(&client, &locket, buckets, &listed.buckets).await?);
        Ok(things)
    }

    fn plan(wanted: &Wanted, found: &Things<State>) -> Vec<Change<Step>> {
        let machines = machine::plan(&wanted.machines, &wanted.builder, found).into_iter();
        let buckets = bucket::plan(&wanted.buckets, found).into_iter();
        let machines = machines.map(|change| change.map(Step::Machine));
        machines
            .chain(buckets.map(|change| change.map(Step::Bucket)))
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
        let (client, locket) = (client(project).await?, locket()?);
        let making = Making {
            client: &client,
            locket: &locket,
            permit,
        };
        match step {
            Step::Machine(step) => making.make(step).await?,
            Step::Bucket(step) => making.store(step).await?,
        }
        Ok(())
    }
}

fn wanted(declaration: &Declaration) -> Result<BTreeMap<String, Wanted>> {
    let mut wanted: BTreeMap<String, Wanted> = BTreeMap::new();
    let mut stored = BTreeMap::new();
    let projects = declaration.resources.get(&GoogleCloud::NAME);
    for (project, resources) in projects.into_iter().flatten() {
        let made = wanted.entry(project.clone()).or_default();
        made.builder = declaration.builder.host.to_string();
        for (name, text) in resources {
            match name.strip_prefix("machine ") {
                Some(host) => {
                    let machine = provider::settings(name, text)?;
                    made.machines.insert(host.to_owned(), machine);
                }
                None => {
                    let buckets: account::Buckets = provider::settings(name, text)?;
                    stored.insert(project, bucket::Stored::from(&buckets));
                }
            }
        }
    }
    for host in declaration.hosts.values() {
        let buckets = host.buckets.values();
        for bucket in buckets.filter(|bucket| bucket.provider == GoogleCloud::NAME) {
            let made = bucket::Wanted {
                stored: stored.get(&bucket.place).cloned(),
                writer: bucket::Writer::new(&bucket.writer, &host.tokens),
            };
            let project = wanted.entry(bucket.place.clone()).or_default();
            project.buckets.insert(bucket.name.clone(), made);
        }
    }
    Ok(wanted)
}

async fn client(project: &str) -> Result<Client> {
    let key = auth::key(&provider::token().await?)?;
    Ok(Client::new(project.to_owned(), key))
}

fn locket() -> Result<Locket> {
    Ok(Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    })
}
