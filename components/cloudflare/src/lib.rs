//! `cloudflare`: publishes the locket's DNS records in a Cloudflare zone, and holds each zone the
//! locket states to its file.
//!
//! It exports `locket:dns/provider` and `locket:account/provider`. Its account is a zone,
//! `accounts/cloudflare/<zone>.toml`, found by its name; locket makes and deletes none. It
//! reaches Cloudflare's API through `wasi:http/client`, granted [`HOST`] alone, with its setting
//! [`TOKEN`], an API token with Zone Read and DNS Write on each zone the locket names, and Zone
//! Settings Write and Bot Management Write on a zone whose file states either.
//!
//! A DNS record of a zone is one whose name is the zone's or ends with it; its TTL is automatic
//! and Cloudflare does not proxy it. A record the provider makes carries the locket's
//! [mark](provider::owner), of its id, the setting `locket-id`, as its comment: the records whose
//! comment is the mark, alone or followed by a host's name, are the ones a plan holds, and a
//! stated record whose type and name a record without it holds is refused.
//!
//! A zone's file states the zone's settings and its bot management.

use bindings::exports::locket::account::provider::Guest as Accounts;
use bindings::exports::locket::dns::provider::Guest as Records;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::dns::Record;
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;

use crate::file::File;
use crate::zone::{Things, Zone};

mod client;
mod dns;
mod file;
mod wire;
mod zone;

/// The host of Cloudflare's API: the one `wasi:http/client` is granted.
pub const HOST: &str = "api.cloudflare.com";

/// The setting that holds the API token.
pub const TOKEN: &str = "token";

/// The component: it exports `locket:dns/provider` and `locket:account/provider`.
struct Component;

impl Records for Component {
    async fn plan(
        account: Account,
        records: Vec<Record>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        let records = canonical(&records)?;
        Ok(provider::plan::<zone::Records>(&zone(&account)?, &records).await?)
    }

    async fn apply(
        account: Account,
        records: Vec<Record>,
        consented: Vec<Change>,
    ) -> std::result::Result<Vec<Outcome>, types::Error> {
        let records = canonical(&records)?;
        let zone = zone(&account)?;
        Ok(provider::apply::<zone::Records>(&zone, &records, &consented).await?)
    }
}

impl Accounts for Component {
    async fn plan(account: Account) -> std::result::Result<Vec<Change>, types::Error> {
        let file: File = account.file.parse()?;
        let zone = zone(&account)?;
        Ok(provider::plan::<Things>(&zone, &file.stated(zone.name())).await?)
    }

    async fn apply(
        account: Account,
        consented: Vec<Change>,
    ) -> std::result::Result<Vec<Outcome>, types::Error> {
        let file: File = account.file.parse()?;
        let zone = zone(&account)?;
        let stated = file.stated(zone.name());
        Ok(provider::apply::<Things>(&zone, &stated, &consented).await?)
    }
}

/// Returns each of `records` in its canonical form, once.
///
/// # Errors
///
/// [`Error::Reject`](locket::schema::Error::Reject) where a record's data is not of its type.
fn canonical(records: &[Record]) -> Result<Vec<Record>> {
    let mut canonical: Vec<Record> = Vec::with_capacity(records.len());
    for record in records {
        let record = dns::canonical(record)?;
        if !canonical.contains(&record) {
            canonical.push(record);
        }
    }
    Ok(canonical)
}

/// Returns the zone `account`, as the settings reach it.
fn zone(account: &Account) -> Result<Zone> {
    Ok(Zone::new(
        setting(TOKEN)?,
        &account.name,
        setting(locket::schema::setting::LOCKET_ID)?,
    ))
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:cloudflare-component/cloudflare",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:provider/types@1.0.0": ::locket::schema::provider,
            "locket:dns/types@1.0.0": ::locket::schema::provider::dns,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
