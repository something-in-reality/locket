//! `prover`: proves a workload.
//!
//! A request names a workload and the number of steps in its hash chain. The prover checks the
//! request ([`check`]), then publishes the proof ([`proof`]) on `verify:proofs@2`, with the chain's
//! transcript ([`verify::transcript`]) as its body. Proving a workload again replaces the earlier
//! proof and its transcript.

use bindings::exports::verify::prover::prover::{Guest, Proved};
use locket::component::types::Error as Failed;
use locket::schema::database::Hash;
use locket::schema::{Error, Result};
use locket::{Contents, Topic};
use verify::Proof;

/// The maximum number of steps a request may ask for.
pub const STEPS: u32 = 1 << 20;

/// The maximum length of a workload name, in bytes.
pub const NAME: usize = 256;

/// Checks that a request names a workload and a number of steps that the prover accepts.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the workload name is empty or longer than [`NAME`], or the
/// number of steps is 0 or more than [`STEPS`].
pub fn check(workload: &str, steps: u32) -> Result<()> {
    if workload.is_empty() || workload.len() > NAME {
        return Err(Error::Reject(format!(
            "a workload's name is 1 to {NAME} bytes"
        )));
    }
    if !(1..=STEPS).contains(&steps) {
        return Err(Error::Reject(format!(
            "a workload takes 1 to {STEPS} steps"
        )));
    }
    Ok(())
}

/// Returns the proof of `steps` steps of `workload`.
pub fn proof(workload: String, steps: u32) -> Proof {
    Proof { workload, steps }
}

/// The component, which exports `verify:prover/prover`.
struct Prover;

impl Guest for Prover {
    async fn prove(workload: String, steps: u32) -> std::result::Result<Proved, Failed> {
        Ok(prove(workload, steps).await?)
    }
}

/// Proves `workload` in `steps` steps by publishing its proof with its transcript as its body.
async fn prove(workload: String, steps: u32) -> Result<Proved> {
    check(&workload, steps)?;
    let proof = proof(workload, steps);
    let transcript = verify::transcript(&proof.workload, proof.steps);
    let hash = Hash::of(&transcript);
    Topic::<Proof>::new()
        .set_with(&proof, Contents::bytes(transcript))
        .await?;
    Ok(Proved {
        transcript: hash.to_string(),
    })
}

/// The wit-bindgen bindings for the world in `world.wit`, and the export of [`Prover`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Prover;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:prover-component/prover",
        with: {
            "locket:component/types@1.0.0": ::locket::component::types,
            "locket:database/database@1.0.0": ::locket::database::database,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
        },
    });

    export!(Prover with_types_in self);
}
