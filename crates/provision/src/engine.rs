//! The engine: the plan and the apply of every provider's accounts, written once over typed
//! kinds.
//!
//! An account is a file `accounts/<provider>/<account>.toml` with the provider's token. A
//! provider is a [`Provider`]: the grammar of its account files, the client its token opens, and
//! the [`Kinds`] of object it holds. A kind is a [`Kind`]: one sort of object an account holds,
//! such as a DNS record or a repository, with its typed key and its typed [`State`](Kind::State).
//! The engine knows no provider and no kind: it reaches each through the registry its provider
//! lists, so a new kind is one file implementing [`Kind`] and one [`Kinds::with`] line.
//!
//! # What a kind supplies
//!
//! | Item | States |
//! |---|---|
//! | [`Kind::Key`] | what tells an object from its siblings |
//! | [`Kind::State`] | the object's fields, normalised as the declaration is parsed, so `==` is agreement |
//! | [`Kind::NAME`], [`Kind::AFTER`] | its name, and the kinds it is created after and deleted before |
//! | [`Kind::UNDECLARED`] | what happens to a held object the declaration does not state |
//! | [`Kind::desired`] | the objects the account's file and the locket's hosts state, by key |
//! | [`Kind::notes`] | what the declaration leaves unmet, which [`plan`] reports |
//! | [`Kind::replaces`] | whether a change needs a new object |
//! | [`Kind::effect`] | what a change does beyond setting the object's fields |
//! | [`Kind::list`], [`create`](Kind::create), [`update`](Kind::update), [`delete`](Kind::delete) | the provider's calls |
//! | [`Kind::LIMIT`] | how long one call has to finish |
//!
//! `list` returns only the objects the locket may act on, with notes for what the provider says
//! of the rest. A call returns a [`Failure`](crate::Failure): an object the provider answers
//! does not exist is [`Failure::Absent`](crate::Failure::Absent).
//!
//! # What the engine does
//!
//! - [`observe`] lists each account, its kinds in order. A kind whose list fails holds the
//!   failure, and so does each kind after it, unlisted; the account's other kinds are listed. The
//!   result is an [`Observed`].
//! - [`plan`] is pure. It calls each kind's `desired` with a [`Context`]: the account's file, the
//!   locket ([`Context::locket`]), every account's file and the [`Observed`]. It compares each
//!   state with the held one through its serialisation, and decides each object's [`Change`]: a
//!   difference is an update, or a replacement where [`Kind::replaces`] says so; an object held
//!   and not declared follows [`Kind::UNDECLARED`]. A declaration that waits on an object not yet
//!   held is [`Known::After`] that object's [`Address`], and its change is [`Change::Pending`].
//!   An object kept by [`Undeclared::Keep`] and each kind's [`Kind::notes`] are the plan's
//!   [`Note`]s. Each object a failed kind declares is [`Change::Failed`], and a failed kind that
//!   declares none is a note.
//! - [`apply`] makes the plan's changes. Kinds are ordered by [`Kind::AFTER`]: creations,
//!   updates and replacements in that order, then deletions and retirements in the reverse.
//!   Accounts go on together; a failed change stops its account's later changes of its kind and
//!   of the kinds after it, and the failure is reported as its [`Outcome`], never raised. Once what a pending change waits on exists, the
//!   pass plans again and makes the change.
//! - [`render`] writes a plan as text.
//!
//! [`Accounts::add`] refuses a provider whose kinds' `AFTER` form a cycle ([`Error::Cycle`]).

mod accounts;
mod apply;
mod kind;
mod observed;
mod plan;
mod registry;
#[cfg(test)]
mod tests;

pub use accounts::{Accounts, read};
pub use apply::{Outcome, apply, observe};
pub use kind::{
    Client, Context, Declared, Held, Kind, Known, Listing, Provider, Refused, Undeclared,
};
pub use observed::{Address, Observed};
pub use plan::{Change, Difference, Entry, Failed, Note, Plan, plan, render, text};
pub use registry::Kinds;

pub use crate::Failure;

/// Why an account could not be added to [`Accounts`].
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The account's file does not read as its provider's grammar.
    #[error("the file of `{provider}/{account}` does not read")]
    File {
        /// The provider's name.
        provider: &'static str,
        /// The account.
        account: String,
        /// Why it does not read.
        #[source]
        source: Box<toml::de::Error>,
    },
    /// No provider has the name of a directory of `accounts/`.
    #[error("unknown provider `{provider}`")]
    Provider {
        /// The directory's name.
        provider: String,
    },
    /// The account is already added.
    #[error("`{provider}/{account}` is added twice")]
    Duplicate {
        /// The provider's name.
        provider: &'static str,
        /// The account.
        account: String,
    },
    /// A kind comes after a kind its provider does not list.
    #[error("`{kind}` of `{provider}` comes after `{after}`, which the provider does not list")]
    Unknown {
        /// The provider's name.
        provider: &'static str,
        /// The kind.
        kind: &'static str,
        /// The name it comes after.
        after: &'static str,
    },
    /// The provider's kinds come after one another in a cycle.
    #[error("the kinds of `{provider}` come after one another in a cycle")]
    Cycle {
        /// The provider's name.
        provider: &'static str,
        /// The kinds that cannot be ordered: the cycle and what comes after it.
        kinds: Vec<&'static str>,
    },
}

impl Error {
    /// Returns whether the same call can succeed later: never, each is the declaration's or the
    /// code's.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::File { .. }
            | Error::Provider { .. }
            | Error::Duplicate { .. }
            | Error::Unknown { .. }
            | Error::Cycle { .. } => false,
        }
    }
}

/// Returns what `call` returns within `limit`, or the failure of a call whose outcome is unknown.
pub(crate) async fn bounded<T>(
    limit: std::time::Duration,
    call: impl Future<Output = crate::http::Call<T>>,
) -> crate::http::Call<T> {
    tokio::time::timeout(limit, call).await.unwrap_or_else(|_| {
        Err(Failure::Unknown(format!(
            "timed out after {}",
            jiff::fmt::friendly::SpanPrinter::new().unsigned_duration_to_string(&limit)
        )))
    })
}
