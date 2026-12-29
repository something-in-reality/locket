//! Runs a program on a host for each order.

wit_bindgen::generate!({ world: "test:shop/operator", generate_all });

use exports::{
    locket::events::on_output::{self, Output},
    test::shop::on_order::{self, Order},
};
use locket::{events::command::Command, log::types::Meta};
use test::shop::receipt::{self, Receipt};

struct Operator;

export!(Operator);

impl on_order::Guest for Operator {
    async fn handle(event: Meta, value: Option<Order>) {
        let Some(Order { item, .. }) = value else { return machine::withdraw(&event.id) };
        let command =
            Command { program: "pack".into(), arguments: vec![item], input: b"paper".into() };
        machine::run(&event.id, &command);
    }
}

impl on_output::Guest for Operator {
    async fn handle(event: Meta, value: Option<Output>) {
        let Some(Output { status: Some(status), stdout, .. }) = value else { return };
        assert_eq!(stdout, b"paper");
        receipt::publish(&event.id, Some(Receipt { status: status.try_into().unwrap() }));
    }
}
