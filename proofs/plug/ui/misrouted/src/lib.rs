//! Fails to check: routes `proof:asker/answer` to a function that takes a request of
//! `proof:echo@1`.

use locket::{Caller, Refusal};
use types::{Echo, Echoed};

locket::component! {
    "proof:asker/answer" => answer,
}

async fn answer(_caller: Caller, request: Echo) -> Result<Echoed, Refusal> {
    Err(Refusal::Reject(request.text))
}
