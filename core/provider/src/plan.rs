//! [`Plan`], [`Change`] and [`Outcome`]: what a provider says it will do and did.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::Arc;

use crate::error::BoxError;
use crate::required::Requirement;

/// The changes that make a provider's accounts what the locket requires.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    /// The changes, in the order they are made.
    pub changes: Vec<Change>,
    /// The requirements the accounts satisfy once the changes are made.
    pub satisfies: BTreeSet<Requirement>,
    /// Why the accounts do not satisfy each requirement of a kind the provider holds.
    pub unmet: BTreeMap<Requirement, Arc<dyn std::error::Error + Send + Sync>>,
    /// What `deploy` prints beside the changes and acts on in no way.
    pub notes: Vec<String>,
    /// The objects the plan leaves as they are.
    pub unchanged: usize,
    /// The declared objects the provider cannot plan. A plan with one is shown and never applied.
    pub refused: Vec<Refused>,
}

/// A declared object a provider cannot plan, as one another locket holds.
#[derive(Debug, Clone)]
pub struct Refused {
    /// The object, in the provider's words: `<provider>/<account>/<kind>/<key>`.
    pub object: String,
    /// Why the provider refuses it.
    pub reason: Reason,
}

/// Why a provider refuses a declared object.
#[derive(Debug, Clone, thiserror::Error)]
pub enum Reason {
    /// Another locket holds the object.
    #[error("held by locket `{owner}`")]
    Foreign {
        /// The other locket's id, as its mark on the object writes it.
        owner: String,
    },
    /// The provider fails to plan the object.
    #[error(transparent)]
    Failed(Arc<dyn std::error::Error + Send + Sync>),
}

impl Plan {
    /// Returns the number of changes of `action`.
    #[must_use]
    pub fn count(&self, action: Action) -> usize {
        self.changes.iter().filter(|c| c.action == action).count()
    }
}

/// One change to an object of an account.
///
/// Its [`Display`](fmt::Display) is the plan's line: the action's sign and the object, then each
/// difference on a line of its own.
///
/// # Examples
///
/// ```
/// use provider::{Action, Change};
///
/// let change = Change {
///     action: Action::Update,
///     object: "cloudflare/example.com/record/mail A".to_owned(),
///     differences: vec!["value: 192.0.2.1 -> 192.0.2.2".to_owned()],
/// };
/// assert_eq!(
///     change.to_string(),
///     "~ cloudflare/example.com/record/mail A\n    value: 192.0.2.1 -> 192.0.2.2",
/// );
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// What the change does.
    pub action: Action,
    /// The object, in the provider's words: `<provider>/<account>/<kind>/<key>`.
    pub object: String,
    /// What differs, each `<field>: <held> -> <declared>`.
    pub differences: Vec<String>,
}

impl fmt::Display for Change {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.action.sign(), self.object)?;
        self.differences
            .iter()
            .try_for_each(|difference| write!(f, "\n    {difference}"))
    }
}

/// What a [`Change`] does, by which `deploy` counts it.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, strum::Display, strum::EnumIter,
)]
#[strum(serialize_all = "lowercase")]
pub enum Action {
    /// Makes an object.
    Create,
    /// Changes an object in place.
    Update,
    /// Removes an object and makes it again.
    Replace,
    /// Removes an object.
    Delete,
}

impl Action {
    /// Returns the sign a plan's line begins with: `+`, `~`, `±` or `-`.
    #[must_use]
    pub fn sign(self) -> char {
        match self {
            Action::Create => '+',
            Action::Update => '~',
            Action::Replace => '±',
            Action::Delete => '-',
        }
    }
}

/// How a [`Change`] ended.
#[derive(Debug)]
pub enum Outcome {
    /// It was made; with the id the account gave the object, where it gave one.
    Done(Option<String>),
    /// It was not made: the accounts, read again, no longer hold it as the plan did.
    Left(String),
    /// It failed.
    Failed(BoxError),
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Outcome::Done(None) => f.write_str("done"),
            Outcome::Done(Some(id)) => write!(f, "done, `{id}`"),
            Outcome::Left(why) => write!(f, "left: {why}"),
            Outcome::Failed(_) => f.write_str("failed"),
        }
    }
}
