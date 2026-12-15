//! The native component `shell`, which handles each [`Open`] by running one `sshd -i` through the
//! kernel's programs. sshd's standard input is the request's stream and its standard output is
//! the response's stream.

use schema::native::Request as _;
use schema::shell::Open;
use schema::{Error, Principal, Result};

use crate::wire::Head;
use crate::{Command, Message, Proc, message};

/// Starts the `sshd -i` of `server` through `proc` for the session that `principal` opens with
/// `message`, the values of `request`, with the request's stream as its input. Responds with
/// sshd's standard output, which ends with an error if sshd exits with a status other than 0.
///
/// # Errors
///
/// Returns [`Error::Reject`] if the request is not [`Open`] or has no stream, and
/// [`Error::Retry`] if sshd fails to start.
pub(crate) fn open(
    server: &::shell::Server,
    proc: &dyn Proc,
    principal: &Principal,
    request: &Head,
    message: Message,
) -> Result<Message> {
    if request.interface != Open::INTERFACE || request.function != Open::FUNCTION {
        return Err(Error::Reject(format!(
            "`shell` does not handle `{}/{}`",
            request.interface, request.function
        )));
    }
    let opened = message::decode::<Open>(message)?;
    let input = opened.streams.into_iter().next();
    let input = input.ok_or_else(|| Error::Reject("expected a stream with the session".into()))?;
    let command = Command {
        program: ::shell::sshd().display().to_string(),
        arguments: server.arguments(),
        environment: Vec::new(),
        directory: None,
    };
    let process = proc
        .spawn(command)
        .map_err(|error| Error::Retry(format!("sshd failed to start: {error}")))?;
    let _sshd = tracing::debug_span!("sshd", %principal).entered();
    message::encode(Message {
        value: (),
        streams: vec![process.output(input)],
    })
}
