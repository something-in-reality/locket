//! `hypervisor`: makes and deletes a Mac's guests.
//!
//! It exports `locket:machine/provider`, and reaches the Mac's hypervisor through its directory of
//! guests, which its setting [`GUESTS`](locket::schema::setting::GUESTS) names and its `wasi:filesystem` grant writes; the image
//! a guest's disk is made from is a file of the directory its setting
//! [`IMAGES`](provider::image::IMAGES) names, which the grant reads.
//!
//! A guest is made by writing its credential and its disk in its own directory of the guests'
//! directory: the credential, which the Mac's hypervisor passes the guest as systemd's credential
//! `locket` in an SMBIOS type 11 string, and the image decompressed; and the locket's
//! [owner](provider::owner), of its id, the setting `locket-id`, beside it, with the guest's settings as they were stated: its table in
//! `locket.toml` less its `account`, the Mac it runs on, `{ memory, disk, nested-virtualization }`,
//! read in its grammar before the guest is made. The Mac's hypervisor runs a guest once its disk
//! exists. A guest is deleted with its directory. A guest has no address.

use bindings::exports::locket::machine::provider::Guest;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::machine::{Held, Machine};
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use provider::image::IMAGES;

use crate::guests::{Guests, Mac};

mod guest;
mod guests;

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
        consented: Vec<Change>,
    ) -> std::result::Result<Vec<Outcome>, types::Error> {
        Ok(provider::apply::<Guests>(&mac()?, &machines, &consented).await?)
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

/// Returns the Mac the settings name: its directory of guests and of images.
fn mac() -> Result<Mac> {
    Mac::new(
        &setting::<String>(locket::schema::setting::GUESTS)?,
        &setting::<String>(IMAGES)?,
        setting(locket::schema::setting::LOCKET_ID)?,
    )
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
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
