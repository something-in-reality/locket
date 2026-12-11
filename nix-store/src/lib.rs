//! What the nix components share: nix's command line and log, a store path moved between hosts
//! as nix's own export format, and a host switched to the declaration.
//!
//! - [`store`]: the host's store through `nix-store`, as `locket:nix/store` and `locket:nix/copy`
//!   read and add to it, what a host fetches through another's, and the links that root what a
//!   component keeps.
//! - [`log`]: nix's command line, and its standard error under `--log-format internal-json`: what
//!   a build reports, and what a failure reports.
//! - [`system`]: a host switched to the declaration: one round over each platform's own
//!   observation, pure `next` and steps.
//! - [`reconcile`]: a controller's `wasi:cli/run`, a round of work toward each declaration as it
//!   becomes the newest.
//!
//! # Examples
//!
//! Fetch a host's system, first from nix's substituters and then from its builder:
//!
//! ```no_run
//! use locket::schema::nix::StorePath;
//!
//! # async fn fetched(system: StorePath) -> nix_store::Result<()> {
//! nix_store::store::fetch(&[system]).await?;
//! # Ok(())
//! # }
//! ```

mod error;
pub mod log;
pub mod store;
pub mod system;

use std::convert::Infallible;
use std::future::{Future, pending};
use std::pin::pin;
use std::sync::Arc;

use futures::future::{Either, select};
use locket::schema::declaration::Declaration;
use locket::schema::{Report, Transient as _};
use locket::{declarations, retry};

pub use error::{Error, Result};

/// Reconciles toward the newest declaration for as long as the component runs.
///
/// Calls `round` with each declaration the locket's key signs once it is the newest
/// ([`declarations`]): again after each failure that may pass, as [`retry`] does, and no more
/// once it ends. A failure that will not pass is written to standard error, as `what` having
/// failed. A round under way is dropped once a newer declaration is published.
///
/// # Errors
///
/// Returns [`Error::Locket`] where the component is not granted to read `locket:declaration`, or
/// a newer declaration no longer grants it.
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
