//! Fails to build: asks `proof:asker@1`, which its world does not import `ask` of.

use locket::{Caller, Refusal};
use types::{Asked, Asker};

locket::component! {
    "proof:asker/answer" => answer,
}

async fn answer(_caller: Caller, request: Asker) -> Result<Asked, Refusal> {
    ask(&request).await
}
