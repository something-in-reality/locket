//! The remote shell.
//!
//! A component of locket's release runs on every host and handles [`Open`], which the operator
//! sends to the component that the host's declaration lists as exporting its interface.

include!(concat!(env!("OUT_DIR"), "/shell/shell.rs"));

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
