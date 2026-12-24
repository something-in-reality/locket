//! Native components: code of the program that runs the kernel, which the declaration places on hosts like any
//! other component.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use identity::{Id, Locket};
use schema::declaration::Declaration;
use schema::wire::Head;
use schema::{Caller, Error, Interface, Name, Request};
use tokio::sync::watch;
use wasmtime_wasi::HostWallClock;

use crate::Message;
use crate::clock::Clock;
use crate::inner::Identity;
use crate::refused::Refused;
use crate::signer::Tokens;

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

    /// Returns a receiver of the component's state, as its host's status reports it.
    fn state(&self) -> watch::Receiver<schema::kernel::State>;

    /// Stops the component: nothing it serves is answered again.
    fn close(&self) -> BoxFuture<'static, ()>;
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

/// What a native component has of the kernel that runs it.
#[derive(Clone)]
pub struct Handle {
    locket: Id<Locket>,
    host: Name,
    directory: PathBuf,
    declarations: watch::Receiver<Option<Arc<Declaration>>>,
    clock: Clock,
    tokens: Arc<Tokens>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("host", &self.host)
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl Handle {
    pub(crate) fn new(
        identity: &Identity,
        clock: &Clock,
        state: &Path,
        declarations: watch::Receiver<Option<Arc<Declaration>>>,
        name: &Name,
    ) -> Handle {
        Handle {
            locket: identity.0.locket(),
            host: identity.host().clone(),
            directory: state.join(name.as_str()),
            tokens: Arc::new(Tokens::of(identity, clock, declarations.clone(), name)),
            declarations,
            clock: clock.clone(),
        }
    }

    /// Returns the id of the kernel's locket.
    pub fn locket(&self) -> Id<Locket> {
        self.locket
    }

    /// Returns the kernel's host.
    pub fn host(&self) -> &Name {
        &self.host
    }

    /// Returns the component's directory, which the component creates.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Returns a receiver of each declaration the kernel applies.
    pub fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.declarations.clone()
    }

    /// Returns the component's OIDC ID token for `audience`, issued now. A locket with no relay has
    /// none, as nothing serves the keys that verify it.
    pub fn token(&self, audience: &str) -> schema::Result<String> {
        self.tokens.token(audience)
    }

    /// Returns the time of the kernel's wall clock.
    pub fn now(&self) -> SystemTime {
        UNIX_EPOCH + HostWallClock::now(&self.clock)
    }
}
