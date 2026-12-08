//! `locket:mail@1`: the messages to send. `authentication` publishes them, and `resend` consumes
//! them and sends each.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::{Event, Topic};

/// A message to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Message {
    /// The sender's address.
    pub from: String,
    /// Each recipient's address.
    pub to: Vec<String>,
    /// The subject.
    pub subject: String,
    /// The body as plain text.
    pub text: String,
    /// The body as HTML, where it has one.
    pub html: Option<String>,
}

impl Event for Message {
    const TOPIC: Topic = Topic::from_static("locket:mail@1");
    type Key = ();

    fn key(&self) {}
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Message d0913481b5f7123e
        "#]]
        .assert_eq(&schemas!(Message));
    }
}
