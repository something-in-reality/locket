//! Calls from the programs of a host to its kernel, over a Unix socket.
//!
//! Each call has a connection of its own. Whoever accepts it knows from the operating system which
//! user the program runs as.

use std::io;
use std::os::fd::AsFd as _;
use std::os::unix::net;

use futures::FutureExt as _;
use schema::wire::Call;
use tokio::io::Interest;
use tokio::net::UnixStream;

pub use crate::call::{Duplex, Incoming};
use crate::{Message, Result, call};

/// The socket at which a host's kernel answers.
pub const SOCKET: &str = "/var/run/locket.sock";

/// Makes `request` over `connection`, and returns its answer.
///
/// The call ends once the returned future or the answer's body is dropped.
pub async fn call(connection: impl Duplex, request: Message<Call>) -> Result<Message> {
    call::ask(connection, request).await
}

impl TryFrom<UnixStream> for Incoming {
    type Error = io::Error;

    /// Returns the call that arrives on `connection`.
    ///
    /// Notices that the program has gone by a second descriptor of the socket, whose readiness no
    /// reader waits for.
    fn try_from(connection: UnixStream) -> io::Result<Incoming> {
        let watched = net::UnixStream::from(connection.as_fd().try_clone_to_owned()?);
        let watched = UnixStream::from_std(watched)?;
        let gone = async move {
            while let Ok(ready) = watched.ready(Interest::READABLE).await
                && !ready.is_read_closed()
            {
                // What there is to read is no news until more arrives.
                let seen = || io::Result::<()>::Err(io::ErrorKind::WouldBlock.into());
                drop(watched.try_io(Interest::READABLE, seen));
            }
        };
        Ok(Incoming {
            stream: Box::new(connection),
            gone: gone.boxed(),
        })
    }
}

/// Answers the call `incoming` with what `answer` returns.
///
/// Drops `answer`, and the answer's body, once the program has gone.
///
/// # Errors
///
/// Returns an error if the connection ends before the request's value has arrived.
pub async fn answer<F>(incoming: Incoming, answer: impl FnOnce(Message<Call>) -> F) -> Result<()>
where
    F: Future<Output = schema::Result<Message>>,
{
    call::answer(incoming, answer).await
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures::StreamExt as _;
    use futures::stream;

    use super::*;

    #[tokio::test]
    async fn a_program_that_goes_away_is_noticed_while_what_it_sent_is_unread() {
        let (mut program, connection) = UnixStream::pair().expect("a pair");
        let incoming = Incoming::try_from(connection).expect("it is watched");
        let mut gone = incoming.gone;
        let sent = async {
            let mut chunks = stream::repeat([7; 1 << 16]);
            while let Some(chunk) = chunks.next().await {
                let written = tokio::io::AsyncWriteExt::write_all(&mut program, &chunk);
                written.await.expect("it is open");
            }
        };
        tokio::select! {
            () = sent => {}
            () = &mut gone => panic!("the program is there"),
            () = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
        drop(program);
        let gone = tokio::time::timeout(Duration::from_secs(10), gone);
        gone.await.expect("it is noticed");
        drop(incoming.stream);
    }
}
