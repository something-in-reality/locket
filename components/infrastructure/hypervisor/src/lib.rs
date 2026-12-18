//! `hypervisor`: creates, changes and deletes a Mac's guests.
//!
//! It runs on each Mac and exports `locket:infrastructure/machine`. A guest's account is the Mac it
//! runs on (its `host`), and its settings are its memory and disk (`{ memory, disk }`). It knows
//! the Mac's hypervisor only by its command line, run through `locket:kernel/proc`: `hypervisor list
//! --json` lists the guests, `hypervisor apply` creates or changes one, and `hypervisor delete`
//! deletes one (`guests`). Each guest it applies carries the label `locket=<owner text>`, the
//! locket's [owner](infrastructure::owner) text for the locket's id (the setting `locket-id`); a guest
//! without it is not the locket's.
//!
//! A guest is created from the image in its request: `apply --image -` reads the decompressed
//! image, with the guest's credential written on its ESP ([`infrastructure::disk::Stamp`]), from its
//! standard input. A change to its memory or disk applies its definition again, which the
//! hypervisor applies while the guest runs or at its next start. A guest has no address.

use bindings::exports::locket::infrastructure::machine::Guest;
use locket::schema::Result;
use locket::schema::provider::machine::{Held, Machine};
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use locket::types;
use wasip3::wit_bindgen::StreamReader;

use crate::guests::{Guests, Mac};

mod guest;
mod guests;

/// The component: it exports `locket:infrastructure/machine`.
struct Component;

impl Guest for Component {
    async fn plan(
        _: Account,
        machines: Vec<Machine>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        Ok(infrastructure::plan::<Guests>(&mac()?, &machines).await?)
    }

    async fn apply(
        _: Account,
        machines: Vec<Machine>,
        consented: Change,
        image: StreamReader<u8>,
    ) -> std::result::Result<Outcome, types::Error> {
        Ok(infrastructure::apply::<Guests>(&mac()?, &machines, &consented, image).await?)
    }

    async fn machines(_: Account) -> std::result::Result<Vec<Held>, types::Error> {
        let hosts = mac()?.hosts().await?;
        let held = hosts.into_iter().map(|host| Held {
            host,
            external: Vec::new(),
            internal: None,
        });
        Ok(held.collect())
    }
}

/// Returns the Mac's guests for the locket of the setting `locket-id`.
fn mac() -> Result<Mac> {
    Ok(Mac::new(setting(locket::schema::setting::LOCKET_ID)?))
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
        world: "locket:hypervisor-component/hypervisor",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:infrastructure/types@3.0.0": ::locket::schema::provider::types,
            "locket:kernel/proc@3.0.0": ::locket::proc,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
