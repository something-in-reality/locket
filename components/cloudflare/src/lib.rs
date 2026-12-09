//! `cloudflare`: publishes the locket's DNS records in a Cloudflare account.
//!
//! It exports `locket:dns/provider`. It reaches Cloudflare's API through `wasi:http/client`,
//! granted [`HOST`] alone, with its setting [`TOKEN`], an API token with Zone Read and DNS Write
//! on each zone the locket names.
//!
//! A DNS record is in the zone of the longest name that ends its name, of the zones the token
//! reaches; its TTL is automatic and Cloudflare does not proxy it. A record the provider makes
//! carries the locket's [mark](provider::mark) as its comment: the records that carry it are the
//! ones a plan holds, and a stated record whose type and name a record without it holds is
//! refused.

use bindings::exports::locket::dns::provider::Guest;
use locket::component::types;
use locket::schema::Result;
use locket::schema::provider::dns::{Change, Outcome, Record};
use locket::setting;
use provider::Account as _;

use crate::account::Cloudflare;

mod account;
mod client;
mod dns;
mod wire;

/// The host of Cloudflare's API: the one `wasi:http/client` is granted.
pub const HOST: &str = "api.cloudflare.com";

/// The setting that holds the API token.
pub const TOKEN: &str = "token";

/// The component: it exports `locket:dns/provider`.
struct Component;

impl Guest for Component {
    async fn plan(records: Vec<Record>) -> std::result::Result<Vec<Change>, types::Error> {
        Ok(account()?.plan(records).await?)
    }

    async fn apply(changes: Vec<Change>) -> std::result::Result<Vec<Outcome>, types::Error> {
        Ok(provider::apply(&account()?, changes).await?)
    }
}

/// Returns the account the settings name.
fn account() -> Result<Cloudflare> {
    Ok(Cloudflare::new(
        setting(TOKEN)?,
        &setting::<String>(locket::schema::setting::LOCKET)?,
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
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
