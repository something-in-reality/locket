//! What the providers share: the client of an API ([`http`]), its token ([`token`]), the
//! resources that it makes ([`places`] and [`wanted`]), the mark on what the locket made ([`owner`]), and a
//! new machine's disk ([`disk`]).

use std::collections::BTreeMap;

use locket::schema::declaration::Places;
use locket::schema::identity::{Id, Locket};
use locket::schema::setting::{HOST, LOCKET_ID, TOKEN, VERSION};
use locket::schema::{self, Name, Result};
use locket::{Declared, key};
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use crate::error::Error;

pub mod disk;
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

/// Returns what `declared` has `provider` make, or `retry` where that is not written for this version of the provider,
/// which the next one replaces once the host has switched.
pub fn places<'a>(declared: &'a Declared, provider: &Name) -> Result<Option<&'a Places>> {
    let Some(made) = declared.declaration.resources.get(provider) else {
        return Ok(None);
    };
    let (host, version) = (locket::setting(HOST)?, locket::setting::<String>(VERSION)?);
    let written = made.versions.get::<Name>(&host);
    if written.is_none_or(|written| written.as_str() != version) {
        let why = "the declaration is written for another version, which comes with the host's next system";
        return Err(schema::Error::Retry(why.to_owned()));
    }
    Ok(Some(&made.places))
}

/// Returns the [`places`] of `provider` with the settings of each resource as `T`.
pub fn wanted<T: DeserializeOwned>(
    declared: &Declared,
    provider: &Name,
) -> Result<BTreeMap<String, BTreeMap<String, T>>> {
    let places = places(declared, provider)?;
    let places = places.into_iter().flatten().map(|(place, resources)| {
        let resources = resources.iter().map(|(name, made)| {
            let what = format!("`{name}` of `{provider} {place}`");
            Ok((name.clone(), settings(&what, made)?))
        });
        Ok((place.clone(), resources.collect::<Result<_>>()?))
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

/// Returns the token of the provider's accounts, the secret [`TOKEN`], opened anew for each use, so that a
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
