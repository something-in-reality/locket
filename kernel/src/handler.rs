//! [`Handler`]: a package handled in the kernel's own code, and `locket:kernel`, the first.

use std::sync::Weak;

use futures::future::BoxFuture;
use locket::kernel::Declare;
use locket::{Error, Import, Principal, Result};

use crate::inner::Inner;

/// A package's handler in the kernel's own code, which the kernel calls in place of a
/// component's export.
///
/// A closure from the principal, the import and the request's bytes to a future of the
/// response's is one.
pub trait Handler: Send + Sync + 'static {
    /// Handles `request`, sent on `import`, from `principal`, whom the kernel has admitted.
    fn handle(
        &self,
        principal: Principal,
        import: Import,
        request: Vec<u8>,
    ) -> BoxFuture<'static, Result<Vec<u8>>>;
}

impl<F, R> Handler for F
where
    F: Fn(Principal, Import, Vec<u8>) -> R + Send + Sync + 'static,
    R: Future<Output = Result<Vec<u8>>> + Send + 'static,
{
    fn handle(
        &self,
        principal: Principal,
        import: Import,
        request: Vec<u8>,
    ) -> BoxFuture<'static, Result<Vec<u8>>> {
        Box::pin(self(principal, import, request))
    }
}

/// `locket:kernel`, which every kernel handles as the native component `kernel`.
pub(crate) struct Kernel(pub(crate) Weak<Inner>);

impl Handler for Kernel {
    fn handle(&self, _: Principal, _: Import, request: Vec<u8>) -> BoxFuture<'static, Result<Vec<u8>>> {
        let inner = self.0.clone();
        Box::pin(async move {
            let inner = inner
                .upgrade()
                .ok_or_else(|| Error::Retry("kernel stopped".into()))?;
            let Declare(signed) = locket::decode(&request)?;
            inner.declare(signed)?;
            Ok(locket::encode(&()))
        })
    }
}
