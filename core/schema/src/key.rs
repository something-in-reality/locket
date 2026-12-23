//! What a user asks of a kernel's keys: that it seals a file of the locket's directory ([`Seal`],
//! [`Reseal`]), or opens one ([`Open`]).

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
            Reseal 2c022a80ae0f418e
            Open cca975cf5142f513
        "#]]
        .assert_eq(&schemas!(Seal, Reseal, Open));
    }
}
