//! The illegal states that `identity` rejects at compile time: each program under `tests/ui` fails
//! to compile, and the compiler's message is recorded next to it in a `.stderr` file.

#[test]
fn illegal_states_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
