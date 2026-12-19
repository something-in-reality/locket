//! `github`: keeps each GitHub owner the locket configures in the state its settings configure.
//!
//! The component exports `locket:infrastructure/account`. An account is an owner, either a user or an
//! organization, `accounts.github.<login>`, whose settings configure the
//! organization's settings, its members, and its repositories. The component calls GitHub's REST
//! API through `wasi:http/client`, which is granted the hosts listed in `component.toml`. It
//! authenticates with the setting `TOKEN`, a personal access token with access to every owner
//! the locket declares. A rate limit results in `retry`.

use bindings::exports::locket::infrastructure::account::Guest;
use locket::schema::provider::{Account, Change, Outcome};
use locket::setting;
use locket::types;

use crate::account::Settings;
use crate::owner::{Owner, Things};

mod account;
mod client;
mod error;
mod owner;
mod wire;

/// The setting that contains the token.
pub(crate) const TOKEN: &str = "token";

/// The component, which exports `locket:infrastructure/account`.
struct Component;

impl Guest for Component {
    async fn plan(account: Account) -> Result<Vec<Change>, types::Error> {
        let settings = Settings::parse(&account.name, &account.settings)?;
        let stated = settings.stated(&account.name);
        let owner = Owner::new(setting(TOKEN)?, &account.name, settings);
        infrastructure::plan::<Things>(&owner, &stated).await
    }

    async fn apply(account: Account, consented: Change) -> Result<Outcome, types::Error> {
        let settings = Settings::parse(&account.name, &account.settings)?;
        let stated = settings.stated(&account.name);
        let owner = Owner::new(setting(TOKEN)?, &account.name, settings);
        infrastructure::apply::<Things>(&owner, &stated, &consented, ()).await
    }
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
        world: "locket:github-component/github",
        with: {
            "locket:kernel/types@3.0.0": ::locket::types,
            "locket:infrastructure/types@3.0.0": ::locket::schema::provider::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": ::locket::config::store,
        },
    });

    export!(Component with_types_in self);
}
