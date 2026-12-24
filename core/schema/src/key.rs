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
            Seal 313047671c92795f
            Open cca975cf5142f513
        "#]]
        .assert_eq(&schemas!(Seal, Open));
    }
}
