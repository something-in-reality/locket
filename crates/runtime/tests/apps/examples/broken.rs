//! An app `switch` that panics.

wit_bindgen::generate!({ world: "test:shop/broken", generate_all });

use exports::locket::events::on_machine::{Guest, Machine, Meta};

struct Broken;

export!(Broken);

impl Guest for Broken {
    async fn handle(event: Meta, _: Option<Machine>) {
        panic!("the machine of `{}`", event.id);
    }
}
