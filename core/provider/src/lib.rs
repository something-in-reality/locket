//! What a provider is written with: the client of an API ([`http`]), its token ([`token`]), the resources
//! that it makes ([`wanted`]), and the mark on what the locket made ([`owner`]).
//!
//! # Write a provider
//!
//! A provider makes what the accounts of one service have, such as repositories or DNS records. It is a
//! component in a repository of its own. Begin with the template, a whole provider of a service that is made
//! up, with its tests:
//!
//! ```console
//! $ locket new provider paper
//! ```
//!
//! | File | What it says |
//! |---|---|
//! | `flake.nix` | `lib.provider` of locket's flake, with `account`, and `zones = true` for a DNS service |
//! | `account.nix` | The options of an account, as a NixOS module has options, and `config.resources`: each resource that they mean, by its name, with its settings |
//! | `world.wit` | What the provider may call: the world `locket:controller/controller`, `wasi:http/client` for the service's API, and `locket:key/open` for the token |
//! | `src/lib.rs` | A [`Controller`](controller::Controller), exported by [`controller::export!`] |
//!
//! Whoever uses it adds its flake as an input, and names a folder with the input's name:
//!
//! ```nix
//! inputs.paper.url = "github:somebody/paper";       # flake.nix
//! accounts.paper = ./accounts/paper;                # locket.nix
//! ```
//!
//! The folder has `default.nix`, each account by its name with the options of `account.nix`, and
//! `token.secret`, the token of the service, sealed by `locket seal`. With an account the provider runs on
//! the locket's builder. A diff shows what it would make, and a deploy has it make that. The provider's
//! `flake.lock` holds the version of locket that it is built with, its crates and its WIT: `nix flake update
//! locket` moves it to another. In `nix develop`, `cargo` uses the same crates.
//!
//! Of Locket's repository a provider uses the crates `locket`, `controller` and `provider` alone. The types
//! of the others are in `locket::schema`. And it makes no machines: those are of Locket's own providers for
//! now.
//!
//! ## Places and resources
//!
//! An account is a *place*. [`open`](controller::Controller::open) returns what each request there needs,
//! such as a [`Client`] with the token. [`find`](controller::Controller::find) returns what is there,
//! [`plan`](controller::Controller::plan) the difference, a pure function, and
//! [`make`](controller::Controller::make) makes one step of it. All of them run again until nothing differs,
//! so a step may be made twice, and one that failed is made again. Return
//! [`Retry`](locket::schema::Error::Retry) for what may pass later, and
//! [`Reject`](locket::schema::Error::Reject) for what will not; the client's errors say which they are.
//!
//! A deletion that loses what cannot be made again is a change that is [`losing`](controller::Change::losing)
//! it: it is made once a person names it in a deploy.
//!
//! ## What the locket made
//!
//! A resource of the locket's carries its [`mark`] in a field of the service's, such as a comment, a
//! description or a label. One without it is somebody else's, which
//! [`Found::theirs`](controller::Found::theirs) says: it is never changed.
//!
//! Where a service has no such field, a second object beside the resource carries the mark. It is written
//! with the resource or before it, and deleted with it or after it, so nothing of the locket's is ever
//! without one. For a DNS record that is a text record whose name has the record's type, as ExternalDNS keeps
//! them: for `www.example.org A` the record `_locket-a.www.example.org TXT`. A resource that cannot be told
//! from somebody else's in any way is not one for a provider.
//!
//! ## The records of a DNS service
//!
//! A provider whose flake says `zones = true` has a zone for each account, and is given the records of the
//! locket's names in the longest zone that each ends with, beside what its own options mean:
//!
//! | Resource | Its settings |
//! |---|---|
//! | `address <name>` | The name of a *host*, whose public addresses are the `A` and `AAAA` records of `<name>`. The host says them in its [`Status`](locket::schema::kernel::Status), which [`Facts`](controller::Facts) read |
//! | `record <name> <TYPE>` | A list of the records' data, as a zone file writes it |
//!
//! ## Tests
//!
//! What a provider touches is all in its place, so a test opens one itself: `Client::answered_by` has a
//! function answer the requests in the service's stead, and `controller::test::settle` makes what is wanted
//! there as a deploy does. Both need the feature `test-utils` of their crate. The template's tests are an
//! example.
//!
//! ## Trust
//!
//! A provider is not `root` anywhere, and reads no other secret than its token. But it has that token, and
//! `wasi:http/client` reaches any site: a provider that means harm can send the token anywhere. So use one
//! only from somebody whom you would give the token itself, and give it a token that may do no more than it
//! must.
//!
//! [`Client`]: http::Client

use std::collections::BTreeMap;

use locket::controller::Part;
use locket::key;
use locket::schema::identity::{Id, Locket};
use locket::schema::setting::{LOCKET_ID, TOKEN};
use locket::schema::{self, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use crate::error::Error;

mod error;
pub mod http;

const OWNER: &str = "locket ";

/// Reads `settings`, those of `what`, which the error names.
pub fn settings<T: DeserializeOwned>(what: &str, settings: &Value) -> Result<T, Error> {
    T::deserialize(settings).map_err(|source| Error::Settings {
        what: what.to_owned(),
        source,
    })
}

/// Returns the resources of each place of `part`, by name, with the settings of each as `T`.
pub fn wanted<T: DeserializeOwned>(part: &Part) -> Result<BTreeMap<String, BTreeMap<String, T>>> {
    let places = part.places.clone().into_iter().map(|(place, resources)| {
        let resources = resources.into_iter().map(|(name, made)| {
            let what = format!("`{name}` of `{place}`");
            Ok((name, settings(&what, &made)?))
        });
        let resources = resources.collect::<Result<_>>()?;
        Ok((place, resources))
    });
    places.collect()
}

/// Returns the text that marks a resource as made by `locket`: `locket <id>`, with its id in z-base-32.
pub fn owner(locket: &Id<Locket>) -> String {
    format!("{OWNER}{}", locket.to_z32())
}

/// Returns the mark of this locket, [`owner`] of the setting `locket-id`.
pub fn mark() -> Result<String> {
    Ok(owner(&locket::setting(LOCKET_ID)?))
}

/// Returns the token of the provider's accounts, the secret [`TOKEN`], opened anew for each pass, so that a
/// newer declaration's is used at once. The provider of a first account has it once that is deployed.
pub async fn token() -> Result<String> {
    let token = key::open::secret(TOKEN.to_owned()).await?;
    let token = token.ok_or_else(|| {
        schema::Error::Retry("the token of the provider's accounts comes with a deploy".to_owned())
    })?;
    let token = String::from_utf8(token);
    let token =
        token.map_err(|_| schema::Error::Reject("the provider's token is not text".to_owned()))?;
    Ok(token.trim().to_owned())
}

/// Returns whether `text` is the mark of `locket`, alone or followed by a space and more text.
pub fn is_owner(text: &str, locket: &Id<Locket>) -> bool {
    let Some(owned) = text.strip_prefix(OWNER) else {
        return false;
    };
    let id = owned.split_once(' ').map_or(owned, |(id, _)| id);
    Id::<Locket>::from_z32(id).is_ok_and(|id| id == *locket)
}
