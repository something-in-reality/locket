//! `echo`: answers each request of `acme:echo@1` with what it asks for.
//!
//! It answers [`Say`] with the text and the principal the kernel named, [`Setting`] with the
//! setting of that name, and [`Wait`] once the wait has passed. It adds [`content`] to its host's
//! store of blobs as it makes it ([`Add`]), and reads a blob as it streams ([`Read`]), so neither
//! holds more of the content than a chunk. On [`Trap`] its instance traps.

use locket::blob::{self, StreamResult};
use locket::{Blob, Hash, Package, Principal, Request, Result, Schema, config, respond};
use serde::{Deserialize, Serialize};

locket::component! {
    "acme:echo/handler" => handle,
}

/// The most bytes of content written or read at once.
pub const CHUNK: u64 = 64 << 10;

/// The media type of what [`Add`] adds.
pub const MEDIA_TYPE: &str = "application/octet-stream";

/// The operations of `acme:echo@1`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema, derive_more::From)]
pub enum Echo {
    /// Answers a text.
    Say(Say),
    /// Answers a setting.
    Setting(Setting),
    /// Answers after a wait.
    Wait(Wait),
    /// Adds content to the store.
    Add(Add),
    /// Reads a blob from the store.
    Read(Read),
    /// Traps the instance.
    Trap(Trap),
}

impl Package for Echo {
    const NAME: &'static str = "acme:echo@1";
}

/// Answers the text, and who sent it. Gets [`Said`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Say(pub String);

impl Request for Say {
    type Response = Said;
    type Package = Echo;
}

/// A text, and the principal the kernel named for its request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Said {
    /// The text.
    pub text: String,
    /// Who sent it.
    pub principal: Principal,
}

/// Answers the component's setting of this name; `None` where it has none.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Setting(pub String);

impl Request for Setting {
    type Response = Option<String>;
    type Package = Echo;
}

/// Answers once this many nanoseconds have passed. Gets `()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Wait(pub u64);

impl Request for Wait {
    type Response = ();
    type Package = Echo;
}

/// Adds this many bytes of [`content`] to the host's store, written a chunk at a time. Gets the
/// blob.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Add(pub u64);

impl Request for Add {
    type Response = Blob;
    type Package = Echo;
}

/// Reads the blob of this hash a chunk at a time. Gets the [`Digest`] of what it read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Read(pub Hash);

impl Request for Read {
    type Response = Digest;
    type Package = Echo;
}

/// The size and hash of content read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Digest {
    /// Its length in bytes.
    pub size: u64,
    /// Its BLAKE3 hash.
    pub hash: Hash,
}

/// Traps the instance, which answers no request it holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Schema)]
pub struct Trap;

impl Request for Trap {
    type Response = ();
    type Package = Echo;
}

/// Answers `request` from `principal`.
async fn handle(principal: Principal, request: Echo) -> Result<Vec<u8>> {
    match request {
        Echo::Say(say) => Ok(respond::<Say>(&said(principal, say))),
        Echo::Setting(Setting(name)) => Ok(respond::<Setting>(&config::get(&name)?)),
        Echo::Wait(Wait(nanoseconds)) => {
            wasip3::clocks::monotonic_clock::wait_for(nanoseconds).await;
            Ok(respond::<Wait>(&()))
        }
        Echo::Add(add) => Ok(respond::<Add>(&self::add(add).await?)),
        Echo::Read(read) => Ok(respond::<Read>(&self::read(read).await?)),
        Echo::Trap(Trap) => std::process::abort(),
    }
}

/// Returns the answer to `say` from `principal`.
pub fn said(principal: Principal, Say(text): Say) -> Said {
    Said { text, principal }
}

/// Returns `size` bytes of the content [`Add`] adds, from the byte at `offset`: each byte is its
/// offset modulo 251.
pub fn content(offset: u64, size: u64) -> Vec<u8> {
    (offset..offset + size).map(|at| (at % 251) as u8).collect()
}

/// Adds the content `add` asks for to the store, writing it a chunk at a time as the store reads.
async fn add(Add(size): Add) -> Result<Blob> {
    let (mut writer, reader) = blob::stream();
    let write = async move {
        let mut offset = 0;
        while offset < size {
            let chunk = (size - offset).min(CHUNK);
            if !writer.write_all(content(offset, chunk)).await.is_empty() {
                return;
            }
            offset += chunk;
        }
    };
    let (added, ()) = futures::join!(blob::add(MEDIA_TYPE, reader), write);
    added
}

/// Reads the blob `read` names a chunk at a time, and returns the digest of what it read.
async fn read(Read(hash): Read) -> Result<Digest> {
    let mut reader = blob::read(&hash).await?;
    let mut hasher = blake3::Hasher::new();
    let mut size = 0;
    let mut buffer = Vec::with_capacity(CHUNK as usize);
    loop {
        let (result, mut read) = reader.read(buffer).await;
        hasher.update(&read);
        size += read.len() as u64;
        read.clear();
        buffer = read;
        match result {
            StreamResult::Complete(_) => {}
            StreamResult::Dropped | StreamResult::Cancelled => break,
        }
    }
    Ok(Digest {
        size,
        hash: Hash(*hasher.finalize().as_bytes()),
    })
}

#[cfg(test)]
mod tests {
    use expect_test::expect;

    use super::*;

    #[test]
    fn says_the_text_and_its_sender() {
        let principal = Principal::Person("alice@example.org".into());
        assert_eq!(
            said(principal.clone(), Say("hi".into())),
            Said {
                text: "hi".into(),
                principal,
            }
        );
    }

    #[test]
    fn content_is_the_same_however_it_is_chunked() {
        let whole = content(0, 1000);
        assert_eq!(whole[250..253], [250, 0, 1]);
        assert_eq!([content(0, 300), content(300, 700)].concat(), whole);
    }

    #[test]
    fn schemas() {
        let hex =
            |hash: [u8; 8]| -> String { hash.iter().map(|byte| format!("{byte:02x}")).collect() };
        let schemas = [
            ("Echo", hex(locket::schema_hash::<Echo>())),
            ("Said", hex(locket::schema_hash::<Said>())),
            ("Digest", hex(locket::schema_hash::<Digest>())),
        ]
        .map(|(name, hash)| format!("{name} {hash}\n"))
        .concat();
        expect![[r#"
            Echo e44f31aa30db8010
            Said 0454573d518de523
            Digest 64f242e4ebc4da02
        "#]].assert_eq(&schemas);
    }
}
