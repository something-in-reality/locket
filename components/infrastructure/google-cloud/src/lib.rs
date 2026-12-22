//! `google-cloud`: makes the machines and the buckets of the locket's Google Cloud projects.
//!
//! It is a [`Maker`] whose place is a project, `accounts.google-cloud.<project>`. Its things are the
//! machines of the hosts whose `machine.google-cloud.account` is the project, on the locket's network
//! there (`machine`), and the buckets that hosts' modules configure in it (`locket.buckets`), with the
//! pool through which each host writes its own (`bucket`). It runs on the builder's host, and calls
//! Google's APIs through `wasi:http/client` as the service account whose JSON key the declaration seals to
//! it, which needs Compute Admin, Storage Admin, Workload Identity Pool Admin and Browser in the project. It
//! obtains the service account's access token for each step.
//!
//! What it makes is labelled `locket` with the locket's id in z-base-32, or names the locket as its
//! [owner](infrastructure::owner) in its description. A name that it needs and that exists in the project
//! without the mark is someone else's, which it never changes.

use std::collections::BTreeMap;

use bindings::exports::locket::maker::look;
use bindings::exports::wasi::cli::run;
use locket::schema::declaration::Declaration;
use locket::schema::{Name, Report, Result};
use locket::{Declared, setting};
use maker::{Change, Maker, Permit, Things};
use serde::{Deserialize, Serialize};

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

/// The component.
struct Component;

impl run::Guest for Component {
    async fn run() -> std::result::Result<(), ()> {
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

/// The maker of what is in the locket's projects.
struct GoogleCloud;

/// What the declaration wants of a project.
#[derive(Debug, Default)]
struct Wanted {
    /// The machines, by host.
    machines: BTreeMap<String, machine::Wanted>,
    /// The buckets, by name.
    buckets: BTreeMap<String, bucket::Wanted>,
}

/// What a project has of the locket's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// One step of a change of a project.
#[derive(Debug)]
enum Step {
    /// A step of a machine, or of the network.
    Machine(machine::Step),
    /// A step of a bucket, or of the pool.
    Bucket(bucket::Step),
}

impl Maker for GoogleCloud {
    const NAME: Name = Name::from_static("google-cloud");

    /// A machine may be the database's host.
    const WAITS: bool = false;

    type Wanted = Wanted;
    type State = State;
    type Step = Step;

    async fn wanted(&self, declared: &Declared) -> Result<BTreeMap<String, Wanted>> {
        wanted(&declared.declaration)
    }

    async fn find(&self, project: &str, wanted: &Wanted) -> Result<Things<State>> {
        let (client, locket) = (client(project).await?, locket()?);
        let listed = Listed::read(&client).await?;
        let mut things = machine::found(&listed, &locket, wanted.machines.keys());
        let buckets = wanted.buckets.keys();
        things.extend(bucket::find(&client, &locket, buckets, &listed.buckets).await?);
        Ok(things)
    }

    fn plan(wanted: &Wanted, found: &Things<State>) -> Vec<Change<Step>> {
        let machines = machine::plan(&wanted.machines, found).into_iter();
        let buckets = bucket::plan(&wanted.buckets, found).into_iter();
        let machines = machines.map(|change| change.map(Step::Machine));
        machines
            .chain(buckets.map(|change| change.map(Step::Bucket)))
            .collect()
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

/// Returns what `declaration` wants of each project: the machines and the buckets of its hosts.
///
/// # Errors
///
/// Returns [`infrastructure::Error::Settings`] for the settings of a project or a machine that do not
/// parse.
fn wanted(declaration: &Declaration) -> Result<BTreeMap<String, Wanted>> {
    let projects = declaration
        .accounts
        .get(&GoogleCloud::NAME)
        .into_iter()
        .flatten();
    let mut wanted: BTreeMap<String, Wanted> = projects
        .map(|(project, _)| (project.clone(), Wanted::default()))
        .collect();
    for (name, host) in &declaration.hosts {
        let machine = host.machine.as_ref();
        if let Some(machine) = machine.filter(|machine| machine.provider == GoogleCloud::NAME) {
            let what = format!("machine `{name}`");
            let made = machine::Wanted {
                platform: host.platform,
                settings: infrastructure::settings(&what, &machine.settings)?,
                ports: machine.ports.clone(),
                image: machine.image.clone(),
            };
            let project = wanted.entry(machine.place.clone()).or_default();
            project.machines.insert(name.to_string(), made);
        }
        let buckets = host.buckets.values();
        for bucket in buckets.filter(|bucket| bucket.provider == GoogleCloud::NAME) {
            let settings = declaration.accounts.get(&GoogleCloud::NAME);
            let settings = settings.and_then(|projects| projects.get(&bucket.place));
            let settings: account::Settings = match settings {
                Some(settings) => {
                    infrastructure::settings(&format!("project `{}`", bucket.place), settings)?
                }
                None => account::Settings::default(),
            };
            let made = bucket::Wanted {
                stored: settings.buckets.as_ref().map(bucket::Stored::from),
                writer: bucket::Writer::new(&bucket.writer, &host.tokens),
            };
            let project = wanted.entry(bucket.place.clone()).or_default();
            project.buckets.insert(bucket.name.clone(), made);
        }
    }
    Ok(wanted)
}

/// Returns a client of `project`, as the service account whose key the declaration seals to the component.
async fn client(project: &str) -> Result<Client> {
    let key = auth::key(&infrastructure::token().await?)?;
    Ok(Client::new(project.to_owned(), key))
}

/// Returns the locket named by the settings.
fn locket() -> Result<Locket> {
    Ok(Locket {
        name: setting(locket::schema::setting::LOCKET)?,
        id: setting(locket::schema::setting::LOCKET_ID)?,
    })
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
