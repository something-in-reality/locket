//! The next version of `supply`: it also counts what is ordered.

wit_bindgen::generate!({ world: "test:shop/buyer", generate_all });

use exports::test::shop::{on_order, on_sale};
use locket::log::types::Meta;
use test::shop::{
    stock::{self, Stock},
    tally::{self, Tally},
};

struct Buyer;

export!(Buyer);

impl on_order::Guest for Buyer {
    async fn handle(_: Meta, value: Option<on_order::Order>) {
        let Some(on_order::Order { item, .. }) = value else { return };
        let orders = tally::read(&item).map_or(0, |tally| tally.orders);
        tally::publish(&item, Some(Tally { orders: orders + 1 }));
    }
}

impl on_sale::Guest for Buyer {
    fn handle(_: Meta, value: Option<on_sale::Sale>) {
        let Some(on_sale::Sale { item, .. }) = value else { return };
        let quantity = stock::read(&item).map_or(0, |stock| stock.quantity);
        if quantity < 3 {
            stock::publish(&item, Some(Stock { quantity: quantity + 5 }));
        }
    }
}
