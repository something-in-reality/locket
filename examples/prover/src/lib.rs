//! `prover`: proves a workload.
//!
//! A request names a workload and the number of steps in its hash chain. The prover checks the
//! request ([`check`]), writes the chain's transcript ([`verify::transcript`]) as the object
//! [`object`] in `verify:transcripts@1`, then publishes the proof ([`proof`]) on
//! `verify:proofs@1`. Proving a workload again replaces the earlier proof, and its object
//! replaces the earlier transcript.

use bindings::exports::verify::prover::prover::{Guest, Proved};
use locket::component::types::Error as Failed;
use locket::schema::{Error, Result};
use locket::{Container, Topic};
use verify::{Proof, TRANSCRIPTS};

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

/// Returns the name of `workload`'s transcript in `verify:transcripts@1`: the workload's name
/// with the extension `.bin`.
pub fn object(workload: &str) -> String {
    format!("{workload}.bin")
}

/// Returns the proof of `steps` steps of `workload`.
pub fn proof(workload: String, steps: u32) -> Proof {
    Proof {
        transcript: object(&workload),
        workload,
        steps,
    }
}

/// The component, which exports `verify:prover/prover`.
struct Prover;

impl Guest for Prover {
    async fn prove(workload: String, steps: u32) -> std::result::Result<Proved, Failed> {
        Ok(prove(workload, steps).await?)
    }
}

/// Proves `workload` in `steps` steps by writing its transcript and then publishing its proof.
async fn prove(workload: String, steps: u32) -> Result<Proved> {
    check(&workload, steps)?;
    let proof = proof(workload, steps);
    let transcript = verify::transcript(&proof.workload, proof.steps);
    Container::open(&TRANSCRIPTS)
        .await?
        .write(&proof.transcript, transcript)
        .await?;
    Topic::<Proof>::new().set(&proof).await?;
    Ok(Proved {
        transcript: proof.transcript,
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
            "locket:log/log@1.0.0": ::locket::log::log,
            "wasi:clocks/types@0.3.2": ::wasip3::clocks::types,
            "wasi:clocks/system-clock@0.3.2": ::wasip3::clocks::system_clock,
            "locket:blobstore/types@0.2.0": ::locket::blobstore::types,
            "locket:blobstore/container@0.2.0": ::locket::blobstore::container,
            "locket:blobstore/blobstore@0.2.0": ::locket::blobstore::blobstore,
        },
    });

    export!(Prover with_types_in self);
}
