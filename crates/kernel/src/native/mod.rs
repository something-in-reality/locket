//! The native components a kernel runs, each by its concrete type: `log`, `object`, `proc`, on a
//! host `ssh`, and `kernel` itself; and the requests to them, by the target's name.
//!
//! `log`, `object` and `proc` serve their interfaces to an instance that imports them, linked into
//! its store ([`State`](crate::state::State)). `kernel` and `ssh` handle requests: `kernel` is
//! handed declarations and asked for the one it keeps ([`own`]); `ssh` opens a session
//! ([`ssh`]). Any other native component, declared with no code, handles none.

use std::sync::Arc;

use schema::kernel::State;
use schema::{Error, Principal, Result, native};

use crate::inner::Inner;
use crate::wire::Head;
use crate::{Message, Proc};

pub(crate) mod own;
mod ssh;

/// The native components of a kernel.
pub(crate) struct Natives {
    pub(crate) log: log::Component,
    pub(crate) object: object::Component,
    /// The host's programs, which `proc` and `ssh` run.
    pub(crate) proc: Arc<dyn Proc>,
    /// `ssh`, on a host's kernel.
    pub(crate) ssh: Option<::ssh::Server>,
}

impl Natives {
    /// Returns the state of the native component `name`: `log`'s, its store's; any other's,
    /// [`State::Running`], as it is linked into the kernel.
    pub(crate) fn state(&self, name: &str) -> State {
        match name {
            native::LOG => self.log.state().borrow().clone(),
            _ => State::Running,
        }
    }
}

/// Answers `message`, the values of `request` to a native component of `inner`, which
/// `principal` sent and `inner` admitted.
///
/// # Errors
///
/// Returns the handler's error, and [`Error::Reject`] where the target handles no such request.
pub(crate) async fn handle(
    inner: &Inner,
    principal: &Principal,
    request: &Head,
    message: Message,
) -> Result<Message> {
    let natives = &inner.natives;
    match request.target.as_str() {
        native::KERNEL => own::handle(inner, request, message),
        native::OBJECT => {
            let object = natives.object.clone();
            object.handle(&request.function, message).await
        }
        native::SSH => match &natives.ssh {
            Some(server) => ssh::open(server, &*natives.proc, principal, request, message),
            None => Err(Error::Reject("`ssh` is not running on this kernel".into())),
        },
        target => Err(Error::Reject(format!(
            "`{target}` does not handle requests"
        ))),
    }
}
