//! `locket:mail@1`: sends a message. `resend` handles it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

/// A message to send. Gets `()` once the account has accepted it.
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

impl crate::Package for Message {
    const NAME: &'static str = "locket:mail@1";
}

impl crate::Request for Message {
    type Response = ();
    type Package = Self;
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Message d0913481b5f7123e
        "#]].assert_eq(&schemas!(Message));
    }
}
