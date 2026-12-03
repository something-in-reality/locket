//! GitHub as an [`engine::Provider`]: an owner's organization settings, memberships,
//! repositories and deploy keys, one [`engine::Kind`] each.
//!
//! The account file is [`Owner`]. A kind's state holds each field of the object that the file or
//! GitHub names, `None` for the rest. A declared state is the declaration over the held one
//! ([`agreeing`]): a field the declaration leaves out is GitHub's, and a field GitHub's answer
//! lacks is not compared, so `==` is agreement. An archived repository is frozen: GitHub holds it
//! read-only, so its `archived` alone is compared.
//!
//! | Kind | Key | Not declared |
//! |---|---|---|
//! | `organization` | the owner's login | never listed unless declared, never removed |
//! | `membership` | the user's login | removed |
//! | `repository` | the repository's name | archived |
//! | `deploy_key` | the repository's name and the key's title | removed |

use std::cmp::Ordering;
use std::fmt;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value as Json};

use super::{Client, Owner};
use crate::engine::{self, Held, Kind, Kinds, Known};
use crate::http::Unseen;

mod deploy_key;
mod membership;
mod organization;
mod repository;
#[cfg(test)]
mod tests;

pub(crate) use deploy_key::DeployKey;
pub(crate) use membership::Membership;
pub(crate) use organization::Organization;
pub(crate) use repository::Repository;

/// GitHub: the owners whose organizations and repositories the locket holds.
#[derive(Debug)]
pub(crate) struct Github;

impl engine::Provider for Github {
    const NAME: &'static str = "github";
    type Account = Owner;
    type Client<'a> = Client;

    fn kinds() -> Kinds<Github> {
        Kinds::new()
            .with::<Organization>()
            .with::<Membership>()
            .with::<Repository>()
            .with::<DeployKey>()
    }
}

/// A login or a repository's name, which GitHub holds in any case and tells apart without it.
#[derive(Debug, Clone)]
pub(crate) struct Login(String);

impl Login {
    /// Returns the login `name`, spelled as its source spells it.
    pub(crate) fn new(name: &str) -> Login {
        Login(name.to_owned())
    }

    /// Returns the login as spelled.
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl PartialEq for Login {
    fn eq(&self, other: &Login) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl Eq for Login {}

impl PartialOrd for Login {
    fn partial_cmp(&self, other: &Login) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Login {
    fn cmp(&self, other: &Login) -> Ordering {
        let lower = |login: &Login| login.0.to_ascii_lowercase();
        lower(self).cmp(&lower(other))
    }
}

impl fmt::Display for Login {
    /// Writes the login as spelled.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Returns the members of the state `state`, as the object it serializes as.
fn members<S: Serialize>(state: &S) -> Map<String, Json> {
    match serde_json::to_value(state) {
        Ok(Json::Object(object)) => object,
        _ => Map::new(),
    }
}

/// Returns `declared` over `held`: each field `held` holds takes the value `declared` states, or
/// its own; a field `held` lacks is dropped.
fn agreeing<S: Serialize + DeserializeOwned>(declared: &S, held: &S) -> S {
    let declared = members(declared);
    let merged = members(held)
        .into_iter()
        .map(|(field, value)| {
            let value = declared.get(&field).cloned().unwrap_or(value);
            (field, value)
        })
        .collect();
    serde_json::from_value(Json::Object(merged))
        .expect("a state reads as the object it serializes as")
}

/// Returns the fields of `desired` that differ from `held`.
fn changed<S: Serialize>(held: &S, desired: &S) -> Map<String, Json> {
    let held = members(held);
    members(desired)
        .into_iter()
        .filter(|(field, value)| held.get(field) != Some(value))
        .collect()
}

/// Returns a note of each field `declared` states of an object in `held` that GitHub's answer
/// lacks, which [`agreeing`] leaves uncompared.
fn unreturned<K: Kind>(declared: &[(K::Key, Known<K::State>)], held: &[Held<K>]) -> Vec<String> {
    let mut notes = Vec::new();
    for (key, known) in declared {
        let (Known::Now(state), Some(held)) = (known, held.iter().find(|held| held.key == *key))
        else {
            continue;
        };
        let returned = members(&held.state);
        for field in members(state).keys() {
            if !returned.contains_key(field) {
                notes.push(format!("`{key}`: {field} is not returned"));
            }
        }
    }
    notes
}

/// Returns the notes of the members of GitHub's answers that locket does not read.
fn notes(unseen: Unseen) -> Vec<String> {
    if unseen.is_empty() {
        Vec::new()
    } else {
        let paths: Vec<String> = unseen.into_iter().collect();
        vec![format!("returns unread fields: {}", paths.join(", "))]
    }
}
