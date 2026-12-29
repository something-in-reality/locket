//! Publishes `due/<id>` when the time of `timer/<id>` has come, and removes the timer.
//!
//! A call waits for the earliest timer. It has read all of them, so it begins again when one of them
//! changes.

wit_bindgen::generate!({ generate_all });

use example::clock::{
    due::{self, Due},
    timer,
};
use exports::example::clock::on_timer::{Guest, Meta, Timer};
use wasip3::clocks::monotonic_clock::wait_until;

struct Clock;

export!(Clock);

impl Guest for Clock {
    async fn handle(_: Meta, _: Option<Timer>) {
        if let Some((id, timer)) = timer::list("").into_iter().min_by_key(|(_, timer)| timer.time) {
            // The clock counts the nanoseconds since 1970.
            wait_until(timer.time.saturating_mul(1_000_000)).await;
            due::publish(&id, Some(Due { time: timer.time }));
            timer::publish(&id, None);
        }
    }
}
