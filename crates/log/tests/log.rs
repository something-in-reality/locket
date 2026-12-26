//! The guarantees of the trait [`locket_core::Log`].

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use locket_core::{Author, contract};
use locket_log::{Store, storage};

async fn open(url: &str) -> Store {
    Store::open(storage(url, None).unwrap()).await.unwrap()
}

#[tokio::test]
async fn memory() {
    contract::test(async || open("memory:///").await.ordered(Author::Locket)).await;
    contract::test(async || open("memory:///").await.durable(Author::Locket)).await;
}

#[tokio::test]
async fn directory() {
    let parent = tempfile::tempdir().unwrap();
    contract::test(async || {
        let directory = tempfile::tempdir_in(&parent).unwrap().keep();
        open(&format!("file://{}", directory.display())).await.durable(Author::Locket)
    })
    .await;
}
