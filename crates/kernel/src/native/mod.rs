//! The native components a kernel runs, each as its concrete type: `log`, `object`, `proc`,
//! `ssh` on a host, and `kernel` itself. Also the dispatch of requests to them by target name.
//!
//! `log`, `object` and `proc` provide their interfaces to an instance that imports them, linked
//! into the instance's store ([`State`](crate::state::State)). `kernel` and `ssh` handle
//! requests: `kernel` receives declarations and returns the one it has stored ([`own`]), and
//! `ssh` opens a session ([`ssh`]). Any other native component, declared without code, handles
//! no requests.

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
    /// Returns the state of the native component `name`. For `log`, this is the state of its
    /// store. For any other, it is [`State::Running`], since it is linked into the kernel.
    pub(crate) fn state(&self, name: &str) -> State {
        match name {
            native::LOG => self.log.state().borrow().clone(),
            _ => State::Running,
        }
    }
}

/// Handles `message`, the values of `request` to a native component of `inner`, which
/// `principal` sent and `inner` admitted, and returns the response.
///
/// # Errors
///
/// Returns the handler's error, or [`Error::Reject`] if the target does not handle the request.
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
