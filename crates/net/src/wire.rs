//! The protocol of the log.
//!
//! The first stream of a connection begins with a signature of [`proof`]. Every further stream is
//! one [`Call`] and its answer. A message is encoded with postcard, and preceded by its length as a
//! `u32` in network byte order.

use std::{future::ready, io, pin::pin};

use futures::{SinkExt, StreamExt, TryStreamExt, stream};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use locket_core::{Digest, Key, Position};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::AsyncRead;
use tokio_util::{
    bytes::Bytes,
    codec::{FramedRead, FramedWrite, LengthDelimitedCodec},
    io::{ReaderStream, StreamReader},
};

/// The ALPN protocol of the log.
pub(crate) const LOG: &[u8] = b"locket/log/1";
/// The ALPN protocol of a login, whose only stream continues with its bytes.
pub(crate) const LOGIN: &[u8] = b"locket/login/1";

/// The first message of a stream.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Call {
    /// Is answered with a `Page`. With a position, a `Page` with the events after it follows each.
    Read(Vec<Key>, Option<Position>),
    /// Is followed by any number of `Batch`, and answered with a `Result<Position, AppendError>`
    /// for each.
    Append,
    /// Is followed by a blob, and answered with its `Digest`.
    Store,
    /// Is answered with `true` and the blob, or with `false`.
    Load(Digest),
}

pub(crate) type Reader = FramedRead<RecvStream, LengthDelimitedCodec>;
pub(crate) type Writer = FramedWrite<SendStream, LengthDelimitedCodec>;

pub(crate) fn framed(to: SendStream, from: RecvStream) -> (Writer, Reader) {
    (FramedWrite::new(to, codec()), FramedRead::new(from, codec()))
}

fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder().max_frame_length(u32::MAX as usize).new_codec()
}

/// Returns what the connecting machine signs with its key: the channel binding `tls-exporter` of
/// [RFC 9266](https://www.rfc-editor.org/rfc/rfc9266), which differs for every connection.
pub(crate) fn proof(connection: &Connection) -> io::Result<Vec<u8>> {
    let mut exported = [0; 32];
    connection
        .export_keying_material(&mut exported, b"EXPORTER-Channel-Binding", b"")
        .map_err(|_| io::Error::other("the connection exports no keying material"))?;
    Ok([b"locket connection\0", &exported[..]].concat())
}

pub(crate) async fn send(to: &mut Writer, message: &impl Serialize) -> io::Result<()> {
    to.send(Bytes::from(postcard::to_stdvec(message).map_err(io::Error::other)?)).await
}

/// Receives a message. Dropping the future loses no part of it.
pub(crate) async fn receive<T: DeserializeOwned>(from: &mut Reader) -> io::Result<T> {
    let message = from.next().await.ok_or(io::ErrorKind::UnexpectedEof)??;
    postcard::from_bytes(&message).map_err(io::Error::other)
}

/// Sends a blob in parts, and an empty message after the last one.
pub(crate) async fn send_blob(to: &mut Writer, contents: impl AsyncRead) -> io::Result<()> {
    let mut parts = pin!(ReaderStream::with_capacity(contents, 64 * 1024));
    while let Some(part) = parts.next().await {
        to.send(part?).await?;
    }
    to.send(Bytes::new()).await
}

/// Returns the contents that [`send_blob`] sends. Reading fails if they end early.
pub(crate) fn receive_blob(from: Reader) -> impl AsyncRead {
    let end = stream::once(ready(Err(io::ErrorKind::UnexpectedEof.into())));
    StreamReader::new(from.chain(end).try_take_while(|part| ready(Ok(!part.is_empty()))))
}

#[cfg(test)]
mod tests {
    use data_encoding::HEXLOWER;
    use locket_core::{AppendError, Author, Batch, Encoded, Event, Page, Record};
    use tokio_util::codec::{Decoder, Encoder};

    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Stock(u32);

    impl Record for Stock {
        const TYPE: &'static str = "stock@1";
    }

    fn sample<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
        sample: &str,
    ) {
        let mut message = tokio_util::bytes::BytesMut::new();
        codec().encode(&postcard::to_stdvec(value).unwrap()[..], &mut message).unwrap();
        assert_eq!(HEXLOWER.encode(&message), sample, "{value:?}");
        let message = codec().decode(&mut message).unwrap().unwrap();
        assert_eq!(postcard::from_bytes::<T>(&message).unwrap(), *value);
    }

    // r[event.frozen]
    #[test]
    fn the_messages_do_not_change() {
        let position = Position::from(300);
        let key = Key::of::<Stock>("apple");
        sample(
            &Call::Read(vec![key.clone()], Some(position)),
            "0000001300010d73746f636b40312f6170706c6501ac02",
        );
        sample(&Call::Read(vec![Key::ALL], None), "0000000400010000");
        sample(&Call::Append, "0000000101");
        sample(&Call::Store, "0000000102");
        sample(
            &Call::Load(Digest::from([7; 32])),
            "00000021030707070707070707070707070707070707070707070707070707070707070707",
        );

        let mut batch = Batch::after(position);
        batch.app = Some("shop".parse().unwrap());
        batch.reads.insert(Key::from("order@1"));
        batch.publish("apple", Some(&Stock(5)));
        batch.publish::<Stock>("pear", None);
        sample(
            &batch,
            "00000032ac02010473686f7001076f726465724031020d73746f636b40312f6170706c65010105000c73746f636b40312f7065617200",
        );

        let event = |author| Event {
            key: key.clone(),
            value: Some(Encoded::new(&Stock(5))),
            position,
            time: "2026-12-26T00:00:00Z".parse().unwrap(),
            author,
        };
        let host = || "server".parse().unwrap();
        let app = Author::App("shop".parse().unwrap(), host());
        let events = vec![event(Author::Locket), event(Author::Host(host())), event(app)];
        sample(
            &Page { events, position },
            "00000067030d73746f636b40312f6170706c6501010500ac0280b0adfad568000d73746f636b40312f6170706c6501010500ac0280b0adfad56801067365727665720d73746f636b40312f6170706c6501010500ac0280b0adfad568020473686f7006736572766572ac02",
        );

        sample(&Ok::<_, AppendError>(position), "0000000300ac02");
        sample(
            &Err::<Position, _>(AppendError::Conflict(key.clone())),
            "0000001001000d73746f636b40312f6170706c65",
        );
        sample(
            &Err::<Position, _>(AppendError::MissingBlob(Digest::from([7; 32]))),
            "0000002201010707070707070707070707070707070707070707070707070707070707070707",
        );
    }
}
