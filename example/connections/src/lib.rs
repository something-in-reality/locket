//! Counts how often each host has connected.

wit_bindgen::generate!({ generate_all });

use example::hosts::count::{self, Count};
use exports::locket::events::on_connected::{Connected, Guest, Meta};

struct App;

export!(App);

impl Guest for App {
    async fn handle(event: Meta, value: Option<Connected>) {
        // The value is `None` when the host has been absent for a while.
        if value.is_some() {
            let Count { count } = count::read(&event.id).unwrap_or(Count { count: 0 });
            count::publish(&event.id, Some(Count { count: count + 1 }));
        }
    }
}
