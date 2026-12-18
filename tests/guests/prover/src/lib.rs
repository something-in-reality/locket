//! Exports `verify:prover/prover`. A proof's digest is the bytes of its workload. Its transcript
//! echoes the input as it arrives, with one added to each byte, and ends the same way the input
//! ended. A workload tagged `stall` reads its input to the end before it returns, with an empty
//! transcript. A workload tagged `reject` drops its input and ends its transcript with
//! `err(reject(..))`. `check` traps on an empty digest.

use bindings::exports::verify::prover::prover::{Error, Guest, Proof, Workload};
use bindings::{wit_future, wit_stream};
use wit_bindgen::{FutureReader, FutureWriter, StreamReader, StreamResult, StreamWriter};

/// The world's bindings and the exports of [`Prover`].
#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI's unsafe glue"
)]
mod bindings {
    use super::Prover;

    wit_bindgen::generate!({ path: ["../../../crates/locket/wit", "../wit", "wit"], world: "link:prover/prover", generate_all });

    export!(Prover);
}

/// The number of bytes each read requests.
const CHUNK: usize = 64 * 1024;

/// A stream and the future that reports how it ended.
type Bytes = (StreamReader<u8>, FutureReader<Result<(), Error>>);

/// The prover, which [`bindings`] exports.
struct Prover;

impl Guest for Prover {
    async fn prove(workload: Workload, input: Bytes) -> Result<(Proof, Bytes), Error> {
        let digest = digest(&workload);
        let (mut input, input_ended) = input;
        let (writer, transcript) = wit_stream::new();
        let (end, ended) = wit_future::new(dropped);
        if workload.tags.iter().any(|tag| tag == "reject") {
            drop((input, input_ended, writer));
            let rejected = Err(Error::Reject("the workload is rejected".into()));
            wit_bindgen::spawn_local(async move { drop(end.write(rejected).await) });
            let took = u64::from(workload.steps);
            return Ok((Proof { digest, took }, (transcript, ended)));
        }
        if workload.tags.iter().any(|tag| tag == "stall") {
            let mut took = 0;
            loop {
                let (result, chunk) = input.read(Vec::with_capacity(CHUNK)).await;
                took += chunk.len() as u64;
                if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                    break;
                }
            }
            let input_end = input_ended.await;
            drop(writer);
            wit_bindgen::spawn_local(async move { drop(end.write(input_end).await) });
            return Ok((Proof { digest, took }, (transcript, ended)));
        }
        wit_bindgen::spawn_local(echo(input, input_ended, writer, end));
        let took = u64::from(workload.steps);
        Ok((Proof { digest, took }, (transcript, ended)))
    }

    async fn check(proof: Proof) -> Result<bool, Error> {
        assert!(!proof.digest.is_empty(), "a proof has a digest");
        Ok(proof.took > 0)
    }
}

/// Writes each byte of `input` plus one to `writer`, then writes the result `input_ended`
/// resolves to into `end`.
async fn echo(
    mut input: StreamReader<u8>,
    input_ended: FutureReader<Result<(), Error>>,
    mut writer: StreamWriter<u8>,
    end: FutureWriter<Result<(), Error>>,
) {
    loop {
        let (result, mut chunk) = input.read(Vec::with_capacity(CHUNK)).await;
        for byte in &mut chunk {
            *byte = byte.wrapping_add(1);
        }
        if !chunk.is_empty() && !writer.write_all(chunk).await.is_empty() {
            break;
        }
        if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
            break;
        }
    }
    drop(input);
    let input_end = input_ended.await;
    drop(writer);
    drop(end.write(input_end).await);
}

/// Returns the end result of a stream whose future was dropped without being written.
fn dropped() -> Result<(), Error> {
    Err(Error::Retry("the stream's end was dropped".into()))
}

/// Returns the bytes of `workload`'s name, followed by those of each tag, followed by its seed
/// in little-endian order if it has one.
fn digest(workload: &Workload) -> Vec<u8> {
    let mut digest = workload.name.as_bytes().to_vec();
    for tag in &workload.tags {
        digest.extend_from_slice(tag.as_bytes());
    }
    if let Some(seed) = workload.seed {
        digest.extend_from_slice(&seed.to_le_bytes());
    }
    digest
}
