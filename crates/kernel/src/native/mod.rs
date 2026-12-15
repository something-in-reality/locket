//! The native components a kernel runs, each as its concrete type: `database`, `proc`, `shell` on
//! a host, and `kernel` itself. Also the dispatch of requests to them by target name.
//!
//! `database` and `proc` provide their interfaces to an instance that imports them, linked into
//! the instance's store ([`State`](crate::state::State)). `kernel`, `database` and `shell` handle
//! requests: `kernel` receives declarations and returns the one it has stored ([`own`]),
//! `database` answers the requests of its instances on other hosts, and `shell` opens a session
//! ([`shell`]). Any other native component, declared without code, handles no requests.

use std::sync::Arc;

use schema::kernel::State;
use schema::{Error, Principal, Result, native};

use crate::inner::Inner;
use crate::wire::Head;
use crate::{Message, Proc};

pub(crate) mod database;
pub(crate) mod own;
mod shell;

/// The native components of a kernel.
pub(crate) struct Natives {
    pub(crate) database: ::database::Database,
    /// The host's programs, which `proc` and `shell` run.
    pub(crate) proc: Arc<dyn Proc>,
    /// `shell`, on a host's kernel.
    pub(crate) shell: Option<::shell::Server>,
}

impl Natives {
    /// Returns the state of the native component `name`. For `database`, this is the state of
    /// its member. For any other, it is [`State::Running`], since it is linked into the kernel.
    pub(crate) fn state(&self, name: &str) -> State {
        match name {
            native::DATABASE => self.database.state().borrow().clone(),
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
        native::DATABASE if request.interface == schema::interface::PEER => {
            let database = natives.database.clone();
            database.handle(principal, &request.function, message).await
        }
        native::SHELL => match &natives.shell {
            Some(server) => shell::open(server, &*natives.proc, principal, request, message),
            None => Err(Error::Reject(
                "`shell` is not running on this kernel".into(),
            )),
        },
        target => Err(Error::Reject(format!(
            "`{target}` does not handle requests"
        ))),
    }
}
