//! Orders new stock when an item is nearly sold out.

wit_bindgen::generate!({ world: "test:shop/supply", generate_all });

use exports::test::shop::on_sale::{Guest, Meta, Sale};
use test::shop::stock::{self, Stock};

struct Supply;

export!(Supply);

impl Guest for Supply {
    async fn handle(_: Meta, value: Option<Sale>) {
        let Some(Sale { item, .. }) = value else { return };
        let quantity = stock::read(item.clone()).await.map_or(0, |stock| stock.quantity);
        if quantity < 3 {
            stock::publish(&item, Some(Stock { quantity: quantity + 5 }));
        }
    }
}
