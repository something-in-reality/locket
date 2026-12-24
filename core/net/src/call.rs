//! The two sides of a call, over any [`Duplex`].

use std::{fmt, io};

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use schema::wire::Answer;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::oneshot;
use tokio_util::io::InspectReader;
use tokio_util::task::AbortOnDropHandle;

use crate::frame::{self, LONGEST, Reader};
use crate::{Error, Message, Result};

/// The bytes that a stream in memory holds which its reader has not read.
pub(crate) const HELD: usize = 1 << 16;

/// A two-way stream of bytes. Once one side drops it, the other reads its end.
pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin + 'static {}

impl<S: AsyncRead + AsyncWrite + Send + Unpin + 'static> Duplex for S {}

/// Makes the call `request` over `stream`. It ends once the returned future or the answer's body is
/// dropped.
pub(crate) async fn ask<T: Serialize>(stream: impl Duplex, request: Message<T>) -> Result<Message> {
    let value = schema::encode(&request.value);
    if value.len() > LONGEST {
        return Err(Error::TooLarge);
    }
    let (from, to) = tokio::io::split(stream);
    let sent = tokio::spawn(frame::write(to, value, request.body));
    let sent = AbortOnDropHandle::new(sent);
    let mut from = Reader::new(from);
    let answer = schema::decode::<Answer>(&from.value().await?);
    let value = answer.unwrap_or_else(|error| Err(error.into()));
    let value = value.map_err(Error::Answered)?;
    let body = from.body(sent).boxed();
    Ok(Message { value, body })
}

/// A call that arrives.
pub struct Incoming {
    pub(crate) stream: Box<dyn Duplex>,
    /// Resolves once the caller has let go of the stream, also while what it sent is unread.
    pub(crate) gone: BoxFuture<'static, ()>,
}

impl fmt::Debug for Incoming {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Incoming")
    }
}

impl Incoming {
    /// Returns a stream in memory, and what arrives on it.
    #[must_use]
    pub fn in_memory() -> (impl Duplex, Incoming) {
        let (near, far) = tokio::io::duplex(HELD);
        let (held, gone) = oneshot::channel::<()>();
        let near = InspectReader::new(near, move |_| {
            let _held = &held;
        });
        let incoming = Incoming {
            stream: Box::new(far),
            gone: gone.map(drop).boxed(),
        };
        (near, incoming)
    }
}

/// Answers the call `incoming` with what `answer` returns.
///
/// Drops `answer`, and the answer's body, once the caller has gone.
///
/// # Errors
///
/// Returns an error if the connection ends before the request's value has arrived.
pub(crate) async fn answer<T, F>(
    incoming: Incoming,
    answer: impl FnOnce(Message<T>) -> F,
) -> Result<()>
where
    T: DeserializeOwned,
    F: Future<Output = schema::Result<Message>>,
{
    let (from, to) = tokio::io::split(incoming.stream);
    let mut from = Reader::new(from);
    let value = schema::decode::<T>(&from.value().await?);
    let answered = async {
        let answered = match value {
            Ok(value) => {
                let body = from.body(()).boxed();
                answer(Message { value, body }).await
            }
            Err(error) => Err(error.into()),
        };
        let (value, body) = match answered {
            Ok(Message { value, body }) => (Answer::Ok(value), body),
            Err(error) => (Answer::Err(error), Message::from(()).body),
        };
        let value = schema::encode(&value);
        if value.len() > LONGEST {
            let refused = schema::encode(&Answer::Err(Error::TooLarge.into()));
            return frame::write(to, refused, Message::from(()).body).await;
        }
        frame::write(to, value, body).await
    };
    tokio::select! {
        biased;
        _ = answered => {}
        () = incoming.gone => {}
    }
    Ok(())
}

