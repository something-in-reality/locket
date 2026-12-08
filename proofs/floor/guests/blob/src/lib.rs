//! Blobs added and read through the kernel's `locket:blob/store`, a chunk at a time: the guest
//! never holds a blob whole.

use futures::join;
use wit_bindgen::StreamResult;

use locket::blob::store;
use wire::{CHUNK, pattern};

wit_bindgen::generate!({ path: "wit", world: "floor:blob/guest", generate_all });

struct Blobs;

export!(Blobs);

impl Guest for Blobs {
    async fn roundtrip(size: u32) -> Result<(Blob, Vec<u8>, u64), Refusal> {
        let (mut writer, data) = wit_stream::new();
        let size = u64::from(size);
        let write = async move {
            let mut sent = 0;
            while sent < size {
                let length = CHUNK.min((size - sent) as usize);
                if !writer.write_all(pattern(sent, length)).await.is_empty() {
                    break;
                }
                sent += length as u64;
            }
        };
        let (added, ()) = join!(store::add(data, "application/octet-stream".to_owned()), write);
        let added = added?;
        let mut reader = store::read(added.clone()).await?;
        let mut hasher = blake3::Hasher::new();
        let mut length = 0;
        loop {
            let (result, chunk) = reader.read(Vec::with_capacity(CHUNK)).await;
            hasher.update(&chunk);
            length += chunk.len() as u64;
            if let StreamResult::Dropped = result {
                break;
            }
        }
        Ok((added, hasher.finalize().as_bytes().to_vec(), length))
    }
}
