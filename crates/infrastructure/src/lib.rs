//! Code shared by the makers of what vendors have: the vendor's API ([`http`]), its token ([`token`]), the
//! settings of an account or a machine ([`settings`]), the mark of what the locket made ([`owner`]), and a
//! new machine's disk ([`disk`]).
//!
//! A maker marks each thing that it creates at a vendor with a label or a description that contains
//! [`owner`], `locket <id>` with the locket's id in z-base-32. [`is_owner`] tells this locket's mark, alone
//! or followed by more text, from another's.

use locket::key;
use locket::schema::identity::{Id, Locket};
use locket::schema::setting::{LOCKET_ID, TOKEN};
use locket::schema::{self, Result};
use serde::de::DeserializeOwned;

pub use crate::error::Error;

pub mod disk;
mod error;
pub mod http;

/// The text an owner starts with, before the locket's id.
const OWNER: &str = "locket ";

/// Parses `settings`, the JSON of the settings of `what`, as the vendor's type `T`.
///
/// # Errors
///
/// Returns [`Error::Settings`] if the text is not JSON, has a field unknown to `T`, or has a value
/// that `T` does not parse.
///
/// # Examples
///
/// ```
/// #[derive(serde::Deserialize)]
/// #[serde(deny_unknown_fields)]
/// struct Settings {
///     zone: String,
/// }
///
/// let settings: Settings = infrastructure::settings("machine `forge`", r#"{"zone":"us-central1-a"}"#)?;
/// assert_eq!(settings.zone, "us-central1-a");
/// let refused = infrastructure::settings::<Settings>("machine `forge`", r#"{"zone":"a","cores":4}"#);
/// assert!(refused.is_err());
/// # Ok::<(), locket::schema::Error>(())
/// ```
pub fn settings<T: DeserializeOwned>(what: &str, settings: &str) -> Result<T, Error> {
    serde_json::from_str(settings).map_err(|source| Error::Settings {
        what: what.to_owned(),
        source,
    })
}

/// Returns the text that marks `locket` as the owner of the things a provider creates:
/// `locket <id>`, with the locket's id in z-base-32 ([`Id::to_z32`]).
///
/// # Examples
///
/// ```
/// use locket::schema::identity::{Root, Seed};
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?).id();
/// let owner = infrastructure::owner(&locket);
/// assert_eq!(owner, format!("locket {}", locket.to_z32()));
/// assert!(infrastructure::is_owner(&owner, &locket));
/// # Ok::<(), locket::schema::identity::Error>(())
/// ```
pub fn owner(locket: &Id<Locket>) -> String {
    format!("{OWNER}{}", locket.to_z32())
}

/// Returns the text that marks a thing in a vendor's account as this locket's: [`owner`] of the
/// setting `locket-id`.
///
/// # Errors
///
/// Returns the error of the setting.
pub fn mark() -> Result<String> {
    Ok(owner(&locket::setting(LOCKET_ID)?))
}

/// Returns the token of the vendor's accounts, which the declaration seals to the vendor's component
/// as the item [`TOKEN`]. It is opened again for each use, so a newer declaration's is used at once.
///
/// # Errors
///
/// Returns the kernel's error, and [`schema::Error::Reject`] if the declaration seals no token, or one that
/// is not text.
pub async fn token() -> Result<String> {
    let token = key::open::open(TOKEN.to_owned()).await?;
    let token = token.ok_or_else(|| {
        schema::Error::Reject("the declaration has no token of the vendor's accounts".to_owned())
    })?;
    let token = String::from_utf8(token);
    let token =
        token.map_err(|_| schema::Error::Reject("the vendor's token is not text".to_owned()))?;
    Ok(token.trim().to_owned())
}

/// Returns whether `text` marks `locket` as the owner: `locket <id>`, alone or followed by a
/// space and further text, where the id in z-base-32 is the id of `locket`.
pub fn is_owner(text: &str, locket: &Id<Locket>) -> bool {
    let Some(owned) = text.strip_prefix(OWNER) else {
        return false;
    };
    let id = owned.split_once(' ').map_or(owned, |(id, _)| id);
    Id::<Locket>::from_z32(id).is_ok_and(|id| id == *locket)
}
