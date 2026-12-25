use futures::Stream;
use futures::stream;
use schema::controller::Part;

use crate::{Result, resources};

/// Returns the component's part of the declaration that its host's kernel runs, and then of each newer one. The stream
/// never ends: after an error, the next item asks the kernel again.
pub fn parts() -> impl Stream<Item = Result<Part>> {
    stream::unfold(None, async |after: Option<Vec<u8>>| {
        let part = resources::next(after.clone()).await;
        let known = part.as_ref().map(|part| part.digest.clone()).ok();
        Some((part.map_err(Into::into), known.or(after)))
    })
}
