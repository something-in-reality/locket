//! `cloudflare`: publishes the locket's DNS records in a Cloudflare zone, and keeps each zone the
//! locket configures in line with its file.
//!
//! The component exports `locket:dns/provider` and `locket:account/provider`. Its account is a
//! zone, `accounts/cloudflare/<zone>.toml`, looked up by name; locket never creates or deletes a
//! zone. The component calls Cloudflare's API through `wasi:http/client`, which is granted the
//! hosts listed in `component.toml`. It authenticates with the setting [`TOKEN`], an API token
//! with Zone Read and DNS Write on each zone the locket names, and Zone Settings Write and Bot
//! Management Write on a zone whose file configures either.
//!
//! A DNS record belongs to a zone if its name equals the zone's name or ends with it. Its TTL is
//! automatic and Cloudflare does not proxy it. Each record the provider creates has the locket's
//! [mark](infrastructure::owner), derived from the setting `locket-id`, as its comment. A plan manages
//! the records whose comment is the mark, alone or followed by a host's name. A declared record is
//! rejected if a record without the mark already has the same type and name.
//!
//! A zone's file configures the zone's settings and its bot management.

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

/// The setting that contains the API token.
pub(crate) const TOKEN: &str = "token";

/// The component, which exports `locket:dns/provider` and `locket:account/provider`.
struct Component;

impl Records for Component {
    async fn plan(
        account: Account,
        records: Vec<Record>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        let records = canonical(&records)?;
        Ok(infrastructure::plan::<zone::Records>(&zone(&account)?, &records).await?)
    }

    async fn apply(
        account: Account,
        records: Vec<Record>,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let records = canonical(&records)?;
        let zone = zone(&account)?;
        Ok(infrastructure::apply::<zone::Records>(&zone, &records, &consented, ()).await?)
    }
}

impl Accounts for Component {
    async fn plan(account: Account) -> std::result::Result<Vec<Change>, types::Error> {
        let file: File = account.file.parse()?;
        let zone = zone(&account)?;
        Ok(infrastructure::plan::<Things>(&zone, &file.stated(zone.name())).await?)
    }

    async fn apply(
        account: Account,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let file: File = account.file.parse()?;
        let zone = zone(&account)?;
        let stated = file.stated(zone.name());
        Ok(infrastructure::apply::<Things>(&zone, &stated, &consented, ()).await?)
    }
}

/// Returns `records` in canonical form, without duplicates.
///
/// # Errors
///
/// [`Error::Reject`](locket::schema::Error::Reject) if a record's data does not match its type.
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

/// Returns the zone named by `account`, accessed with the configured settings.
fn zone(account: &Account) -> Result<Zone> {
    Ok(Zone::new(
        setting(TOKEN)?,
        &account.name,
        setting(locket::schema::setting::LOCKET_ID)?,
    ))
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Component`].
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
