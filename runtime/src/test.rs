//! What tests of a kernel take from the runtime: fake programs ([`Programs`]), a clock of tokio's
//! paused time ([`Paused`]), stand-ins for vendors' hosts ([`Vendor`]), and a component compiled
//! as each kernel of the process shares it ([`Compiled`]).

use std::collections::HashMap;
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bytes::Bytes;
use futures::future::BoxFuture;
use schema::Hash;
use schema::declaration::World;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use wasmtime::component::types::ComponentExtern;

use crate::inner::lock;
use crate::proc::{Command, Process};
pub use crate::web::Vendor;
use crate::{Clock, Proc, link, runtime};

/// A clock of tokio's time, paused in a test: the wall clock begins at `epoch`.
#[derive(Debug, Clone, Copy)]
pub struct Paused {
    epoch: Duration,
    start: tokio::time::Instant,
}

impl Paused {
    /// Returns the clock, its wall clock at `epoch` since the Unix epoch now.
    pub fn new(epoch: Duration) -> Paused {
        Paused {
            epoch,
            start: tokio::time::Instant::now(),
        }
    }
}

impl Clock for Paused {
    fn now(&self) -> Duration {
        self.epoch + self.start.elapsed()
    }

    fn monotonic(&self) -> Duration {
        self.start.elapsed()
    }
}

/// What a fake program writes and the status it exits with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Output {
    /// Its standard output.
    pub stdout: Vec<u8>,
    /// Its standard error.
    pub stderr: Vec<u8>,
    /// Its exit status.
    pub status: i32,
}

/// A fake program: from the command and the whole of its standard input, its output.
type Program = Arc<dyn Fn(Command, Vec<u8>) -> BoxFuture<'static, Output> + Send + Sync>;

/// A table of fake programs by name, in place of the host's. Clones share the table.
#[derive(Clone, Default)]
pub struct Programs(Arc<Mutex<HashMap<String, Program>>>);

impl fmt::Debug for Programs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(lock(&self.0).keys()).finish()
    }
}

impl Programs {
    /// Runs `program` for the program `name`: it reads the whole of its standard input, then
    /// writes its output.
    pub fn insert<F, R>(&self, name: &str, program: F)
    where
        F: Fn(Command, Vec<u8>) -> R + Send + Sync + 'static,
        R: Future<Output = Output> + Send + 'static,
    {
        let program: Program = Arc::new(move |command, stdin| Box::pin(program(command, stdin)));
        lock(&self.0).insert(name.to_owned(), program);
    }
}

impl Proc for Programs {
    fn spawn(&self, command: Command) -> io::Result<Process> {
        let program = lock(&self.0).get(&command.program).cloned();
        let program = program.ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))?;
        let (stdin, mut input) = tokio::io::duplex(1 << 16);
        let (mut output, stdout) = tokio::io::duplex(1 << 16);
        let (mut error, stderr) = tokio::io::duplex(1 << 16);
        let ran = tokio::spawn(async move {
            let mut read = Vec::new();
            input.read_to_end(&mut read).await?;
            let ran = program(command, read).await;
            let (out, err) =
                tokio::join!(output.write_all(&ran.stdout), error.write_all(&ran.stderr));
            out?;
            err?;
            io::Result::Ok(ran.status)
        });
        Ok(Process {
            stdin: Box::pin(stdin),
            stdout: Box::pin(stdout),
            stderr: Box::pin(stderr),
            status: Box::pin(async move { ran.await.map_err(io::Error::other)? }),
        })
    }
}

/// A component compiled, held while a test runs it: each kernel of the process that loads it
/// while this is held shares the compilation.
#[derive(Clone)]
pub struct Compiled(Arc<wasmtime::component::Component>);

impl fmt::Debug for Compiled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Compiled").finish_non_exhaustive()
    }
}

impl Compiled {
    /// Compiles `wasm`, a component, as a kernel compiles it.
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error where `wasm` is no component.
    pub async fn new(wasm: Bytes) -> wasmtime::Result<Compiled> {
        let hash = Hash::of(&wasm);
        runtime::compile(hash, wasm).await.map(Compiled)
    }

    /// Returns the component's world: the interfaces it imports and exports, but those of types
    /// alone.
    pub fn world(&self) -> World {
        let (ty, engine) = (self.0.component_type(), runtime::engine());
        let named = |(name, item): (&str, ComponentExtern<'_>)| {
            (!link::types_only(&item.ty, engine)).then(|| name.to_owned())
        };
        World {
            imports: ty.imports(engine).filter_map(named).collect(),
            exports: ty.exports(engine).filter_map(named).collect(),
        }
    }
}
