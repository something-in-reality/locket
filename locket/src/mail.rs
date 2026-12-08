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

impl crate::Request for Message {
    const PACKAGE: &'static str = "locket:mail@1";
    type Response = ();
}
