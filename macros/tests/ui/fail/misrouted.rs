//! Fails to check: routes the handler of `test:asker` to a function that takes a request of
//! `test:echo@1`.

use locket::{Principal, Record};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, locket::Schema)]
struct Echo(String);

impl locket::Request for Echo {
    const PACKAGE: &'static str = "test:echo@1";
    type Response = String;
}

#[derive(Serialize, Deserialize, locket::Schema)]
struct Note(String);

impl locket::Event for Note {
    const TOPIC: &'static str = "test:notes@1";
    type Key = String;

    fn key(&self) -> String {
        self.0.clone()
    }
}

locket::component! {
    "test:asker/handler" => ask,
    "test:notes/consumer" => noted,
}

async fn ask(_principal: Principal, request: Echo) -> locket::Result<String> {
    Ok(request.0)
}

async fn noted(_record: Record<Note>) -> locket::Result<()> {
    Ok(())
}

fn main() {}
