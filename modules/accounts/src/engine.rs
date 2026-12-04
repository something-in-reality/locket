//! The engine: the plan and the apply of every provider's accounts, written once over typed
//! kinds.
//!
//! A provider is a [`Provider`]: the grammar of its account files, the client its token opens,
//! and the [`Kinds`] of object it holds, each a [`Kind`] with a typed key and
//! [`State`](Kind::State). The engine knows no provider and no kind: a new kind is one file
//! implementing [`Kind`] and one [`Kinds::with`] line. [`observe`] lists each account, [`plan()`]
//! decides each object's [`Change`] from what is declared and held, and [`apply()`] makes the
//! changes still as planned.

mod accounts;
mod apply;
mod kind;
mod observed;
mod plan;
mod registry;
#[cfg(test)]
mod tests;

pub(crate) use accounts::{Accounts, read};
pub(crate) use apply::{Outcome, apply, observe};
pub(crate) use kind::{Client, Context, Held, Kind, Known, Listing, Provider, Refused, Undeclared};
pub(crate) use observed::Address;
#[cfg(test)]
pub(crate) use observed::Observed;
#[cfg(test)]
pub(crate) use plan::Plan;
pub(crate) use plan::{Change, Entry, plan};
pub(crate) use registry::{Kinds, differences};
#[cfg(test)]
pub(crate) use tests::{changes, difference, entry, held};

pub(crate) use crate::Failure;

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
