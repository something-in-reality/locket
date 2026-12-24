//! The calls that the programs of a host make to its kernel, over a Unix socket: one a connection.
//! Whoever accepts the connection knows from the operating system which user the program runs as.

use schema::wire::Call;

pub use crate::call::Duplex;
use crate::{Message, Result, call};

/// The socket at which a host's kernel answers.
pub const SOCKET: &str = "/var/run/locket.sock";

/// Makes `request` over `connection`. It ends once the returned future or the answer's body is
/// dropped.
pub async fn call(connection: impl Duplex, request: Message<Call>) -> Result<Message> {
    call::ask(connection, request).await
}

/// Answers the call that arrives on `connection`, or returns why none did. Drops `answer`, and the
/// answer's body, once the program has gone.
pub async fn answer<F>(
    connection: impl Duplex,
    answer: impl FnOnce(Message<Call>) -> F,
) -> Result<()>
where
    F: Future<Output = schema::Result<Message>>,
{
    call::answer(connection, answer).await
}
