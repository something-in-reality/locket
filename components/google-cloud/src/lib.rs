//! `google-cloud`: makes machines and buckets in a Google Cloud project.
//!
//! It exports `locket:machine/provider` and `locket:bucket/provider`. It reaches Google's APIs
//! through `wasi:http/client`, granted [`HOSTS`] alone, as the service account whose JSON key its
//! setting [`SERVICE_ACCOUNT`] holds, with Compute Admin and Storage Admin in the project its
//! setting [`PROJECT`] names; it takes the account's access token for each request. A machine's
//! image is a file of the directory its setting [`IMAGES`](provider::image::IMAGES) names, which
//! its `wasi:filesystem` grant reads.
//!
//! A machine is a Compute Engine instance, `<locket>-<host>`, on the project's `default`
//! network with an ephemeral external address. Its boot disk is made from its image, which the
//! project keeps as `<locket>-<hash>`, the hash of the image file, once imported; its credential
//! is on a second disk, a FAT volume labelled `locket`, which the host takes it from at its first
//! boot. An image is imported through a staging bucket, `<project>-<locket>-<host>`, deleted once
//! the instance is made. Its ports are admitted from anywhere by its firewall rule,
//! `<locket>-<host>`. A bucket is a Cloud Storage bucket. What the provider makes is labelled
//! `locket` with the locket's name, or carries its [mark](provider::mark): what carries it is
//! what a plan holds, and a stated name the project holds without it is refused.

use bindings::exports::locket::{bucket::provider as buckets, machine::provider as machines};
use bindings::wasi::config::store;
use locket::declaration::Platform;
use locket::guest::component::types;
use locket::provider::{Bucket, Change, Machine, Outcome, Ports};
use locket::{Error, Result};
use provider::Account;
use provider::image::IMAGES;

use crate::project::Project;

mod archive;
mod auth;
mod bucket;
mod client;
mod machine;
mod project;
mod wire;

/// The hosts of Google's APIs: the ones `wasi:http/client` is granted.
pub const HOSTS: [&str; 3] = [
    "oauth2.googleapis.com",
    "compute.googleapis.com",
    "storage.googleapis.com",
];

/// The setting that holds the project's id.
pub const PROJECT: &str = "project";

/// The setting that holds the service account's key.
pub const SERVICE_ACCOUNT: &str = "service-account";

/// The component: it exports `locket:machine/provider` and `locket:bucket/provider`.
struct Component;

impl machines::Guest for Component {
    async fn plan(
        stated: Vec<machines::Machine>,
    ) -> std::result::Result<Vec<machines::Change>, types::Error> {
        let stated: Vec<Machine> = stated.into_iter().map(Machine::from).collect();
        let changes = Account::<Machine>::plan(&project()?, stated).await?;
        Ok(changes.into_iter().map(machines::Change::from).collect())
    }

    async fn apply(
        changes: Vec<machines::Change>,
    ) -> std::result::Result<Vec<machines::Outcome>, types::Error> {
        let changes: Vec<Change<Machine>> = changes.into_iter().map(Change::from).collect();
        let outcomes = provider::apply(&project()?, changes).await?;
        Ok(outcomes.into_iter().map(machines::Outcome::from).collect())
    }

    async fn machines() -> std::result::Result<Vec<machines::Machine>, types::Error> {
        let held = project()?.machines().await?;
        Ok(held.into_iter().map(machines::Machine::from).collect())
    }
}

impl buckets::Guest for Component {
    async fn plan(
        stated: Vec<buckets::Bucket>,
    ) -> std::result::Result<Vec<buckets::Change>, types::Error> {
        let stated: Vec<Bucket> = stated.into_iter().map(Bucket::from).collect();
        let changes = Account::<Bucket>::plan(&project()?, stated).await?;
        Ok(changes.into_iter().map(buckets::Change::from).collect())
    }

    async fn apply(
        changes: Vec<buckets::Change>,
    ) -> std::result::Result<Vec<buckets::Outcome>, types::Error> {
        let changes: Vec<Change<Bucket>> = changes.into_iter().map(Change::from).collect();
        let outcomes = provider::apply(&project()?, changes).await?;
        Ok(outcomes.into_iter().map(buckets::Outcome::from).collect())
    }
}

/// Returns the project the settings name.
fn project() -> Result<Project> {
    let key = auth::key(&setting(SERVICE_ACCOUNT)?)?;
    let locket = setting(locket::setting::LOCKET)?;
    Ok(Project::new(
        setting(PROJECT)?,
        key,
        locket,
        setting(IMAGES)?,
    ))
}

