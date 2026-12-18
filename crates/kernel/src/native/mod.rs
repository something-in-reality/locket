//! The kernel's one native component, `database`, and its own requests.
//!
//! `database` is linked into each instance, as `wasi:filesystem` is, and answers the requests of
//! its instances on other hosts. The kernel's own interface receives declarations and returns the
//! one it has stored ([`own`]). A request to either is delivered here by its interface.

use std::sync::Arc;

use schema::Request as _;
use schema::kernel::Declare;
use schema::{Principal, Result, interface};

use crate::inner::Inner;
use crate::wire::Head;
use crate::{Message, Proc};

pub(crate) mod database;
pub(crate) mod own;

/// What the kernel serves its components natively.
pub(crate) struct Natives {
    pub(crate) database: ::database::Database,
    /// The host's programs, which the grant `proc` runs.
    pub(crate) proc: Arc<dyn Proc>,
}

/// Returns whether the kernel handles requests of `interface` itself: the kernel's own, and the
/// requests between the database's instances.
pub(crate) fn handles(interface: &str) -> bool {
    interface == Declare::INTERFACE || interface == interface::database::PEER
}

/// Handles `message`, the values of `request`, which `principal` sent and `inner` admitted, by
/// its interface ([`handles`]), and returns the response.
///
/// # Errors
///
/// Returns the handler's error.
pub(crate) async fn handle(
    inner: &Inner,
    principal: &Principal,
    request: &Head,
    message: Message,
) -> Result<Message> {
    if request.interface == Declare::INTERFACE {
        return own::handle(inner, request, message);
    }
    let database = inner.natives.database.clone();
    database.handle(principal, &request.function, message).await
}
