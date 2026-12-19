//! Exports `wasi:cli/run`, which returns at once. Its world imports `verify:prover/prover`, so a
//! test sends requests to the prover as an app whose route reaches it.

wasip3::cli::command::export!(Verifier);

struct Verifier;

impl wasip3::exports::cli::run::Guest for Verifier {
    async fn run() -> Result<(), ()> {
        Ok(())
    }
}
