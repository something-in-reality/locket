//! The native component `blob`: the host's store of blobs, served to components through
//! `locket:blobstore`.
//!
//! A container is a topic of the log, and an object an event of it: the key is the object's name,
//! the value the postcard of an [`Object`](locket::blob::Object), the blob the name is bound to.
//! Writing an object adds its content to the host's store as it streams and, where it ends whole
//! and its future resolves `ok`, appends the event with the writer as its author. Reading one
//! streams the blob, pulled first from the host of the event's author and then from the store
//! hosts where this host lacks it. Removing, copying and moving objects append events and move no
//! bytes. An object's media type is its name's, as a file's is.
//!
//! A component reaches only the containers its grant states: `Read`, or `Write`, which also reads.
//!
//! Every host holds what it wrote, read or pulled for a day. A store host keeps, beside that, the
//! blobs the newest objects of every container the declaration grants name: it follows each
//! container and pulls each blob an event names from the host of the event's author.

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use futures::future::BoxFuture;
use kernel::{Kernel, Message, Native, State};
use locket::declaration::Declaration;
use locket::{Error, Placement, Principal, Result, Topic, native};
use log::Log;
use tokio::sync::watch;
use wasmtime::component::Linker;

use objects::Objects;

mod keep;
mod link;
mod objects;
mod streams;

/// The native component `blob` on one host.
#[derive(Debug, Clone)]
pub struct Component(Arc<Shared>);

/// What a [`Component`], its tasks and the objects of each of its importers share.
#[derive(Debug)]
pub(crate) struct Shared {
    /// The host it runs on.
    host: String,
    /// The log, as this host reaches it.
    pub(crate) log: Log,
    /// The kernel it runs in, once it is given.
    kernel: OnceLock<Kernel>,
    /// The containers this host follows: every one the declaration grants on a store host, and
    /// none elsewhere.
    followed: watch::Sender<BTreeSet<Topic>>,
}

impl Shared {
    /// Returns the kernel the component runs in.
    pub(crate) fn kernel(&self) -> &Kernel {
        self.kernel
            .get()
            .expect("a native component is given its kernel before it is asked anything")
    }
}

impl Component {
    /// Returns `blob` on `host`, whose objects are events of `log`.
    pub fn new(host: &str, log: Log) -> Component {
        Component(Arc::new(Shared {
            host: host.to_owned(),
            log,
            kernel: OnceLock::new(),
            followed: watch::Sender::new(BTreeSet::new()),
        }))
    }
}

impl Native for Component {
    fn name(&self) -> &str {
        native::BLOB
    }

    fn link(
        &self,
        linker: &mut Linker<State>,
        importer: &Placement,
        declaration: &Declaration,
    ) -> wasmtime::Result<()> {
        let component = declaration.components.get(importer.component.as_str());
        let grants = component.map(|component| component.grants.containers.clone());
        let objects = Objects {
            shared: self.0.clone(),
            author: importer.component.clone(),
            grants: grants.unwrap_or_default(),
        };
        link::define(linker, &Arc::new(objects))
    }

    fn handle(&self, _: Principal, _: Message) -> BoxFuture<'static, Result<Message>> {
        let refused = "`blob` is reached through `locket:blobstore`";
        Box::pin(async move { Err(Error::Reject(refused.into())) })
    }

    fn apply(&self, declaration: Arc<Declaration>) {
        let followed = keep::followed(&declaration, &self.0.host);
        self.0.followed.send_if_modified(|held| {
            let changed = *held != followed;
            *held = followed;
            changed
        });
    }

    fn start(&self, kernel: Kernel) {
        let store = kernel.store();
        drop(self.0.kernel.set(kernel.clone()));
        if let Ok(store) = store {
            let shared = Arc::downgrade(&self.0);
            store.keep(move || {
                let shared = shared.upgrade();
                Box::pin(async move {
                    let shared = shared.ok_or_else(|| Error::Retry("`blob` stopped".into()))?;
                    keep::kept(&shared).await
                })
            });
        }
        let following = keep::follow(self.0.log.clone(), kernel, self.0.followed.subscribe());
        tokio::spawn(following);
    }
}
