//! Computes a sum in parts, each of which is a call.

wit_bindgen::generate!({ world: "test:shop/worker", generate_all });

use exports::test::shop::on_job::{Guest, Job, Meta};
use test::shop::job;

struct Worker;

export!(Worker);

impl Guest for Worker {
    fn handle(event: Meta, value: Option<Job>) {
        if let Some(Job { parts: parts @ 1.., sum }) = value {
            let sum = sum + u64::from(parts);
            job::publish(&event.id, Some(Job { parts: parts - 1, sum }));
        }
    }
}