impl From<io::Error> for Error {
    /// Of a stream, whose transport says by its kind that the other host does not admit this one.
    fn from(error: io::Error) -> Error {
        match error.kind() {
            io::ErrorKind::PermissionDenied => Error::Refused,
            _ => Error::Lost(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::time::Duration;

    use bytes::Bytes;
    use futures::stream;

    use super::*;

    /// Makes the call `request` of one who answers it with `answer`.
    async fn made<F>(
        request: Message<u32>,
        answered: impl FnOnce(Message<u32>) -> F + Send + 'static,
    ) -> Result<Message>
    where
        F: Future<Output = schema::Result<Message>> + Send + 'static,
    {
        let (near, incoming) = Incoming::in_memory();
        tokio::spawn(answer(incoming, answered));
        ask(near, request).await
    }

    fn message(
        value: u32,
        body: impl futures::Stream<Item = Bytes> + Send + 'static,
    ) -> Message<u32> {
        Message {
            value,
            body: body.map(Ok).boxed(),
        }
    }

    /// Returns a stream that never ends, and says on the receiver once it is dropped.
    fn endless() -> (
        impl futures::Stream<Item = Bytes> + Send,
        oneshot::Receiver<()>,
    ) {
        let (held, dropped) = oneshot::channel();
        let items = stream::repeat(Bytes::from_static(b"x"));
        (
            items.map(move |item| {
                let _held = &held;
                item
            }),
            dropped,
        )
    }

    async fn dropped(dropped: oneshot::Receiver<()>) {
        let dropped = tokio::time::timeout(Duration::from_secs(1), dropped);
        assert_matches!(dropped.await, Ok(Err(_)), "it is dropped");
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_is_written_while_its_request_is_read() {
        let chunks = (0..100u8).map(|byte| Bytes::from(vec![byte; 1000]));
        let request = message(7, stream::iter(chunks.clone().collect::<Vec<_>>()));
        let answer = made(request, async |request| {
            Ok(request.map(|value| vec![value as u8]))
        });
        let answer = answer.await.expect("an answer");
        assert_eq!(answer.value, [7]);
        let echoed: Vec<Bytes> = answer
            .body
            .map(|chunk| chunk.expect("a chunk"))
            .collect()
            .await;
        assert!(chunks.eq(echoed), "each chunk arrives as it was sent");
    }

    #[tokio::test(start_paused = true)]
    async fn what_the_other_side_refuses_or_fails_with_arrives() {
        let refused = schema::Error::Reject("no".to_owned());
        let answers = refused.clone();
        let answer = made(Message::from(0), async |_| Err(answers)).await;
        assert_matches!(answer, Err(Error::Answered(error)) if error == refused);
        let failed = schema::Error::Retry("cut".to_owned());
        let ended = failed.clone();
        let answer = made(Message::from(0), async |_| {
            Ok(Message {
                value: Vec::new(),
                body: stream::iter([Err(ended)]).boxed(),
            })
        });
        let mut body = answer.await.expect("an answer").body;
        assert_eq!(body.next().await, Some(Err(failed)));
        assert_eq!(body.next().await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_value_too_large_is_refused_for_good_whichever_side_sends_it() {
        let large = || vec![0u8; LONGEST];
        let (near, _far) = tokio::io::duplex(1 << 10);
        assert_matches!(
            ask(near, Message::from(large())).await,
            Err(Error::TooLarge)
        );
        let answer = made(Message::from(0), async move |_| Ok(Message::from(large())));
        assert_matches!(answer.await, Err(Error::Answered(schema::Error::Reject(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_that_goes_away_ends_what_answers_it() {
        // Before the answer.
        let (held, ended) = oneshot::channel::<()>();
        let call = made(Message::from(0), async move |_| {
            let _held = held;
            std::future::pending().await
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(1), call)
                .await
                .is_err()
        );
        dropped(ended).await;

        // While its answer is written.
        let (body, ended) = endless();
        let answer = made(Message::from(0), async move |_| {
            Ok(message(0, body).map(|_| Vec::new()))
        });
        let mut answer = answer.await.expect("an answer");
        assert_matches!(answer.body.next().await, Some(Ok(_)));
        drop(answer);
        dropped(ended).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_that_goes_away_ends_what_does_not_read_its_request() {
        let (held, ended) = oneshot::channel::<()>();
        let (body, _) = endless();
        let call = made(message(0, body), async move |request| {
            let _held = (held, request);
            std::future::pending().await
        });
        assert!(
            tokio::time::timeout(Duration::from_secs(1), call)
                .await
                .is_err()
        );
        dropped(ended).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_request_ends_once_its_answer_has() {
        let (body, ended) = endless();
        let answer = made(message(0, body), async |_| Ok(Message::from(Vec::new())));
        let answer = answer.await.expect("an answer");
        assert_eq!(answer.body.count().await, 0);
        dropped(ended).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_is_cut_is_an_error_and_never_an_end() {
        let (near, mut far) = tokio::io::duplex(1 << 10);
        let cut = async move {
            use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
            let answer = schema::encode(&Answer::Ok(Vec::new()));
            let mut framed = (answer.len() as u32).to_be_bytes().to_vec();
            framed.extend(answer);
            framed.extend([0, 0, 0, 1, 7]);
            far.write_all(&framed).await.expect("written");
            drop(far.read(&mut [0; 64]).await);
        };
        let (answer, ()) = tokio::join!(ask(near, Message::from(0)), cut);
        let mut body = answer.expect("the value arrived").body;
        assert_eq!(body.next().await, Some(Ok(Bytes::from_static(&[7]))));
        assert_matches!(body.next().await, Some(Err(schema::Error::Retry(_))));
        assert_matches!(body.next().now_or_never(), Some(None));
    }
}
