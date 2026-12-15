//! The remote shell.
//!
//! The native component [`native::SHELL`](crate::native::SHELL) runs on every host and handles
//! [`Open`], which the operator sends.

include!(concat!(env!("OUT_DIR"), "/shell.rs"));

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
