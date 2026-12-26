//! The guarantees of the log.

use locket_core::{Author, contract};
use locket_log::{Store, storage};

#[tokio::test]
async fn both_logs_have_the_guarantees_of_the_trait() {
    contract::test(async || {
        Store::open(storage("memory:///", None).unwrap()).await.unwrap().ordered(Author::Locket)
    })
    .await;
    contract::test(async || {
        Store::open(storage("memory:///", None).unwrap()).await.unwrap().durable(Author::Locket)
    })
    .await;
}
