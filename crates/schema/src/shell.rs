//! The remote shell.
//!
//! The component [`SHELL`] of locket's release runs on every host and handles [`Open`], which the
//! operator sends.

include!(concat!(env!("OUT_DIR"), "/shell/shell.rs"));

/// The component that opens a session of the remote shell on a host, which the command reaches by
/// its name.
pub const SHELL: &str = "shell";

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn schemas() {
        expect![[r#"
            Open ae7e02864c3264af
        "#]]
        .assert_eq(&schemas!(Open));
    }
}
