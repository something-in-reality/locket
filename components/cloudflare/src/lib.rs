//! `cloudflare`: publishes the locket's DNS records in a Cloudflare account, and holds each zone
//! the locket states to its file.
//!
//! It exports `locket:dns/provider` and `locket:account/provider`. It reaches Cloudflare's API
//! through `wasi:http/client`, granted [`HOST`] alone, with its setting [`TOKEN`], an API token
//! with Zone Read and DNS Write on each zone the locket names, and Zone Settings Write and Bot
//! Management Write on a zone whose file states either.
//!
//! A DNS record is in the zone of the longest name that ends its name, of the zones the token
//! reaches; its TTL is automatic and Cloudflare does not proxy it. A record the provider makes
//! carries the locket's [mark](provider::mark), of its id, the setting `locket-id`, as its
//! comment: the records whose comment is the mark, alone or followed by a host's name, are the
//! ones a plan holds, and a stated record whose type and name a record without it holds is
//! refused.
//!
//! An account is a zone, `accounts/cloudflare/<zone>.toml`, which states the zone's settings and
//! its bot management; a zone is found by its name, and locket makes and deletes none.

use bindings::exports::locket::account::provider::Guest as Accounts;
use bindings::exports::locket::dns::provider::Guest as Records;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::account as accounts;
use locket::schema::provider::dns as records;
use locket::setting;
use provider::Account as _;

use crate::account::Cloudflare;
use crate::file::File;
use crate::zone::Zone;

mod account;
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
        records: Vec<records::Record>,
    ) -> std::result::Result<Vec<records::Change>, types::Error> {
        Ok(cloudflare()?.plan(records).await?)
    }

    async fn apply(
        changes: Vec<records::Change>,
    ) -> std::result::Result<Vec<records::Outcome>, types::Error> {
        Ok(provider::apply(&cloudflare()?, changes).await?)
    }
}

impl Accounts for Component {
    async fn plan(
        account: String,
        settings: String,
    ) -> std::result::Result<Vec<accounts::Change>, types::Error> {
        let file: File = settings.parse()?;
        let zone = Zone::new(setting(TOKEN)?, &account);
        Ok(zone.plan(file.stated(zone.name())).await?)
    }

    async fn apply(
        account: String,
        changes: Vec<accounts::Change>,
    ) -> std::result::Result<Vec<accounts::Outcome>, types::Error> {
        let zone = Zone::new(setting(TOKEN)?, &account);
        Ok(provider::apply(&zone, changes).await?)
    }
}

/// Returns the account the settings name, as its DNS records reach it.
fn cloudflare() -> Result<Cloudflare> {
    Ok(Cloudflare::new(
        setting(TOKEN)?,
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
            "locket:dns/types@1.0.0": ::locket::schema::provider::dns,
            "locket:account/types@1.0.0": ::locket::schema::provider::account,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
