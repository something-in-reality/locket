//! The remote shell.
//!
//! The native component [`native::SSH`](crate::native::SSH) runs on every host and handles
//! [`Session`]; the `locket` command sends it.

use postcard_schema::Schema;
use serde::{Deserialize, Serialize};

use crate::native::Request;

/// Opens a shell session on the handler's host: one OpenSSH `sshd -i`, whose standard input is
/// the request's stream and whose standard output is the response's. Gets `()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Session;

impl Request for Session {
    const INTERFACE: &'static str = "locket:ssh/ssh@1.0.0";
    const FUNCTION: &'static str = "open";
    type Response = ();
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Session ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(Session));
    }
}
