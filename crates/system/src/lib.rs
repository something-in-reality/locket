//! Code shared by the system components, `nix`, `nixos` and `nix-darwin`: running nix and
//! reading its log, moving store paths between hosts as a nix binary cache does, and switching a
//! host to the declaration.
//!
//! - [`store`]: access to the host's store through `nix-store`, which `locket:nix/cache` and
//!   `locket:nix/copy` serve; fetching paths through a builder's cache; and the links that act as
//!   GC roots for the paths a component keeps.
//! - [`cache`]: a binary cache in a directory of the host, from which `nix copy` adds what a host
//!   fetches or the operator copies.
//! - [`log`]: nix's command line, and parsing its standard error under
//!   `--log-format internal-json` for build progress and failures.
//! - [`host`]: switching a host to the declaration, as one round that combines each
//!   platform's own observation with a pure `next` function and steps.
//! - [`reconcile`]: a controller's `wasi:cli/run`, which runs a round of work toward each
//!   declaration once it becomes the newest.
//!
//! # Examples
//!
//! Fetch a host's system for the declaration of serial 2, first from nix's substituters and then
//! from the host's builder, whose narinfos `key` signs:
//!
//! ```no_run
//! use locket::schema::nix::StorePath;
//! use locket::schema::nix::narinfo::CacheKey;
//!
//! # async fn fetched(system: StorePath, key: CacheKey) -> system::Result<()> {
//! system::store::fetch(2, &[system], &[key]).await?;
//! # Ok(())
//! # }
//! ```

pub mod cache;
mod error;
pub mod host;
pub mod log;
pub mod store;

use std::convert::Infallible;
use std::future::{Future, pending};
use std::pin::pin;
use std::sync::Arc;

use futures::future::{Either, select};
use locket::schema::declaration::Declaration;
use locket::schema::nix::Attempt;
use locket::schema::{Report, Transient as _};
use locket::{declarations, retry};

pub use error::{Error, Result};

/// Reconciles toward the newest declaration for as long as the component runs.
///
/// Calls `round` with each declaration signed by the locket's key once it becomes the newest
/// ([`declarations`]). After a transient failure, `round` is called again, as with [`retry`];
/// once it ends, it is not called again for that declaration. A permanent failure is written
/// to standard error as a failure of `what`. A running round is dropped once a newer
/// declaration is published.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the component has no grant to read `locket.declaration.v7`, or a
/// newer declaration removes that grant.
pub async fn reconcile<F, Fut>(what: &str, round: F) -> Result<Infallible>
where
    F: Fn(Arc<Declaration>) -> Fut,
    Fut: Future<Output = Result<()>>,
{
    let mut declarations = declarations().await?;
    let mut newest = Arc::new(declarations.next().await?);
    loop {
        let newer = {
            let reconciled = pin!(async {
                let ended = retry(what, Error::is_transient, || round(newest.clone())).await;
                if let Err(error) = ended {
                    eprintln!("{what} failed: {}", Report::new(&error));
                }
                pending::<Infallible>().await
            });
            match select(pin!(declarations.next()), reconciled).await {
                Either::Left((newer, _)) => newer?,
                Either::Right((never, _)) => match never {},
            }
        };
        newest = Arc::new(newer);
    }
}

/// The next step for work specified by a declaration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Due {
    /// Start a new attempt at the declaration's serial.
    Begin,
    /// Resume the attempt at the declaration's serial, which has not ended.
    Resume,
    /// Nothing: the attempt at the declaration's serial ended, either successfully or rejected.
    Done,
}

/// Returns the next step for work specified by the declaration with `serial`, given the last
/// attempt.
///
/// If there is no attempt or the attempt is for an older serial, a new attempt begins. An attempt
/// at this serial that has not ended is resumed. An attempt at this serial that has ended is final
/// until a declaration with a newer serial. A transient failure within an attempt is retried and
/// never ends the attempt.
///
/// # Examples
///
/// ```
/// use locket::schema::nix::Attempt;
/// use system::{Due, due};
///
/// assert_eq!(due(2, None), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 1, ended: true })), Due::Begin);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: false })), Due::Resume);
/// assert_eq!(due(2, Some(Attempt { serial: 2, ended: true })), Due::Done);
/// ```
pub fn due(serial: u64, attempt: Option<Attempt>) -> Due {
    match attempt {
        Some(attempt) if attempt.serial >= serial && attempt.ended => Due::Done,
        Some(attempt) if attempt.serial >= serial => Due::Resume,
        Some(_) | None => Due::Begin,
    }
}

#[cfg(test)]
mod tests {
    use locket::schema::nix::Attempt;

    use super::{Due, due};

    #[test]
    fn due_begins_resumes_or_stands_by_serial() {
        let attempt = |serial, ended| Some(Attempt { serial, ended });
        let attempts = [None, attempt(1, true), attempt(2, false), attempt(2, true)];
        let expected = [Due::Begin, Due::Begin, Due::Resume, Due::Done];
        assert_eq!(attempts.map(|attempt| due(2, attempt)), expected);
    }
}
