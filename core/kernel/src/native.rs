//! Native components: code of the program that runs the kernel, which the declaration places on hosts like any
//! other component.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use schema::kernel::State;
use schema::wire::Head;
use schema::{Caller, Error, Interface, Name, Request};

use crate::refused::Refused;
use crate::{Handle, Message};

/// A native component: code that the kernel runs in its own process, which handles the requests
/// sent to it.
pub trait Native: Send + Sync + 'static {
    /// Returns why `from`, whom the declaration lets call `interface`, may not do so on this host, if
    /// it may not. It is asked as a call arrives, and at each new declaration while the call is open,
    /// which ends the call once `from` may not.
    fn admits(&self, _from: &Caller, _interface: &Interface) -> schema::Result<()> {
        Ok(())
    }

    /// Answers `called`, whose caller is admitted.
    fn handle(&self, called: Called) -> BoxFuture<'static, schema::Result<Message>>;

    /// Returns the component's state, as its host's status reports it. It tells of each change
    /// ([`Handle::changed`]).
    fn state(&self) -> State {
        State::Running
    }

    /// Stops the component: nothing it serves is answered again.
    fn close(&self) -> BoxFuture<'static, ()> {
        std::future::ready(()).boxed()
    }
}

/// A call that a native component answers.
#[derive(Debug)]
pub struct Called {
    pub caller: Caller,
    /// The request, encoded, and the bytes that follow it.
    pub message: Message,
    pub(crate) request: Head,
}

impl Called {
    /// Returns the request, if it is an `R`.
    pub fn read<R: Request>(&self) -> schema::Result<Option<R>> {
        read(&self.request, &self.message)
    }

    /// Returns the refusal of a call that the component has no function for.
    #[must_use]
    pub fn unhandled(self) -> Error {
        Refused::unhandled(self.request).into()
    }
}

/// Returns what `message` holds, if `request` is an `R`.
pub(crate) fn read<R: Request>(request: &Head, message: &Message) -> schema::Result<Option<R>> {
    if !R::INTERFACE.serves(&request.interface) || request.function != R::FUNCTION {
        return Ok(None);
    }
    Ok(Some(schema::decode(&message.value)?))
}

pub(crate) type Natives = BTreeMap<Name, Arc<dyn Native>>;

pub(crate) type New = Box<dyn FnOnce(Handle) -> Arc<dyn Native> + Send>;
