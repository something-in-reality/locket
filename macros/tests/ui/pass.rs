//! A component of the world: its handler of `test:asker` matches over the package's two
//! operations and asks `test:echo`, its handler of `test:bytes` takes the import and the bytes,
//! and its consumer takes `test:notes`.

use locket::{Client as _, Import, Package, Principal, Record, Request, respond};
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, locket::Schema, derive_more::From)]
enum Asker {
    Ask(Ask),
    Count(Count),
}

impl Package for Asker {
    const NAME: &'static str = "test:asker@1";
}

#[derive(Serialize, Deserialize, locket::Schema)]
struct Ask(String);

impl Request for Ask {
    type Response = String;
    type Package = Asker;
}

#[derive(Serialize, Deserialize, locket::Schema)]
struct Count;

impl Request for Count {
    type Response = u64;
    type Package = Asker;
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

locket::component! {
    "test:asker/handler" => ask,
    "test:bytes/handler" => bytes,
    "test:notes/consumer" => noted,
}

async fn ask(_principal: Principal, request: Asker) -> locket::Result<Vec<u8>> {
    match request {
        Asker::Ask(ask) => Ok(respond::<Ask>(&WORLD.send(Echo(ask.0)).await?)),
        Asker::Count(Count) => Ok(respond::<Count>(&0)),
    }
}

async fn bytes(_principal: Principal, import: Import, request: Vec<u8>) -> locket::Result<Vec<u8>> {
    let _ = import.interface;
    Ok(request)
}

async fn noted(_record: Record<Note>) -> locket::Result<()> {
    Ok(())
}

fn main() {}
