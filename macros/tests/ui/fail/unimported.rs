//! Fails to build: sends a request of `test:asker@1`, whose `client` the world does not import.

use locket::{Client as _, Principal, Record};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, locket::Schema)]
struct Ask(String);

impl locket::Request for Ask {
    const PACKAGE: &'static str = "test:asker@1";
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

async fn ask(_principal: Principal, request: Ask) -> locket::Result<String> {
    WORLD.send(&request).await
}

async fn noted(_record: Record<Note>) -> locket::Result<()> {
    Ok(())
}

fn main() {}
