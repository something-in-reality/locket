//! Sells what is in stock, and has each sale paid.

wit_bindgen::generate!({ world: "test:shop/sales", generate_all });

use exports::{locket::events::on_answer, test::shop::on_order};
use futures::join;
use locket::{
    events::request::Request,
    log::{blob, types::Meta},
};
use test::shop::{receipt, sale, stock};

struct Sales;

export!(Sales);

impl on_order::Guest for Sales {
    async fn handle(event: Meta, value: Option<on_order::Order>) {
        let Some(on_order::Order { item, quantity }) = value else { return };
        let stock = stock::read(&item).map_or(0, |stock| stock.quantity);
        if let Some(quantity_left) = stock.checked_sub(quantity) {
            stock::publish(&item, Some(stock::Stock { quantity: quantity_left }));
            let (mut writer, contents) = wit_stream::new();
            let write = async move { writer.write_all(quantity.to_string().into()).await };
            let (body, _) = join!(blob::store(contents), write);
            let request = Request {
                method: "POST".into(),
                path: format!("/payments/{}", event.id),
                headers: vec![("authorization".into(), "none".into())],
                body,
            };
            payments::send(&event.id, &request);
            sale::publish(&event.id, Some(&sale::Sale { item, quantity }));
        }
    }
}

impl on_answer::Guest for Sales {
    async fn handle(event: Meta, value: Option<on_answer::Answer>) {
        if let Some(answer) = value {
            let body = blob::load(&answer.body, 0).collect().await;
            assert_eq!(body.len() as u64, answer.body.size);
            let sale = event.id.rsplit('/').next().unwrap_or_default();
            receipt::publish(sale, Some(receipt::Receipt { status: answer.status }));
        }
    }
}
