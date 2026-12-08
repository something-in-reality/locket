//! `prover`: proves a workload.
//!
//! A request names a workload and the steps of its hash chain. The prover computes the chain's
//! transcript ([`verify::transcript`]), adds it to its host's store of blobs, and publishes the
//! proof on `verify:proofs@1`, naming the transcript and the principal that asked. The store hosts
//! keep the transcript while the proof is its workload's newest.

use locket::{Blob, Client as _, Error, Principal, Result, blob, respond};
use verify::proofs::{Proof, TRANSCRIPT};
use verify::prover::{Prove, Proved};

locket::component! {
    "verify:prover/handler" => handle,
}

/// The most steps a request may ask for.
pub const STEPS: u32 = 1 << 20;

/// The longest workload name, in bytes.
pub const NAME: usize = 256;

/// Answers a request of `verify:prover@1` from `principal`.
async fn handle(principal: Principal, request: Prove) -> Result<Vec<u8>> {
    Ok(respond::<Prove>(&prove(principal, request).await?))
}

/// Proves the workload `request` names, for `principal`.
async fn prove(principal: Principal, request: Prove) -> Result<Proved> {
    check(&request)?;
    let transcript = verify::transcript(&request.workload, request.steps);
    let transcript = blob::add_bytes(TRANSCRIPT, transcript).await?;
    let proof = proof(request, transcript, principal);
    let offset = WORLD.publish(&proof).await?;
    Ok(Proved {
        transcript: proof.transcript,
        offset,
    })
}

/// Checks that `request` names a workload and a number of steps the prover takes.
///
/// # Errors
///
/// Returns [`Error::Reject`] for an empty or long workload name, and for no steps or more than
/// [`STEPS`].
pub fn check(request: &Prove) -> Result<()> {
    if request.workload.is_empty() || request.workload.len() > NAME {
        return Err(Error::Reject(format!(
            "a workload's name is 1 to {NAME} bytes"
        )));
    }
    if !(1..=STEPS).contains(&request.steps) {
        return Err(Error::Reject(format!(
            "a workload takes 1 to {STEPS} steps"
        )));
    }
    Ok(())
}

/// Returns the proof of `request`, whose transcript is `transcript`, asked for by `requester`.
pub fn proof(request: Prove, transcript: Blob, requester: Principal) -> Proof {
    Proof {
        workload: request.workload,
        steps: request.steps,
        transcript,
        requester,
    }
}

#[cfg(test)]
mod tests {
    use locket::Hash;

    use super::*;

    fn request(workload: &str, steps: u32) -> Prove {
        Prove {
            workload: workload.into(),
            steps,
        }
    }

    #[test]
    fn takes_a_named_workload_of_some_steps() {
        assert_eq!(check(&request("w", 1)), Ok(()));
        assert_eq!(check(&request("w", STEPS)), Ok(()));
        assert!(matches!(check(&request("", 1)), Err(Error::Reject(_))));
        assert!(matches!(
            check(&request(&"w".repeat(NAME + 1), 1)),
            Err(Error::Reject(_))
        ));
        assert!(matches!(check(&request("w", 0)), Err(Error::Reject(_))));
        assert!(matches!(
            check(&request("w", STEPS + 1)),
            Err(Error::Reject(_))
        ));
    }

    #[test]
    fn a_proof_names_its_workload_transcript_and_requester() {
        let transcript = Blob {
            hash: Hash::of(b"t"),
            size: 1,
            media_type: TRANSCRIPT.into(),
        };
        let requester = Principal::Person("alice@example.org".into());
        let proof = proof(request("w", 3), transcript.clone(), requester.clone());
        assert_eq!(
            proof,
            Proof {
                workload: "w".into(),
                steps: 3,
                transcript,
                requester,
            }
        );
    }
}
