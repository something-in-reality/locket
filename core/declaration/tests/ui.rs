//! The illegal states `declaration` refuses at compile time: each program under `tests/ui` fails
//! to compile, with the compiler's message recorded beside it in a `.stderr` file.

#[test]
fn illegal_states_do_not_compile() {
    trybuild::TestCases::new().compile_fail("tests/ui/*.rs");
}
