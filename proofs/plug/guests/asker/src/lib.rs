//! `asker`: answers `proof:asker@1` by asking `echo`, or by publishing a note and reading it back.

use locket::{Caller, Refusal};
use types::{Asked, Asker, Note};

locket::component! {
    "proof:asker/answer" => answer,
}

async fn answer(_caller: Caller, request: Asker) -> Result<Asked, Refusal> {
    match request {
        Asker::Relay(echo) => Ok(Asked::Relayed(ask(&echo).await?)),
        Asker::Remember(note) => {
            publish(&note).await?;
            let read = get::<Note>(&note.name).await?;
            Ok(Asked::Remembered(read.and_then(|record| record.value)))
        }
    }
}
