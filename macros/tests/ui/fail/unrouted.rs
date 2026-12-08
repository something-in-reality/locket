//! Fails to check: routes no function to the world's `consumer` of `test:notes`.

use locket::Principal;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, locket::Schema)]
struct Ask(String);

impl locket::Request for Ask {
    const PACKAGE: &'static str = "test:asker@1";
    type Response = String;
}

locket::component! {
    "test:asker/handler" => ask,
}

async fn ask(_principal: Principal, request: Ask) -> locket::Result<String> {
    Ok(request.0)
}

fn main() {}
