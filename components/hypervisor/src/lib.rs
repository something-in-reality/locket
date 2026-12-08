//! `hypervisor`: makes and deletes a Mac's guests.
//!
//! It exports `locket:machine/provider`, and reaches the Mac's hypervisor through its directory of
//! guests, which its setting [`GUESTS`] names and its `wasi:filesystem` grant writes; the image
//! a guest's disk is made from is a file of the directory its setting
//! [`IMAGES`](provider::image::IMAGES) names, which the grant reads.
//!
//! A guest is made by writing its disk in its own directory of the guests' directory: the image
//! decompressed, with the guest's credential on its ESP, and the locket's
//! [mark](provider::mark) beside it. The Mac's hypervisor runs a guest once its disk exists; what
//! the guest is, its memory and its disk's size, is the Mac's own. A guest is deleted with its
//! directory. A guest has no address.

use bindings::exports::locket::machine::provider as wit;
use bindings::wasi::config::store;
use locket::declaration::Platform;
use locket::guest::component::types;
use locket::provider::{Change, Machine, Outcome, Ports};
use locket::{Error, Result};
use provider::Account as _;
use provider::image::IMAGES;

use crate::guests::Guests;

mod guest;
mod guests;

/// The setting that names the directory of the Mac's guests.
pub const GUESTS: &str = "guests";

/// The component: it exports `locket:machine/provider`.
struct Component;

impl wit::Guest for Component {
    async fn plan(
        machines: Vec<wit::Machine>,
    ) -> std::result::Result<Vec<wit::Change>, types::Error> {
        let changes = guests()?
            .plan(machines.into_iter().map(Machine::from).collect())
            .await?;
        Ok(changes.into_iter().map(wit::Change::from).collect())
    }

    async fn apply(
        changes: Vec<wit::Change>,
    ) -> std::result::Result<Vec<wit::Outcome>, types::Error> {
        let changes = changes.into_iter().map(Change::from).collect();
        let outcomes = provider::apply(&guests()?, changes).await?;
        Ok(outcomes.into_iter().map(wit::Outcome::from).collect())
    }

    async fn machines() -> std::result::Result<Vec<wit::Machine>, types::Error> {
        let held = guests()?.list().await?;
        Ok(held.into_iter().map(wit::Machine::from).collect())
    }
}

/// Returns the guests the settings name.
fn guests() -> Result<Guests> {
    Guests::new(
        &setting(GUESTS)?,
        &setting(IMAGES)?,
        &setting(locket::setting::LOCKET)?,
    )
}

/// Returns the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
    })?;
    value.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

impl From<wit::Machine> for Machine {
    fn from(machine: wit::Machine) -> Machine {
        Machine {
            host: machine.host,
            platform: match machine.platform {
                wit::Platform::Aarch64Linux => Platform::Aarch64Linux,
                wit::Platform::X8664Linux => Platform::X86_64Linux,
                wit::Platform::Aarch64Darwin => Platform::Aarch64Darwin,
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

impl From<Machine> for wit::Machine {
    fn from(machine: Machine) -> wit::Machine {
        wit::Machine {
            host: machine.host,
            platform: match machine.platform {
                Platform::Aarch64Linux => wit::Platform::Aarch64Linux,
                Platform::X86_64Linux => wit::Platform::X8664Linux,
                Platform::Aarch64Darwin => wit::Platform::Aarch64Darwin,
            },
            settings: machine.settings.into_iter().collect(),
            image: machine.image,
            credential: machine.credential,
            addresses: machine.addresses,
            ports: wit::Ports {
                tcp: machine.ports.tcp,
                udp: machine.ports.udp,
            },
        }
    }
}

impl From<wit::Change> for Change<Machine> {
    fn from(change: wit::Change) -> Change<Machine> {
        match change {
            wit::Change::Create(machine) => Change::Create(machine.into()),
            wit::Change::Update(wit::Update { from, to }) => Change::Update {
                from: from.into(),
                to: to.into(),
            },
            wit::Change::Delete(machine) => Change::Delete(machine.into()),
        }
    }
}

impl From<Change<Machine>> for wit::Change {
    fn from(change: Change<Machine>) -> wit::Change {
        match change {
            Change::Create(machine) => wit::Change::Create(machine.into()),
            Change::Update { from, to } => wit::Change::Update(wit::Update {
                from: from.into(),
                to: to.into(),
            }),
            Change::Delete(machine) => wit::Change::Delete(machine.into()),
        }
    }
}

impl From<Outcome<Machine>> for wit::Outcome {
    fn from(outcome: Outcome<Machine>) -> wit::Outcome {
        match outcome {
            Outcome::Made(machine) => wit::Outcome::Made(machine.into()),
            Outcome::Deleted => wit::Outcome::Deleted,
            Outcome::Failed(reason) => wit::Outcome::Failed(reason),
        }
    }
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:hypervisor-component/hypervisor",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Component with_types_in self);
}
