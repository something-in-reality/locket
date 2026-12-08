//! [`Instance`]: a component's one long-lived instance, in a store of its own whose memory is
//! bounded, driven by one `run_concurrent` loop that runs each request it is handed concurrently
//! with the others. A trap ends the loop; the requests in flight are answered [`Error::Retry`].

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use futures::StreamExt as _;
use futures::future::BoxFuture;
use futures::stream::FuturesUnordered;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use wasmtime::Store;
use wasmtime::component::types::ComponentItem;
use wasmtime::component::{Accessor, Component, Func, Linker};
use wasmtime::format_err;

use crate::link::{self, Error, Message, Target};
use crate::State;

/// A call in the instance's loop.
type Call<'a> = Pin<Box<dyn Future<Output = wasmtime::Result<()>> + Send + 'a>>;

/// A request handed to the instance's loop.
type Job = Box<dyn for<'a> FnOnce(&'a Accessor<State>) -> Call<'a> + Send>;

/// A component's one instance.
pub struct Instance {
    name: String,
    component: Component,
    /// The function of each interface it exports, by the interface's and the function's names.
    funcs: HashMap<(String, String), Func>,
    jobs: mpsc::UnboundedSender<Job>,
    task: JoinHandle<()>,
}

impl fmt::Debug for Instance {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Instance").field("name", &self.name).finish_non_exhaustive()
    }
}

impl Drop for Instance {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Instance {
    /// Instantiates `component`, named `name`, with `linker` in a store of its own whose linear
    /// memory grows to `memory` bytes at most, and starts its loop.
    ///
    /// # Errors
    ///
    /// Returns an error where `linker` lacks an import of `component`, or instantiating traps.
    pub async fn start(
        name: &str,
        linker: &Linker<State>,
        component: &Component,
        memory: usize,
    ) -> wasmtime::Result<Arc<Instance>> {
        let engine = component.engine();
        let mut store = Store::new(engine, State::new(memory));
        store.limiter(|state| &mut state.limits);
        let instance = linker.instantiate_async(&mut store, component).await?;
        let mut funcs = HashMap::new();
        for (interface, export) in component.component_type().exports(engine) {
            let ComponentItem::ComponentInstance(exported) = export.ty else {
                continue;
            };
            let index = component
                .get_export_index(None, interface)
                .ok_or_else(|| format_err!("no export `{interface}`"))?;
            for (function, item) in exported.exports(engine) {
                if !matches!(item.ty, ComponentItem::ComponentFunc(_)) {
                    continue;
                }
                let func = component
                    .get_export_index(Some(&index), function)
                    .and_then(|index| instance.get_func(&mut store, index))
                    .ok_or_else(|| format_err!("no function `{interface}/{function}`"))?;
                funcs.insert((interface.to_owned(), function.to_owned()), func);
            }
        }
        let (jobs, received) = mpsc::unbounded_channel();
        let task = tokio::spawn(run(name.to_owned(), store, received));
        Ok(Arc::new(Instance {
            name: name.to_owned(),
            component: component.clone(),
            funcs,
            jobs,
            task,
        }))
    }

    /// Returns its export `interface`, the target of the requests of an import linked to it.
    ///
    /// # Errors
    ///
    /// Returns an error where it does not export `interface`, or where the interface is not
    /// linked: it has a resource or a value that is not carried, or a function that does not
    /// answer `result<_, error>`.
    pub fn export(self: &Arc<Self>, interface: &str) -> wasmtime::Result<Arc<dyn Target>> {
        let engine = self.component.engine();
        let ty = self.component.component_type();
        let export = ty
            .get_export(engine, interface)
            .ok_or_else(|| format_err!("no export `{interface}`"))?;
        link::functions(interface, export.ty, engine)?;
        Ok(Arc::new(Export {
            instance: self.clone(),
            interface: interface.to_owned(),
        }))
    }
}

/// Runs the requests `jobs` hands over in `store`'s loop, until one traps or `jobs` ends.
async fn run(name: String, mut store: Store<State>, mut jobs: mpsc::UnboundedReceiver<Job>) {
    let ran = store
        .run_concurrent(async |accessor| -> wasmtime::Result<()> {
            let mut calls: FuturesUnordered<Call<'_>> = FuturesUnordered::new();
            loop {
                tokio::select! {
                    job = jobs.recv() => match job {
                        Some(job) => calls.push(job(accessor)),
                        None => return Ok(()),
                    },
                    Some(called) = calls.next() => called?,
                }
            }
        })
        .await;
    if let Ok(Err(error)) | Err(error) = ran {
        eprintln!("`{name}` ended: {error:#}");
    }
}

/// An instance's export: the target of the requests of an import linked to it.
struct Export {
    instance: Arc<Instance>,
    interface: String,
}

impl Target for Export {
    fn call(&self, function: &str, request: Message) -> BoxFuture<'static, Result<Message, Error>> {
        let instance = self.instance.clone();
        let key = (self.interface.clone(), function.to_owned());
        Box::pin(async move {
            let name = instance.name.clone();
            let Some(&func) = instance.funcs.get(&key) else {
                let (interface, function) = key;
                return Err(Error::Reject(format!(
                    "`{name}` has no function `{interface}/{function}`"
                )));
            };
            let (reply, answer) = oneshot::channel();
            let job: Job = Box::new(move |accessor| {
                Box::pin(async move {
                    let answered = link::serve(accessor, func, request).await?;
                    drop(reply.send(answered));
                    Ok(())
                })
            });
            if instance.jobs.send(job).is_err() {
                return Err(Error::Retry(format!("`{name}` is not running")));
            }
            answer.await.unwrap_or_else(|_| {
                Err(Error::Retry(format!("`{name}` ended before it answered")))
            })
        })
    }
}
