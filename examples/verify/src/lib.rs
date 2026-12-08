//! The packages of a verification tool, and the proofs they carry.
//!
//! `verify:prover@1` asks for a workload to be proved ([`prover::Prove`]). `verify:proofs@1` is
//! the topic of the proofs that exist ([`proofs::Proof`]), one for each workload.
//!
//! A workload is proved by its hash chain: BLAKE3 applied `steps` times, from the hash of the
//! workload's name. The proof is the chain's transcript, its state after every [`INTERVAL`]th step
//! and after the last ([`transcript`]), so that a verifier checks each segment from the state
//! before it, in any order ([`verify`]).

use locket::Hash;

pub mod prover {
    //! `verify:prover@1`: proves a workload.

    use locket::{Blob, Package, Request, Schema};
    use serde::{Deserialize, Serialize};

    /// Asks for `workload` to be proved in `steps` steps. Gets [`Proved`].
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
    pub struct Prove {
        /// The workload's name.
        pub workload: String,
        /// The steps of its hash chain.
        pub steps: u32,
    }

    impl Package for Prove {
        const NAME: &'static str = "verify:prover@1";
    }

    impl Request for Prove {
        type Response = Proved;
        type Package = Self;
    }

    /// A workload proved.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
    pub struct Proved {
        /// The transcript, as a blob.
        pub transcript: Blob,
        /// The offset the proof was published at.
        pub offset: u64,
    }
}

pub mod proofs {
    //! `verify:proofs@1`: the proofs that exist, by workload.

    use locket::{Blob, Event, Principal, Schema};
    use serde::{Deserialize, Serialize};

    /// The media type of a transcript.
    pub const TRANSCRIPT: &str = "application/octet-stream";

    /// A proof of a workload. `prover` publishes it.
    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
    pub struct Proof {
        /// The workload's name.
        pub workload: String,
        /// The steps of its hash chain.
        pub steps: u32,
        /// Its transcript ([`transcript`](crate::transcript)), as [`TRANSCRIPT`].
        pub transcript: Blob,
        /// Who asked for it.
        pub requester: Principal,
    }

    impl Event for Proof {
        const TOPIC: &'static str = "verify:proofs@1";
        type Key = String;

        fn key(&self) -> String {
            self.workload.clone()
        }

        fn blobs(&self) -> Vec<Blob> {
            vec![self.transcript.clone()]
        }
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
    for checkpoint in transcript.chunks_exact(32) {
        let segment = left.min(INTERVAL);
        if chain(state, segment).0 != checkpoint {
            return false;
        }
        state.0.copy_from_slice(checkpoint);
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
    use locket::{Blob, Event as _, Principal};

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
    fn a_proof_is_keyed_by_its_workload_and_names_its_transcript() {
        let transcript = Blob {
            hash: Hash::of(b"t"),
            size: 1,
            media_type: proofs::TRANSCRIPT.into(),
        };
        let proof = proofs::Proof {
            workload: "w".into(),
            steps: 1,
            transcript: transcript.clone(),
            requester: Principal::Anonymous,
        };
        assert_eq!(proof.key(), "w");
        assert_eq!(proof.blobs(), [transcript]);
    }

    #[test]
    fn schemas() {
        let hex =
            |hash: [u8; 8]| -> String { hash.iter().map(|byte| format!("{byte:02x}")).collect() };
        let schemas = [
            ("Prove", hex(locket::schema_hash::<prover::Prove>())),
            ("Proved", hex(locket::schema_hash::<prover::Proved>())),
            ("Proof", hex(locket::schema_hash::<proofs::Proof>())),
        ]
        .map(|(name, hash)| format!("{name} {hash}\n"))
        .concat();
        expect![[r#"
            Prove cea3542305086149
            Proved 19dbc8b426c052ee
            Proof cf160e491444ba87
        "#]].assert_eq(&schemas);
    }
}
