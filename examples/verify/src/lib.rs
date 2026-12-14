//! The verification tool's contract: the WIT package `verify:prover@2.0.0` under `wit/`, and the
//! proofs on `verify:proofs@2`, each with its transcript as its body.
//!
//! A workload is proved by its hash chain: BLAKE3 applied `steps` times, starting from the hash
//! of the workload's name. The proof is the chain's transcript, which contains the state after
//! every [`INTERVAL`]th step and after the last step ([`transcript`]). A verifier can check each
//! segment from the state before it, in any order ([`verify`]).
//!
//! `wit/` also contains the packages used by the tool's worlds, as links to the contract's
//! packages, so a component's `deps` is `wit/`.

use locket::schema::database::Hash;
use locket::schema::{Event, Schema, TopicName};
use serde::{Deserialize, Serialize};

/// A workload's proof, published by `prover` with its transcript ([`transcript`]) as its body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Proof {
    /// The workload's name.
    pub workload: String,
    /// The number of steps in its hash chain.
    pub steps: u32,
}

impl Event for Proof {
    const TOPIC: TopicName = TopicName::from_static("verify:proofs@2");
    type Key = String;

    fn key(&self) -> String {
        self.workload.clone()
    }
}

/// The number of steps between two states in a transcript.
pub const INTERVAL: u32 = 64;

/// Returns the transcript of `steps` steps of `workload`'s hash chain: the chain's state after
/// every [`INTERVAL`]th step and after the last step, 32 bytes each.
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

/// Returns whether `transcript` is the transcript of `steps` steps of `workload`'s hash chain,
/// that is, whether each of its states follows from the previous one.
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
