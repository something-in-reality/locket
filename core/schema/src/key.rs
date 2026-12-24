//! What a user asks of a kernel's keys: that it seals a file of the locket's directory, or opens
//! one.

include!(concat!(env!("OUT_DIR"), "/key/seal.rs"));

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // A changed schema is a changed version of `locket:key/seal`.
    #[test]
    fn schemas() {
        expect![[r#"
            Seal 1b356b8f7992ba40
            Open a2c54fce1475e240
        "#]]
        .assert_eq(&schemas!(Seal, Open));
    }
}
