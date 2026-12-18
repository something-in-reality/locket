//! Exports `run`, implementing each function by calling the imported `verify:prover/prover`.

use bindings::exports::link::site::run::{Guest, Tally};
use bindings::locket::kernel::types::Error;
use bindings::verify::prover::prover::{self, Proof, Workload};
use bindings::{wit_future, wit_stream};
use wit_bindgen::StreamResult;

/// The world's bindings and the exports of [`Site`].
#[expect(
    unsafe_code,
    reason = "wit-bindgen generates the canonical ABI's unsafe glue"
)]
mod bindings {
    use super::Site;

    wit_bindgen::generate!({ path: ["../../../crates/locket/wit", "../wit", "wit"], world: "link:site/site", generate_all });

    export!(Site);
}

/// The maximum number of bytes in one write or read.
const CHUNK: usize = 64 * 1024;

/// The site, which [`bindings`] exports.
struct Site;

impl Guest for Site {
    async fn prove(workload: Workload, size: u64) -> Result<Tally, Error> {
        let rejected = workload.tags.iter().any(|tag| tag == "reject-input");
        let (mut writer, input) = wit_stream::new();
        let (end, input_ended) = wit_future::new(dropped);
        let write = async move {
            let mut sent = 0;
            while sent < size {
                let length = usize::try_from(size - sent).map_or(CHUNK, |rest| rest.min(CHUNK));
                let rest = writer.write_all(pattern(sent, length)).await;
                sent += (length - rest.len()) as u64;
                if !rest.is_empty() {
                    break;
                }
            }
            drop(writer);
            let input_end = match rejected {
                true => Err(Error::Reject("the site rejects its input".into())),
                false => Ok(()),
            };
            drop(end.write(input_end).await);
            sent
        };
        let read = async move {
            let (proof, (mut transcript, ended)) =
                prover::prove(workload, (input, input_ended)).await?;
            let (mut received, mut intact) = (0u64, true);
            loop {
                let (result, chunk) = transcript.read(Vec::with_capacity(CHUNK)).await;
                intact &= chunk
                    .iter()
                    .zip(received..)
                    .all(|(byte, at)| *byte == byte_at(at).wrapping_add(1));
                received += chunk.len() as u64;
                if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                    break;
                }
            }
            drop(transcript);
            Ok::<_, Error>((proof, received, intact, ended.await))
        };
        let (read, sent) = futures::join!(read, write);
        let (proof, received, intact, ended) = read?;
        Ok(Tally {
            proof,
            sent,
            received,
            intact,
            ended,
        })
    }

    async fn check(proof: Proof) -> Result<bool, Error> {
        prover::check(proof).await
    }

    async fn count(mut input: wit_bindgen::StreamReader<u8>) -> Result<u64, Error> {
        let mut read = 0;
        loop {
            let (result, chunk) = input.read(Vec::with_capacity(CHUNK)).await;
            read += chunk.len() as u64;
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                return Ok(read);
            }
        }
    }
}

/// Returns the end result of a stream whose future was dropped without being written.
fn dropped() -> Result<(), Error> {
    Err(Error::Retry("the stream's end was dropped".into()))
}

/// Returns the byte of the pattern at `offset`.
fn byte_at(offset: u64) -> u8 {
    (offset % 251) as u8
}

/// Returns the `length` bytes of the pattern from `offset`.
fn pattern(offset: u64, length: usize) -> Vec<u8> {
    (offset..offset + length as u64).map(byte_at).collect()
}
