//! `hypervisor`: makes and deletes a Mac's guests.
//!
//! It exports `locket:machine/provider`, and reaches the Mac's hypervisor through its directory of
//! guests, which its setting [`GUESTS`] names and its `wasi:filesystem` grant writes; the image
//! a guest's disk is made from is a file of the directory its setting
//! [`IMAGES`](provider::image::IMAGES) names, which the grant reads.
//!
//! A guest is made by writing its disk in its own directory of the guests' directory: the image
//! decompressed, with the guest's credential on its ESP, and the locket's
//! [mark](provider::mark), of its id, the setting `locket-id`, beside it, with the guest's settings as they were stated: its table in
//! `locket.toml`, `{ host, memory, disk, nested-virtualization }`, read in its grammar before the
//! guest is made. The Mac's hypervisor runs a guest once its disk exists. A guest is deleted with
//! its directory. A guest has no address.

use bindings::exports::locket::machine::provider::Guest;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::machine::{Change, Machine, Outcome};
use locket::setting;
use provider::Account as _;
use provider::image::IMAGES;

use crate::guests::Guests;

mod guest;
mod guests;

/// The setting that names the directory of the Mac's guests.
pub const GUESTS: &str = "guests";

/// The component: it exports `locket:machine/provider`.
struct Component;

impl Guest for Component {
    async fn plan(machines: Vec<Machine>) -> std::result::Result<Vec<Change>, types::Error> {
        Ok(guests()?.plan(machines).await?)
    }

    async fn apply(changes: Vec<Change>) -> std::result::Result<Vec<Outcome>, types::Error> {
        Ok(provider::apply(&guests()?, changes).await?)
    }

    async fn machines() -> std::result::Result<Vec<Machine>, types::Error> {
        Ok(guests()?.list().await?)
    }
}

/// Returns the guests the settings name.
fn guests() -> Result<Guests> {
    Guests::new(
        &setting::<String>(GUESTS)?,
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
