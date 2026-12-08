//! Fails to check: routes the handler of `test:asker` to a function that takes the wire type of
//! `test:echo@1`.

use locket::{Client as _, Import, Package, Principal, Record, Request, respond};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, locket::Schema)]
struct Ask(String);

impl Package for Ask {
    const NAME: &'static str = "test:asker@1";
}

impl Request for Ask {
    type Response = String;
    type Package = Self;
}

#[derive(Serialize, Deserialize, locket::Schema)]
struct Echo(String);

impl Package for Echo {
    const NAME: &'static str = "test:echo@1";
}

impl Request for Echo {
    type Response = String;
    type Package = Self;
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

async fn bytes(_principal: Principal, _import: Import, request: Vec<u8>) -> locket::Result<Vec<u8>> {
    Ok(request)
}

async fn noted(_record: Record<Note>) -> locket::Result<()> {
    Ok(())
}

locket::component! {
    "test:asker/handler" => ask,
    "test:bytes/handler" => bytes,
    "test:notes/consumer" => noted,
}

async fn ask(_principal: Principal, request: Echo) -> locket::Result<Vec<u8>> {
    Ok(respond::<Echo>(&request.0))
}

fn main() {}
