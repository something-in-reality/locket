//! [`Linked`]: a native component as the kernel holds it, whatever its type, and whether it
//! handles a request of its own.

use std::sync::Arc;

use futures::future::BoxFuture;
use schema::declaration::Declaration;
use schema::native::Request;
use schema::{Error, Principal, Result};

use crate::wire;
use crate::{Events, Handler, Importer, Message, Native};

/// A native component as the kernel holds it.
pub(crate) trait Linked: Send + Sync + 'static {
    /// Returns its name in the declaration.
    fn name(&self) -> &'static str;

    /// As [`Native::link`].
    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()>;

    /// As [`Native::apply`].
    fn apply(&self, declaration: &Arc<Declaration>);

    /// As [`Native::events`].
    fn events(&self) -> Option<Arc<dyn Events>>;

    /// Answers `message`, the values of `call`, which `principal` sent and the kernel admitted.
    fn handle(
        &self,
        principal: Principal,
        call: &wire::Request,
        message: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>>;
}

/// A native component that handles no request of its own.
pub(crate) struct Linking<N>(pub(crate) N);

/// A native component that handles its [`Handler::Request`].
pub(crate) struct Handling<H>(pub(crate) H);

impl<N: Native> Linked for Linking<N> {
    fn name(&self) -> &'static str {
        N::NAME
    }

    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        self.0.link(importer)
    }

    fn apply(&self, declaration: &Arc<Declaration>) {
        self.0.apply(declaration);
    }

    fn events(&self) -> Option<Arc<dyn Events>> {
        self.0.events()
    }

    fn handle(
        &self,
        _: Principal,
        call: &wire::Request,
        _: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>> {
        let refused = format!("`{}` handles no `{}`", N::NAME, call.interface);
        Box::pin(async move { Err(Error::Reject(refused)) })
    }
}

impl<H: Handler> Linked for Handling<H> {
    fn name(&self) -> &'static str {
        H::NAME
    }

    fn link(&self, importer: &mut Importer<'_>) -> wasmtime::Result<()> {
        self.0.link(importer)
    }

    fn apply(&self, declaration: &Arc<Declaration>) {
        self.0.apply(declaration);
    }

    fn events(&self) -> Option<Arc<dyn Events>> {
        self.0.events()
    }

    fn handle(
        &self,
        principal: Principal,
        call: &wire::Request,
        message: Message<Vec<u8>>,
    ) -> BoxFuture<'static, Result<Message<Vec<u8>>>> {
        let (interface, function) = (H::Request::INTERFACE, H::Request::FUNCTION);
        if call.interface != interface || call.function != function {
            let refused = format!(
                "`{}` handles `{interface}/{function}`, not `{}/{}`",
                H::NAME,
                call.interface,
                call.function
            );
            return Box::pin(async move { Err(Error::Reject(refused)) });
        }
        let request = match message.decode::<H::Request>() {
            Ok(request) => request,
            Err(error) => return Box::pin(async move { Err(error) }),
        };
        let handled = self.0.handle(principal, request);
        Box::pin(async move { handled.await?.encode() })
    }
}
