//! What a caller asks a kernel to open with its host's key.

include!(concat!(env!("OUT_DIR"), "/key/open.rs"));

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    // A changed schema is a changed version of `locket:key/open`.
    #[test]
    fn schemas() {
        expect![[r#"
            Secret f88b92d76b909af7
            Open a2c54fce1475e240
        "#]]
        .assert_eq(&schemas!(Secret, Open));
    }
}
