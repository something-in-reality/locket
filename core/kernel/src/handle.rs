//! What a component has of the kernel that runs it, native or not: a [`Handle`].

use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use identity::{Id, Locket};
use schema::database::{Append, Next};
use schema::declaration::Declaration;
use schema::{Caller, Interface, Name, Request as _, Result, TopicName};
use tokio::sync::{Notify, watch};
use wasmtime_wasi::HostWallClock;

use crate::clock::Clock;
use crate::inner::{Identity, Inner};
use crate::opened::Opened;
use crate::refused::Refused;
use crate::routes::Routes;
use crate::state::Network;
use crate::wire::Sender;
use crate::{Directories, Message, Output};

/// What every component of a kernel has in common, for as long as any has a [`Handle`].
pub(crate) struct Common {
    pub(crate) identity: Identity,
    pub(crate) clock: Clock,
    pub(crate) directories: Directories,
    pub(crate) output: Output,
    /// What defines `wasi:sockets`, or `None` for the host's network.
    pub(crate) network: Option<Box<Network>>,
    pub(crate) ordered: bool,
    pub(crate) seed: [u8; 32],
    pub(crate) opened: Opened,
    /// How often randomness was drawn from the seed, which sets each draw apart.
    pub(crate) drawn: AtomicU64,
    /// Notified at each change to what the status of the kernel says of its components.
    pub(crate) changed: Notify,
    /// The declaration that the kernel admits requests by, until the kernel is gone.
    pub(crate) declarations: watch::Receiver<Option<Arc<Declaration>>>,
}

/// What a component has of the kernel that runs it.
#[derive(Clone)]
pub struct Handle {
    pub(crate) common: Arc<Common>,
    kernel: Weak<Inner>,
    component: Name,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("host", self.host())
            .field("component", &self.component)
            .finish_non_exhaustive()
    }
}

impl Handle {
    pub(crate) fn new(common: Arc<Common>, kernel: Weak<Inner>, component: Name) -> Handle {
        Handle {
            common,
            kernel,
            component,
        }
    }

    /// Returns the id of the kernel's locket.
    pub fn locket(&self) -> Id<Locket> {
        self.common.identity.locket()
    }

    /// Returns the kernel's host.
    pub fn host(&self) -> &Name {
        self.common.identity.host()
    }

    pub(crate) fn component(&self) -> &Name {
        &self.component
    }

    /// Returns a receiver of each declaration the kernel applies.
    pub fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.common.declarations.clone()
    }

    /// Says that the component's state is another.
    pub fn changed(&self) {
        self.common.changed.notify_one();
    }

    /// Returns the time of the kernel's wall clock.
    pub fn now(&self) -> SystemTime {
        UNIX_EPOCH + HostWallClock::now(&self.common.clock)
    }

    /// Returns a random number, another at each call.
    #[must_use]
    pub fn random(&self) -> u64 {
        u64::from_le_bytes(self.randomness()[..8].try_into().expect("8 bytes"))
    }

    /// Returns the randomness of a new instance of the component, or of one append. No two of a kernel are
    /// the same: neither a replacement's and that of the one it replaces nor two that follow a trap.
    pub(crate) fn randomness(&self) -> [u8; 32] {
        let drawn = self.common.drawn.fetch_add(1, Ordering::Relaxed);
        let mut hasher = blake3::Hasher::new_derive_key("locket 2026-12-11 component randomness");
        hasher.update(&self.common.seed);
        hasher.update(self.host().as_bytes());
        hasher.update(&[0]);
        hasher.update(self.component.as_bytes());
        hasher.update(&drawn.to_le_bytes());
        hasher.finalize().into()
    }

    pub(crate) fn caller(&self) -> Caller {
        self.common.identity.caller(&self.component)
    }

    /// Returns the kernel, unless it has stopped.
    pub(crate) fn running(&self) -> Result<Arc<Inner>, Refused> {
        let kernel = self.kernel.upgrade();
        kernel
            .filter(|kernel| !kernel.is_stopped())
            .ok_or(Refused::Stopped)
    }

    /// Calls `function` of `interface`, which the component imports, of the one that answers it now. An event
    /// with a secret that the component opened is refused.
    pub(crate) async fn call(
        &self,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> Result<Message> {
        let kernel = self.running()?;
        let routes = kernel.routes()?;
        let caller = self.caller();
        let (target, host) = Inner::answering(&routes, &caller, interface)?;
        let host = if *target == self.component {
            named(&routes, target, &message)?
        } else {
            host.clone()
        };
        if function == Append::FUNCTION && interface.serves(&Append::INTERFACE) {
            let secret = self.common.opened.within(&self.component, &message.value);
            let holds = |secret| Refused::holds("event", &self.component, secret);
            secret.map_or(Ok(()), |secret| Err(holds(secret)))?;
        }
        let send = |message| {
            let sender = Sender::Component(self.component.clone());
            kernel.send(sender, (target, &host), interface, function, message)
        };
        if !interface.serves(&Next::INTERFACE) || function != Next::FUNCTION {
            return send(message).await;
        }
        let next: Next = schema::decode(&message.value)?;
        let topic: TopicName = next.topic.parse()?;
        if !routes.declaration.owns(&caller, &topic) {
            return send(message).await;
        }
        let ask = || send(Message::from(message.value.clone()));
        kernel.kept.next(next, ask).await
    }
}

/// Returns the host that the first value of `message` names, on which `component` runs: that of the
/// instance which a component that imports an interface it exports calls.
fn named(routes: &Routes, component: &Name, message: &Message) -> Result<Name, Refused> {
    let named = postcard::take_from_bytes::<String>(&message.value).ok();
    let host = named.and_then(|(host, _)| host.parse::<Name>().ok());
    let host = host.ok_or(Refused::Unnamed)?;
    match routes.runs(component, &host) {
        true => Ok(host),
        false => Err(Refused::Elsewhere {
            component: component.clone(),
            host,
        }),
    }
}

#[cfg(test)]
mod tests {
    use schema::test::{CLOUD, SITE};

    #[tokio::test(start_paused = true)]
    async fn no_two_instances_of_a_component_on_a_kernel_draw_the_same_randomness() {
        let directory = tempfile::tempdir().expect("a directory");
        let network = net::Network::new(0);
        let kernel = crate::fixture::host(&network, directory.path(), CLOUD).seed(7);
        let kernel = kernel.start().await.expect("the kernel starts");
        let [first, replacement] = [0, 1].map(|_| kernel.inner.handle_of(SITE).randomness());
        assert_ne!(first, replacement);
    }
}
