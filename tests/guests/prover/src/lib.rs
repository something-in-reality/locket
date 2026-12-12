//! Exports `verify:prover/prover`. A proof's digest is its workload's bytes; its transcript
//! echoes the input as it arrives, each byte plus one, and ends as the input ended. A workload
//! tagged `stall` reads its input to the end before it answers, with an empty transcript; one
//! tagged `reject` drops its input and ends its transcript with `err(reject(..))`. `check` traps
//! on an empty digest.

use exports::verify::prover::prover::{Error, Guest, Proof, Workload};
use wit_bindgen::{FutureReader, FutureWriter, StreamReader, StreamResult, StreamWriter};

wit_bindgen::generate!({ path: "wit", world: "link:prover/prover", generate_all });

/// The bytes one read asks for.
const CHUNK: usize = 64 * 1024;

/// A stream and the future of how it ended.
type Bytes = (StreamReader<u8>, FutureReader<Result<(), Error>>);

struct Prover;

export!(Prover);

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

/// Writes each byte of `input` plus one to `writer`, then ends `end` as `input_ended` resolves.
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

/// Returns the end of a stream whose future was dropped unwritten.
fn dropped() -> Result<(), Error> {
    Err(Error::Retry("the stream's end was dropped".into()))
}

/// Returns the bytes of `workload`'s name, then of each tag, then of its seed in little-endian
/// order where it has one.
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
