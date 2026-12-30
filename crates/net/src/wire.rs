//! The protocol between machines.
//!
//! The first stream of a connection is the signature of [`proof`]. Every further stream is one
//! [`Call`] and its answer. A message is encoded with postcard, and preceded by its length as a
//! `u32` in network byte order.

use std::{io, pin::pin};

use bytes::Bytes;
use futures::{StreamExt, stream};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use locket_core::{Batch, Digest, Key, Position};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio_util::io::{ReaderStream, StreamReader};

/// The ALPN protocol.
pub(crate) const ALPN: &[u8] = b"locket/1";

/// The first message of a stream.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Call {
    /// Is answered with a `Page`. With a position, a `Page` with the events after it follows each.
    Read(Vec<Key>, Option<Position>),
    /// Is answered with a `Result<Position, AppendError>`.
    Append(Batch),
    /// Is followed by a blob, and answered with its `Digest`.
    Store,
    /// Is answered with `true` and the blob from a byte on, or with `false`.
    Load(Digest, u64),
    /// Is followed by bytes of another protocol, in both directions.
    Stream(Protocol),
}

/// The protocol of a stream between two machines.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    /// SSH, for the user.
    Login,
    /// HTTP/2 with the repository of a host's backup, which the log host has.
    Backup,
    /// HTTP/1.1 with one web request.
    Web,
    /// SFTP with the storage of the log, which a mirror reads.
    Mirror,
}

/// Returns what the connecting machine signs with its key: the channel binding `tls-exporter` of
/// [RFC 9266](https://www.rfc-editor.org/rfc/rfc9266), which differs for every connection.
pub(crate) fn proof(connection: &Connection) -> io::Result<Vec<u8>> {
    let mut exported = [0; 32];
    connection
        .export_keying_material(&mut exported, b"EXPORTER-Channel-Binding", b"")
        .map_err(|_| io::ErrorKind::Unsupported)?;
    Ok([b"locket connection\0", &exported[..]].concat())
}

pub(crate) async fn send(
    to: &mut (impl AsyncWrite + Unpin),
    message: &impl Serialize,
) -> io::Result<()> {
    let message = postcard::to_stdvec(message).map_err(io::Error::other)?;
    to.write_u32(message.len().try_into().map_err(io::Error::other)?).await?;
    to.write_all(&message).await
}

pub(crate) async fn receive<T: DeserializeOwned>(
    from: &mut (impl AsyncRead + Unpin),
) -> io::Result<T> {
    let length = from.read_u32().await?;
    let mut message = Vec::new();
    from.take(length.into()).read_to_end(&mut message).await?;
    postcard::from_bytes(&message).map_err(io::Error::other)
}

/// Sends a blob in parts, and an empty one after the last. The receiver verifies the digest, so that
/// it also finds that a blob is damaged.
pub(crate) async fn send_blob(to: &mut SendStream, contents: impl AsyncRead) -> io::Result<()> {
    let mut parts = pin!(ReaderStream::with_capacity(contents, 64 * 1024));
    while let Some(part) = parts.next().await {
        match part {
            Err(error) if error.kind() == io::ErrorKind::InvalidData => break,
            part => send(to, &part?).await?,
        }
    }
    send(to, &Bytes::new()).await
}

/// Returns the contents that [`send_blob`] sends. Reading fails if they end early, or at the end with
/// `InvalidData` if they do not have the digest.
pub(crate) fn receive_blob(from: RecvStream, digest: Option<Digest>) -> impl AsyncRead {
    let expected = digest.map(|digest| (digest, blake3::Hasher::new()));
    StreamReader::new(stream::try_unfold((from, expected), async |(mut from, mut expected)| {
        let part: Bytes = receive(&mut from).await?;
        if let Some((digest, hasher)) = &mut expected {
            hasher.update(&part);
            if part.is_empty() && *digest != hasher.finalize().into() {
                let message = format!("the blob {digest} is damaged");
                return Err(io::Error::new(io::ErrorKind::InvalidData, message));
            }
        }
        Ok((!part.is_empty()).then_some((part, (from, expected))))
    }))
}

#[cfg(test)]
mod tests {
    use data_encoding::HEXLOWER;
    use locket_core::{self as core, AppendError, Author, Encoded, Event, Input, Page, Record};

    use super::*;

    #[derive(Serialize, Deserialize)]
    struct Stock(u32);

    impl Record for Stock {
        const TYPE: &'static str = "stock@1";
    }

    async fn sample<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(
        value: &T,
        sample: &str,
    ) {
        let mut message = Vec::new();
        send(&mut message, value).await.unwrap();
        assert_eq!(HEXLOWER.encode(&message), sample, "{value:?}");
        assert_eq!(receive::<T>(&mut &message[..]).await.unwrap(), *value);
    }

    // r[event.frozen]
    #[tokio::test]
    async fn the_messages_do_not_change() {
        let position = Position::from(300);
        let key = Stock::key("apple");
        sample(
            &Call::Read(vec![key.clone()], Some(position)),
            "0000001300010d73746f636b40312f6170706c6501ac02",
        )
        .await;
        sample(&Call::Read(vec![Key::ALL], None), "0000000400010000").await;
        sample(&Call::Stream(Protocol::Login), "000000020400").await;
        sample(&Call::Stream(Protocol::Backup), "000000020401").await;
        sample(&Call::Stream(Protocol::Web), "000000020402").await;
        sample(&Call::Stream(Protocol::Mirror), "000000020403").await;
        sample(&Bytes::from_static(b"part"), "000000050470617274").await;
        sample(&Call::Store, "0000000102").await;
        sample(
            &Call::Load(Digest::from([7; 32]), 300),
            "00000023030707070707070707070707070707070707070707070707070707070707070707ac02",
        )
        .await;

        let mut batch = Batch { id: 7, ..Batch::after(position) };
        let request = Input::Request(Digest::from([7; 32]));
        let call =
            |input| core::Call { app: "shop".parse().unwrap(), configuration: position, input };
        batch.call = Some(call(request.clone()));
        batch.reads.insert(Key::from("order@1"));
        batch.publish("apple", Some(&Stock(5)));
        batch.publish::<Stock>("pear", None);
        sample(&Call::Append(batch), "000000570107ac02010473686f70ac0201070707070707070707070707070707070707070707070707070707070707070701076f726465724031020d73746f636b40312f6170706c65010105000c73746f636b40312f7065617200").await;

        let event = |author| Event {
            key: key.clone(),
            value: Some(Encoded::new(&Stock(5))),
            position,
            time: "2026-12-26T00:00:00Z".parse().unwrap(),
            author,
        };
        let host = || "server".parse().unwrap();
        let app = Author::App(call(Input::Event(position)), host());
        let events = vec![event(Author::Locket), event(Author::Host(host())), event(app)];
        sample(
            &Page { events, position },
            "0000006c030d73746f636b40312f6170706c6501010500ac0280b0adfad568000d73746f636b40312f6170706c6501010500ac0280b0adfad56801067365727665720d73746f636b40312f6170706c6501010500ac0280b0adfad568020473686f70ac0200ac0206736572766572ac02",
        ).await;

        sample(&Ok::<_, AppendError>(position), "0000000300ac02").await;
        sample(&Err::<Position, _>(AppendError::Conflict), "000000020100").await;
        sample(
            &Err::<Position, _>(AppendError::MissingBlob(Digest::from([7; 32]))),
            "0000002201010707070707070707070707070707070707070707070707070707070707070707",
        )
        .await;
    }
}
