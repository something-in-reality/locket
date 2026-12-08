//! `prover`: proves a workload.
//!
//! A request names a workload, the steps of its hash chain, and the principal that asked. The
//! prover checks it ([`check`]), writes the chain's transcript ([`verify::transcript`]) as the
//! object [`object`] of `verify:transcripts@1`, then publishes the proof ([`proof`]) on
//! `verify:proofs@1`. A proof proved again replaces the first, and its object the first
//! transcript.

use bindings::exports::verify::prover::prover::{Guest, Proved};
use locket::guest::component::types::Error as Failed;
use locket::guest::{Container, Topic};
use locket::{Error, Result};
use verify::{Proof, TRANSCRIPTS};

/// The most steps a request may ask for.
pub const STEPS: u32 = 1 << 20;

/// The longest workload name, in bytes.
pub const NAME: usize = 256;

/// Checks that a request names a workload and a number of steps the prover takes.
///
/// # Errors
///
/// Returns [`Error::Reject`] for an empty or long workload name, and for no steps or more than
/// [`STEPS`].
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

/// Returns the name of `workload`'s transcript in `verify:transcripts@1`: the workload's name,
/// as bytes.
pub fn object(workload: &str) -> String {
    format!("{workload}.bin")
}

/// Returns the proof of `steps` steps of `workload`, asked for by `requester`.
pub fn proof(workload: String, steps: u32, requester: String) -> Proof {
    Proof {
        transcript: object(&workload),
        workload,
        steps,
        requester,
    }
}

/// The component: it exports `verify:prover/prover`.
struct Prover;

impl Guest for Prover {
    async fn prove(
        workload: String,
        steps: u32,
        requester: String,
    ) -> std::result::Result<Proved, Failed> {
        Ok(prove(workload, steps, requester).await?)
    }
}

/// Proves `workload` in `steps` steps for `requester`: writes its transcript, then publishes its
/// proof.
async fn prove(workload: String, steps: u32, requester: String) -> Result<Proved> {
    check(&workload, steps)?;
    let proof = proof(workload, steps, requester);
    let transcript = verify::transcript(&proof.workload, proof.steps);
    Container::open(&TRANSCRIPTS)
        .await?
        .write(&proof.transcript, transcript)
        .await?;
    Topic::<Proof>::open().await?.set(&proof).await?;
    Ok(Proved {
        transcript: proof.transcript,
    })
}

/// wit-bindgen's bindings of the world in `world.wit`, and the export of [`Prover`].
mod bindings {
    #![allow(unsafe_code)]

    use super::Prover;

    wit_bindgen::generate!({
        path: ".",
        world: "verify:prover-component/prover",
        with: {
            "locket:component/types@1.0.0": ::locket::guest::component::types,
            "locket:keyvalue/store@0.1.0": ::locket::guest::keyvalue::store,
            "locket:blobstore/types@0.1.0": ::locket::guest::blobstore::types,
            "locket:blobstore/container@0.1.0": ::locket::guest::blobstore::container,
            "locket:blobstore/blobstore@0.1.0": ::locket::guest::blobstore::blobstore,
        },
    });

    export!(Prover with_types_in self);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_a_workload_of_one_to_the_most_steps() {
        assert_eq!(check("w", 1), Ok(()));
        assert_eq!(check("w", STEPS), Ok(()));
        assert!(matches!(check("", 1), Err(Error::Reject(_))));
        assert!(matches!(
            check(&"w".repeat(NAME + 1), 1),
            Err(Error::Reject(_))
        ));
        assert!(matches!(check("w", 0), Err(Error::Reject(_))));
        assert!(matches!(check("w", STEPS + 1), Err(Error::Reject(_))));
    }

    #[test]
    fn a_proof_names_its_workload_s_object_and_its_requester() {
        let proof = proof("sha-chain".into(), 3, "person:alice@example.org".into());
        let expected = Proof {
            workload: "sha-chain".into(),
            steps: 3,
            transcript: "sha-chain.bin".into(),
            requester: "person:alice@example.org".into(),
        };
        assert_eq!(proof, expected);
    }
}
