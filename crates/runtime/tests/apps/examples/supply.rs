//! Orders new stock when an item is nearly sold out. This version fails when three are sold.

wit_bindgen::generate!({ world: "test:shop/supply", generate_all });

use exports::test::shop::on_sale::{Guest, Meta, Sale};
use test::shop::stock::{self, Stock};

struct Supply;

export!(Supply);

impl Guest for Supply {
    fn handle(_: Meta, value: Option<Sale>) {
        let Some(Sale { item, quantity }) = value else { return };
        assert!(quantity < 3, "{quantity} are too many");
        let quantity = stock::read(&item).map_or(0, |stock| stock.quantity);
        if quantity < 3 {
            stock::publish(&item, Some(Stock { quantity: quantity + 5 }));
        }
    }
}
