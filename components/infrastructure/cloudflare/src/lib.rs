//! `cloudflare`: publishes the locket's DNS records in a Cloudflare zone, and keeps each zone the
//! locket configures in the state its settings configure.
//!
//! The component exports `locket:infrastructure/dns` and `locket:infrastructure/account`. Its account is a
//! zone, `accounts.cloudflare.<zone>`, looked up by name; locket never creates or deletes a
//! zone. The component calls Cloudflare's API through `wasi:http/client`, which is granted the
//! hosts listed in `component.toml`. It authenticates with the setting `TOKEN`, an API token
//! with Zone Read and DNS Write on each zone the locket names, and Zone Settings Write and Bot
//! Management Write on a zone whose settings configure either.
//!
//! A DNS record belongs to a zone if its name equals the zone's name or ends with it. Its TTL is
//! automatic and Cloudflare does not proxy it. Each record the provider creates has the locket's
//! [mark](infrastructure::owner), derived from the setting `locket-id`, as its comment. A plan manages
//! the records whose comment is the mark, alone or followed by a host's name. A declared record is
//! rejected if a record without the mark already has the same type and name.
//!
//! A zone's settings configure the zone's own settings and its bot management.

use bindings::exports::locket::infrastructure::account::Guest as Accounts;
use bindings::exports::locket::infrastructure::dns::Guest as Records;
use infrastructure::InvalidSettings;
use locket::schema::Result;
use locket::schema::provider::dns::Record;
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use locket::types;

use crate::account::Settings;
use crate::error::Error;
use crate::zone::{Things, Zone};

mod account;
mod client;
mod dns;
mod error;
mod wire;
mod zone;

#[cfg(fuzzing)]
pub use dns::fuzz;

/// The setting that contains the API token.
pub(crate) const TOKEN: &str = "token";

/// The component, which exports `locket:infrastructure/dns` and `locket:infrastructure/account`.
struct Component;

impl Records for Component {
    async fn plan(
        account: Account,
        records: Vec<Record>,
    ) -> std::result::Result<Vec<Change>, types::Error> {
        let records = canonical(&records)?;
        infrastructure::plan::<zone::Records>(&zone(&account)?, &records).await
    }

    async fn apply(
        account: Account,
        records: Vec<Record>,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let records = canonical(&records)?;
        let zone = zone(&account)?;
        infrastructure::apply::<zone::Records>(&zone, &records, &consented, ()).await
    }
}

impl Accounts for Component {
    async fn plan(account: Account) -> std::result::Result<Vec<Change>, types::Error> {
        let settings = settings(&account)?;
        let zone = zone(&account)?;
        infrastructure::plan::<Things>(&zone, &settings.stated(zone.name())).await
    }

    async fn apply(
        account: Account,
        consented: Change,
    ) -> std::result::Result<Outcome, types::Error> {
        let settings = settings(&account)?;
        let zone = zone(&account)?;
        let stated = settings.stated(zone.name());
        infrastructure::apply::<Things>(&zone, &stated, &consented, ()).await
    }
}

/// Returns the settings of the zone `account`.
///
/// # Errors
///
/// Returns [`InvalidSettings`] if they do not parse.
fn settings(account: &Account) -> std::result::Result<Settings, InvalidSettings> {
    let what = format!("zone `{}`", account.name);
    infrastructure::settings(&what, &account.settings)
}

/// Returns `records` in canonical form, without duplicates.
///
/// # Errors
///
/// [`Error::Data`] if a record's data does not match its type.
fn canonical(records: &[Record]) -> std::result::Result<Vec<Record>, Error> {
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
    #![expect(
        unsafe_code,
        reason = "wit-bindgen generates the canonical ABI's unsafe glue"
    )]

    use super::Component;

    wit_bindgen::generate!({
        path: ["../../../crates/locket/wit", "world.wit"],
        world: "locket:cloudflare-component/cloudflare",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:infrastructure/types@4.0.0": ::locket::schema::provider::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
