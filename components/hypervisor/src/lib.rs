//! `hypervisor`: creates, changes and deletes a Mac's guests.
//!
//! It runs on each Mac and exports `locket:machine/provider`. A guest's account is the Mac it
//! runs on (its `host`), and its settings are its memory and disk
//! ([`Guest`](locket::schema::provider::machine::Guest)). From these it writes the hypervisor's
//! own guest file, with the Mac's home directory shared and sound output and input enabled. It
//! controls the Mac's hypervisor through the guests' directory, which is named by its setting
//! [`GUESTS`] and writable through its `wasi:filesystem` grant. In that directory a guest consists
//! of the hypervisor's file, `<host>.toml`, and its directory, `<host>/` ([`guest`]). The Mac's
//! system runs the hypervisor for each guest whose disk exists.
//!
//! A guest is created from the image in its request. The component creates the guest's
//! directory, containing the locket's [owner](provider::owner) text for the locket's id (the
//! setting `locket-id`); the guest's file; and the guest's disk, which is the decompressed image
//! with its credential written on its ESP ([`provider::disk::Stamp`]). A change to its memory or
//! disk replaces its file, which the hypervisor applies while the guest is running or at its next
//! start; a change to its platform recreates it. Deleting a guest deletes its file and its
//! directory. A guest has no address.

use bindings::exports::locket::machine::provider::Guest;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::machine::{Held, Machine};
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use wasip3::wit_bindgen::StreamReader;

use crate::guests::{Guests, Mac};

mod guest;
mod guests;

/// The setting that names the guests' directory, configured in `component.toml`.
const GUESTS: &str = "guests";

/// The component: it exports `locket:machine/provider`.
struct Component;

impl Guest for Component {
    async fn plan(
        _: Account,
        machines: Vec<Machine>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        Ok(provider::plan::<Guests>(&mac()?, &machines).await?)
    }

    async fn apply(
        _: Account,
        machines: Vec<Machine>,
        consented: Change,
        image: StreamReader<u8>,
    ) -> std::result::Result<Outcome, types::Error> {
        Ok(provider::apply::<Guests>(&mac()?, &machines, &consented, image).await?)
    }

    async fn machines(_: Account) -> std::result::Result<Vec<Held>, types::Error> {
        let hosts = mac()?.hosts().await?;
        let held = hosts.into_iter().map(|host| Held {
            host,
            addresses: Vec::new(),
        });
        Ok(held.collect())
    }
}

/// Returns the Mac configured by the settings: its guests' directory and the locket's id.
fn mac() -> Result<Mac> {
    Mac::new(
        setting(GUESTS)?,
        setting(locket::schema::setting::LOCKET_ID)?,
    )
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:hypervisor-component/hypervisor",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:provider/types@1.0.0": ::locket::schema::provider,
            "locket:machine/types@1.0.0": ::locket::schema::provider::machine,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "wasi:filesystem/types@0.3.2": ::wasip3::filesystem::types,
            "wasi:filesystem/preopens@0.3.2": ::wasip3::filesystem::preopens,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
