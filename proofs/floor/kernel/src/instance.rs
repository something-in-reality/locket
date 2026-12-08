//! [`Instance`]: a component's one long-lived instance, its store driven by one
//! `run_concurrent` loop that runs each call it is handed concurrently with the others.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;

use futures::StreamExt as _;
use futures::stream::FuturesUnordered;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use wasmtime::Store;
use wasmtime::component::{
    Accessor, ComponentNamedList, Instance as Component, Lift, Lower, TypedFunc,
};
use wasmtime::format_err;

/// A future that borrows the store's accessor.
pub type Call<'a, R> = Pin<Box<dyn Future<Output = R> + Send + 'a>>;

/// A call handed to the instance's loop.
type Job<T> = Box<dyn for<'a> FnOnce(&'a Accessor<T>) -> Call<'a, ()> + Send>;

/// A component's one instance: every call runs in its store's one `run_concurrent` loop, so the
/// guest answers them concurrently; the instance lives until [`Instance::end`] or a trap.
pub struct Instance<T: 'static> {
    /// The instance's exports.
    pub exports: Component,
    jobs: mpsc::UnboundedSender<Job<T>>,
    task: Mutex<Option<JoinHandle<wasmtime::Result<Store<T>>>>>,
}

impl<T: Send + 'static> Instance<T> {
    /// Starts the loop of `exports`, instantiated in `store`.
    pub fn start(mut store: Store<T>, exports: Component) -> Instance<T> {
        let (jobs, mut received) = mpsc::unbounded_channel::<Job<T>>();
        let task = tokio::spawn(async move {
            store
                .run_concurrent(async move |accessor| {
                    let mut calls = FuturesUnordered::new();
                    loop {
                        tokio::select! {
                            job = received.recv() => match job {
                                Some(job) => calls.push(job(accessor)),
                                None => break,
                            },
                            Some(()) = calls.next(), if !calls.is_empty() => {}
                        }
                    }
                    while calls.next().await.is_some() {}
                })
                .await?;
            Ok(store)
        });
        Instance {
            exports,
            jobs,
            task: Mutex::new(Some(task)),
        }
    }

    /// Runs `call` in the instance's loop, concurrently with every other call, and returns what
    /// it returns.
    pub async fn call<R, F>(&self, call: F) -> wasmtime::Result<R>
    where
        R: Send + 'static,
        F: for<'a> FnOnce(&'a Accessor<T>) -> Call<'a, R> + Send + 'static,
    {
        let (sender, receiver) = oneshot::channel();
        let job: Job<T> = Box::new(move |accessor: &Accessor<T>| -> Call<'_, ()> {
            Box::pin(async move {
                let _ = sender.send(call(accessor).await);
            })
        });
        self.jobs
            .send(job)
            .map_err(|_| format_err!("the instance ended"))?;
        receiver
            .await
            .map_err(|_| format_err!("the instance ended before answering"))
    }

    /// Returns the exported function `name`.
    pub async fn func<P, R>(&self, name: &str) -> wasmtime::Result<TypedFunc<P, R>>
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        let exports = self.exports;
        let name = name.to_owned();
        self.call(move |accessor| {
            Box::pin(async move {
                accessor.with(|mut store| exports.get_typed_func::<P, R>(&mut store, name.as_str()))
            })
        })
        .await?
    }

    /// Calls the export `func` with `params`, concurrently with every other call.
    pub async fn call_func<P, R>(&self, func: TypedFunc<P, R>, params: P) -> wasmtime::Result<R>
    where
        P: ComponentNamedList + Lower + Send + Sync + 'static,
        R: ComponentNamedList + Lift + Send + Sync + 'static,
    {
        self.call(move |accessor| Box::pin(func.call_concurrent(accessor, params)))
            .await?
    }

    /// Ends the loop once the calls in flight are answered, and returns the store.
    pub async fn end(self) -> wasmtime::Result<Store<T>> {
        let task = self
            .task
            .lock()
            .expect("the task's lock is not poisoned")
            .take()
            .expect("an instance ends once");
        // Dropping the instance closes its channel, which ends the loop.
        drop(self);
        task.await?
    }
}

impl<T: 'static> Drop for Instance<T> {
    fn drop(&mut self) {
        if let Some(task) = self.task.get_mut().ok().and_then(Option::take) {
            task.abort();
        }
    }
}
