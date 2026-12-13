//! The native component `ssh`: each [`Open`] answered with one `sshd -i`, run through the
//! kernel's programs, whose standard input is the request's stream and whose standard output is
//! the response's.

use schema::native::Request as _;
use schema::ssh::Open;
use schema::{Error, Principal, Result};

use crate::wire::Head;
use crate::{Command, Message, Proc, message};

/// Starts `sshd -i` of `server` through `proc` for the session `principal` opens with `message`,
/// the values of `request`, fed the request's stream; answers with its standard output, which
/// ends with an error where sshd exits other than with status 0.
///
/// # Errors
///
/// Returns [`Error::Reject`] where the request is not [`Open`] or carries no stream, and
/// [`Error::Retry`] where sshd does not start.
pub(crate) fn open(
    server: &::ssh::Server,
    proc: &dyn Proc,
    principal: &Principal,
    request: &Head,
    message: Message,
) -> Result<Message> {
    if request.interface != Open::INTERFACE || request.function != Open::FUNCTION {
        return Err(Error::Reject(format!(
            "`ssh` does not handle `{}/{}`",
            request.interface, request.function
        )));
    }
    let opened = message::decode::<Open>(message)?;
    let input = opened.streams.into_iter().next();
    let input = input.ok_or_else(|| Error::Reject("expected a stream with the session".into()))?;
    let command = Command {
        program: ::ssh::sshd().display().to_string(),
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
