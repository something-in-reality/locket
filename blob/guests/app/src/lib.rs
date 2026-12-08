//! Exports `app`, each function answered through the imported `locket:blobstore`.

use exports::blob::app::app::Guest;
use locket::blobstore::blobstore;
use locket::component::types::Error;
use wit_bindgen::StreamResult;

wit_bindgen::generate!({ path: "wit", world: "blob:app/guest", generate_all });

/// The bytes one write or read carries at most.
const CHUNK: usize = 64 * 1024;

struct App;

export!(App);

impl Guest for App {
    async fn write(container: String, name: String, size: u64, clean: bool) -> Result<(), Error> {
        let container = blobstore::get_container(container).await.map_err(Error::Reject)?;
        let (mut writer, stream) = wit_stream::new::<u8>();
        let (end, ended) = wit_future::new::<Result<(), String>>(dropped);
        let write = async move {
            let mut sent = 0;
            while sent < size {
                let length = (size - sent).min(CHUNK as u64);
                if !writer.write_all(pattern(sent, length)).await.is_empty() {
                    return;
                }
                sent += length;
            }
            drop(writer);
            let outcome = if clean {
                Ok(())
            } else {
                Err("the app fails its write".to_owned())
            };
            drop(end.write(outcome).await);
        };
        let (written, ()) = futures::join!(container.write_data(name, (stream, ended)), write);
        written.map_err(Error::Reject)
    }

    async fn read(container: String, name: String, start: u64, end: u64) -> Result<u64, Error> {
        let container = blobstore::get_container(container).await.map_err(Error::Reject)?;
        let (mut stream, ended) = container.get_data(name, start, end).await.map_err(Error::Reject)?;
        let mut offset = start;
        loop {
            let (result, chunk) = stream.read(Vec::with_capacity(CHUNK)).await;
            let differs = chunk.iter().zip(offset..).position(|(byte, at)| *byte != byte_at(at));
            if let Some(index) = differs {
                let at = offset + index as u64;
                return Err(Error::Reject(format!("byte {at} differs from the pattern")));
            }
            offset += chunk.len() as u64;
            if matches!(result, StreamResult::Dropped | StreamResult::Cancelled) {
                break;
            }
        }
        ended.await.map_err(Error::Reject)?;
        Ok(offset - start)
    }

    async fn exists(container: String, name: String) -> Result<bool, Error> {
        let container = blobstore::get_container(container).await.map_err(Error::Reject)?;
        container.has_object(name).await.map_err(Error::Reject)
    }

    async fn delete(container: String, name: String) -> Result<(), Error> {
        let container = blobstore::get_container(container).await.map_err(Error::Reject)?;
        container.delete_object(name).await.map_err(Error::Reject)
    }
}

/// Returns the end of a value whose future was dropped unwritten.
fn dropped() -> Result<(), String> {
    Err("the app dropped its future".to_owned())
}

/// Returns the byte of the pattern at `offset`.
fn byte_at(offset: u64) -> u8 {
    (offset ^ (offset >> 8) ^ (offset >> 16) ^ (offset >> 24)) as u8
}

/// Returns the `length` bytes of the pattern from `offset`.
fn pattern(offset: u64, length: u64) -> Vec<u8> {
    (offset..offset + length).map(byte_at).collect()
}
