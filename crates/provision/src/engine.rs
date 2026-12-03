//! The engine: the plan and the apply of every provider's accounts, written once over typed
//! kinds.
//!
//! A provider is a [`Provider`]: the grammar of its account files, the client its token opens,
//! and the [`Kinds`] of object it holds, each a [`Kind`] with a typed key and
//! [`State`](Kind::State). The engine knows no provider and no kind: a new kind is one file
//! implementing [`Kind`] and one [`Kinds::with`] line. [`observe`] lists each account, [`plan`]
//! decides each object's [`Change`] from what is declared and held, and [`apply`] makes the
//! changes still as planned.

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
pub use plan::{Change, Difference, Entry, Failed, Note, Plan, plan, text};
pub use registry::Kinds;
#[cfg(test)]
pub(crate) use tests::render;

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
}

impl Error {
    /// Returns whether the same call can succeed later: never, each is the declaration's or the
    /// code's.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        match self {
            Error::File { .. } | Error::Provider { .. } | Error::Duplicate { .. } => false,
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
