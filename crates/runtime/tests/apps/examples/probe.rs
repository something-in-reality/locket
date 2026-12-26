//! Shows what an app observes.

wit_bindgen::generate!({ world: "test:shop/probe", generate_all });

use std::{
    collections::hash_map::RandomState,
    hash::BuildHasher,
    time::{SystemTime, UNIX_EPOCH},
};

use exports::test::shop::on_command::{Command, Guest, Meta};
use locket::events::request::Request;
use test::shop::note::{self, Note};

struct Probe;

export!(Probe);

fn publish(id: &str, text: String) {
    note::publish(id, Some(&Note { text }));
}

impl Guest for Probe {
    async fn handle(event: Meta, value: Option<Command>) {
        match value {
            Some(Command::Inputs) => {
                let time = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
                let random = RandomState::new().hash_one(0);
                publish(&event.id, format!("{time} {random}"));
            }
            Some(Command::Notes) => {
                publish("list/a", "first".into());
                publish("list/a", "second".into());
                publish("list/b", "removed".into());
                note::publish("list/b", None);
                publish("listed", "not below `list`".into());
                let read = note::read("list/a".into()).await.unwrap().text;
                let ids = note::list("list".into()).await.into_iter().map(|(id, _)| id);
                publish(&event.id, format!("{read}; {}", ids.collect::<Vec<_>>().join(", ")));
            }
            Some(Command::Panic) => {
                note::publish(&event.id, None);
                panic!("asked to");
            }
            Some(Command::Endless) => loop {
                std::hint::black_box(());
            },
            Some(Command::Send(path)) => {
                println!("sending to {path}");
                let request =
                    Request { method: "GET".into(), path, headers: Vec::new(), body: Vec::new() };
                service::send(&event.id, &request);
            }
            None => {}
        }
    }
}
