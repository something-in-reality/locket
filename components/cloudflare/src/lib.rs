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

use bindings::exports::locket::dns::provider as wit;
use bindings::wasi::config::store;
use locket::guest::component::types;
use locket::provider::{Change, Kind, Outcome, Record};
use locket::{Error, Result};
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

impl wit::Guest for Component {
    async fn plan(
        records: Vec<wit::Record>,
    ) -> std::result::Result<Vec<wit::Change>, types::Error> {
        let changes = account()?
            .plan(records.into_iter().map(Record::from).collect())
            .await?;
        Ok(changes.into_iter().map(wit::Change::from).collect())
    }

    async fn apply(
        changes: Vec<wit::Change>,
    ) -> std::result::Result<Vec<wit::Outcome>, types::Error> {
        let changes = changes.into_iter().map(Change::from).collect();
        let outcomes = provider::apply(&account()?, changes).await?;
        Ok(outcomes.into_iter().map(wit::Outcome::from).collect())
    }
}

/// Returns the account the settings name.
fn account() -> Result<Cloudflare> {
    Ok(Cloudflare::new(
        setting(TOKEN)?,
        &setting(locket::setting::LOCKET)?,
    ))
}

/// Returns the setting `name`.
fn setting(name: &str) -> Result<String> {
    let value = store::get(name).map_err(|error| match error {
        store::Error::Upstream(message) | store::Error::Io(message) => Error::Retry(message),
    })?;
    value.ok_or_else(|| Error::Reject(format!("no setting `{name}`")))
}

impl From<wit::Kind> for Kind {
    fn from(kind: wit::Kind) -> Kind {
        match kind {
            wit::Kind::A => Kind::A,
            wit::Kind::Aaaa => Kind::Aaaa,
            wit::Kind::Caa => Kind::Caa,
            wit::Kind::Cname => Kind::Cname,
            wit::Kind::Mx => Kind::Mx,
            wit::Kind::Ns => Kind::Ns,
            wit::Kind::Srv => Kind::Srv,
            wit::Kind::Tlsa => Kind::Tlsa,
            wit::Kind::Txt => Kind::Txt,
        }
    }
}

impl From<Kind> for wit::Kind {
    fn from(kind: Kind) -> wit::Kind {
        match kind {
            Kind::A => wit::Kind::A,
            Kind::Aaaa => wit::Kind::Aaaa,
            Kind::Caa => wit::Kind::Caa,
            Kind::Cname => wit::Kind::Cname,
            Kind::Mx => wit::Kind::Mx,
            Kind::Ns => wit::Kind::Ns,
            Kind::Srv => wit::Kind::Srv,
            Kind::Tlsa => wit::Kind::Tlsa,
            Kind::Txt => wit::Kind::Txt,
        }
    }
}

impl From<wit::Record> for Record {
    fn from(record: wit::Record) -> Record {
        Record {
            name: record.name,
            kind: record.kind.into(),
            value: record.value,
        }
    }
}

impl From<Record> for wit::Record {
    fn from(record: Record) -> wit::Record {
        wit::Record {
            name: record.name,
            kind: record.kind.into(),
            value: record.value,
        }
    }
}

impl From<wit::Change> for Change<Record> {
    fn from(change: wit::Change) -> Change<Record> {
        match change {
            wit::Change::Create(record) => Change::Create(record.into()),
            wit::Change::Update(wit::Update { from, to }) => Change::Update {
                from: from.into(),
                to: to.into(),
            },
            wit::Change::Delete(record) => Change::Delete(record.into()),
        }
    }
}

impl From<Change<Record>> for wit::Change {
    fn from(change: Change<Record>) -> wit::Change {
        match change {
            Change::Create(record) => wit::Change::Create(record.into()),
            Change::Update { from, to } => wit::Change::Update(wit::Update {
                from: from.into(),
                to: to.into(),
            }),
            Change::Delete(record) => wit::Change::Delete(record.into()),
        }
    }
}

impl From<Outcome<Record>> for wit::Outcome {
    fn from(outcome: Outcome<Record>) -> wit::Outcome {
        match outcome {
            Outcome::Made(record) => wit::Outcome::Made(record.into()),
            Outcome::Deleted => wit::Outcome::Deleted,
            Outcome::Failed(reason) => wit::Outcome::Failed(reason),
        }
    }
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Component`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Component;

    wit_bindgen::generate!({
        path: ".",
        world: "locket:cloudflare-component/cloudflare",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:http/types@0.3.2": ::wasip3::http::types,
            "wasi:http/client@0.3.2": ::wasip3::http::client,
            "wasi:config/store@0.2.0-rc.1": generate,
        },
    });

    export!(Component with_types_in self);
}
