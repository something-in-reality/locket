//! The verification tool's contract: the WIT package `verify:prover@1.0.0` under `wit/`, the
//! proofs on `verify:proofs@1`, and the transcripts in the container `verify:transcripts@1`.
//!
//! A workload is proved by its hash chain: BLAKE3 applied `steps` times, from the hash of the
//! workload's name. The proof is the chain's transcript, its state after every [`INTERVAL`]th step
//! and after the last ([`transcript`]), so that a verifier checks each segment from the state
//! before it, in any order ([`verify`]).
//!
//! `wit/` also holds the packages the tool's worlds use, as links to the contract's: a
//! component's `deps` is `wit/`.

use locket::{Event, Hash, Schema};
use serde::{Deserialize, Serialize};

/// The container of transcripts, each the object `<workload>.bin`.
pub const TRANSCRIPTS: &str = "verify:transcripts@1";

/// A workload's proof: `prover` publishes it once the transcript is written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Proof {
    /// The workload's name.
    pub workload: String,
    /// The steps of its hash chain.
    pub steps: u32,
    /// The transcript's object in [`TRANSCRIPTS`].
    pub transcript: String,
    /// The principal that asked for it, as the header `locket-principal` writes one.
    pub requester: String,
}

impl Event for Proof {
    const TOPIC: &'static str = "verify:proofs@1";
    type Key = String;

    fn key(&self) -> String {
        self.workload.clone()
    }
}

/// The steps between two states of a transcript.
pub const INTERVAL: u32 = 64;

/// Returns the transcript of `steps` steps of `workload`'s hash chain: the chain's state after
/// every [`INTERVAL`]th step and after the last, 32 bytes each.
///
/// # Examples
///
/// ```
/// let transcript = verify::transcript("sha-chain", 100);
/// assert_eq!(transcript.len(), 2 * 32);
/// assert!(verify::verify("sha-chain", 100, &transcript));
/// ```
pub fn transcript(workload: &str, steps: u32) -> Vec<u8> {
    let mut transcript = Vec::with_capacity(segments(steps) * 32);
    let mut state = Hash::of(workload.as_bytes());
    let mut left = steps;
    while left > 0 {
        let segment = left.min(INTERVAL);
        state = chain(state, segment);
        transcript.extend_from_slice(&state.0);
        left -= segment;
    }
    transcript
}

/// Returns whether `transcript` is the transcript of `steps` steps of `workload`'s hash chain:
/// each of its states follows from the one before it.
pub fn verify(workload: &str, steps: u32, transcript: &[u8]) -> bool {
    if transcript.len() != segments(steps) * 32 {
        return false;
    }
    let mut state = Hash::of(workload.as_bytes());
    let mut left = steps;
    for checkpoint in transcript.as_chunks::<32>().0 {
        let segment = left.min(INTERVAL);
        if chain(state, segment).0 != *checkpoint {
            return false;
        }
        state.0 = *checkpoint;
        left -= segment;
    }
    true
}

/// Returns the number of states in a transcript of `steps` steps.
fn segments(steps: u32) -> usize {
    steps.div_ceil(INTERVAL) as usize
}

/// Returns `state` after `steps` steps of the chain.
fn chain(mut state: Hash, steps: u32) -> Hash {
    for _ in 0..steps {
        state = Hash::of(&state.0);
    }
    state
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn a_transcript_holds_a_state_per_interval_and_the_last() {
        assert!(transcript("w", 0).is_empty());
        assert_eq!(transcript("w", 1).len(), 32);
        assert_eq!(transcript("w", INTERVAL).len(), 32);
        assert_eq!(transcript("w", INTERVAL + 1).len(), 64);
        let last = &transcript("w", 3)[..];
        assert_eq!(last, chain(Hash::of(b"w"), 3).0);
    }

    #[test]
    fn a_transcript_verifies_for_its_workload_and_steps_alone() {
        let proved = transcript("w", 200);
        assert!(verify("w", 200, &proved));
        assert!(!verify("v", 200, &proved));
        assert!(!verify("w", 199, &proved));
        assert!(!verify("w", 200, &proved[..96]));
        let mut altered = proved.clone();
        altered[40] ^= 1;
        assert!(!verify("w", 200, &altered));
    }

    #[test]
    fn a_proof_is_keyed_by_its_workload() {
        let proof = Proof {
            workload: "w".into(),
            steps: 1,
            transcript: "w.bin".into(),
            requester: "anonymous".into(),
        };
        assert_eq!(proof.key(), "w");
    }

    #[test]
    fn schemas() {
        let hash: String = locket::schema_hash::<Proof>()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        expect![[r#"
            Proof 0a4a05284d3a9c93
        "#]]
        .assert_eq(&format!("Proof {hash}\n"));
    }
}
