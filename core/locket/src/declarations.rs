use std::future::ready;

use futures::{Stream, StreamExt as _, stream};
use schema::controller::{self, Part};
use schema::declaration::Declaration;

use crate::{Result, host, resources};

/// Returns the declaration that the host's kernel runs, and then each newer one. The stream never ends: after
/// an error, the next item asks the kernel again.
pub fn declarations() -> impl Stream<Item = Result<Declaration>> {
    let stored = stream::unfold(None, async |after: Option<Vec<u8>>| {
        let stored = host::declared(after.clone()).await;
        // A kernel without a declaration answers with none, and again once it has one.
        let digest = |stored: &Vec<host::Signed>| {
            let newest = stored.last();
            newest.map_or_else(Vec::new, |newest| newest.envelope.digest.clone())
        };
        let known = stored.as_ref().map(digest).ok();
        Some((stored, known.or(after)))
    });
    stored.filter_map(|stored| {
        ready(match stored {
            Ok(stored) => {
                let newest = stored.last();
                newest.and_then(|newest| Declaration::from_body(&newest.body).ok().map(Ok))
            }
            Err(error) => Some(Err(error.into())),
        })
    })
}

/// Returns the component's part of the declaration that its host's kernel runs, and then of each newer one.
/// The stream never ends: after an error, the next item asks the kernel again.
pub fn parts() -> impl Stream<Item = Result<Part>> {
    stream::unfold(None, async |after: Option<Vec<u8>>| {
        let part = resources::next(after.clone()).await;
        let part = part.and_then(|part| controller::read::<Part>(&part));
        let known = part.as_ref().map(|part| part.digest.clone()).ok();
        Some((part.map_err(Into::into), known.or(after)))
    })
}

/// Returns once another host of the locket has answered this one, or at once in a locket of one
/// host.
pub async fn answered() -> Result<()> {
    Ok(host::answered().await?)
}