/// Returns the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
    })?;
    value.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

impl From<machines::Machine> for Machine {
    fn from(machine: machines::Machine) -> Machine {
        Machine {
            host: machine.host,
            platform: match machine.platform {
                machines::Platform::Aarch64Linux => Platform::Aarch64Linux,
                machines::Platform::X8664Linux => Platform::X86_64Linux,
                machines::Platform::Aarch64Darwin => Platform::Aarch64Darwin,
            },
            settings: machine.settings.into_iter().collect(),
            image: machine.image,
            credential: machine.credential,
            addresses: machine.addresses,
            ports: Ports {
                tcp: machine.ports.tcp,
                udp: machine.ports.udp,
            },
        }
    }
}

impl From<Machine> for machines::Machine {
    fn from(machine: Machine) -> machines::Machine {
        machines::Machine {
            host: machine.host,
            platform: match machine.platform {
                Platform::Aarch64Linux => machines::Platform::Aarch64Linux,
                Platform::X86_64Linux => machines::Platform::X8664Linux,
                Platform::Aarch64Darwin => machines::Platform::Aarch64Darwin,
            },
            settings: machine.settings.into_iter().collect(),
            image: machine.image,
            credential: machine.credential,
            addresses: machine.addresses,
            ports: machines::Ports {
                tcp: machine.ports.tcp,
                udp: machine.ports.udp,
            },
        }
    }
}

impl From<machines::Change> for Change<Machine> {
    fn from(change: machines::Change) -> Change<Machine> {
        match change {
            machines::Change::Create(machine) => Change::Create(machine.into()),
            machines::Change::Update(machines::Update { from, to }) => Change::Update {
                from: from.into(),
                to: to.into(),
            },
            machines::Change::Delete(machine) => Change::Delete(machine.into()),
        }
    }
}

impl From<Change<Machine>> for machines::Change {
    fn from(change: Change<Machine>) -> machines::Change {
        match change {
            Change::Create(machine) => machines::Change::Create(machine.into()),
            Change::Update { from, to } => machines::Change::Update(machines::Update {
                from: from.into(),
                to: to.into(),
            }),
            Change::Delete(machine) => machines::Change::Delete(machine.into()),
        }
    }
}

impl From<Outcome<Machine>> for machines::Outcome {
    fn from(outcome: Outcome<Machine>) -> machines::Outcome {
        match outcome {
            Outcome::Made(machine) => machines::Outcome::Made(machine.into()),
            Outcome::Deleted => machines::Outcome::Deleted,
            Outcome::Failed(reason) => machines::Outcome::Failed(reason),
        }
    }
}

impl From<buckets::Bucket> for Bucket {
    fn from(bucket: buckets::Bucket) -> Bucket {
        Bucket {
            name: bucket.name,
            settings: bucket.settings.into_iter().collect(),
        }
    }
}

impl From<Bucket> for buckets::Bucket {
    fn from(bucket: Bucket) -> buckets::Bucket {
        buckets::Bucket {
            name: bucket.name,
            settings: bucket.settings.into_iter().collect(),
        }
    }
}

impl From<buckets::Change> for Change<Bucket> {
    fn from(change: buckets::Change) -> Change<Bucket> {
        match change {
            buckets::Change::Create(bucket) => Change::Create(bucket.into()),
            buckets::Change::Update(buckets::Update { from, to }) => Change::Update {
                from: from.into(),
                to: to.into(),
            },
            buckets::Change::Delete(bucket) => Change::Delete(bucket.into()),
        }
    }
}

impl From<Change<Bucket>> for buckets::Change {
    fn from(change: Change<Bucket>) -> buckets::Change {
        match change {
            Change::Create(bucket) => buckets::Change::Create(bucket.into()),
            Change::Update { from, to } => buckets::Change::Update(buckets::Update {
                from: from.into(),
                to: to.into(),
            }),
            Change::Delete(bucket) => buckets::Change::Delete(bucket.into()),
        }
    }
}

impl From<Outcome<Bucket>> for buckets::Outcome {
    fn from(outcome: Outcome<Bucket>) -> buckets::Outcome {
        match outcome {
            Outcome::Made(bucket) => buckets::Outcome::Made(bucket.into()),
            Outcome::Deleted => buckets::Outcome::Deleted,
            Outcome::Failed(reason) => buckets::Outcome::Failed(reason),
        }
    }
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:google-cloud-component/google-cloud",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Component with_types_in self);
}
