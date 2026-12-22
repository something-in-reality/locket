//! Native components: code linked into the program that runs the kernel, registered by name
//! ([`Builder::native`](crate::Builder::native)) and declared like any other component, with
//! `Source::Native`.
//!
//! The kernel creates each native component as it starts, from the [`Handle`] through which the
//! component reads the kernel's site, directory, clock and declarations and runs the host's programs. It handles each admitted
//! request whose target is its name ([`Native::handle`]), from a component of this host or another.

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use schema::declaration::Declaration;
use schema::{Caller, Interface, Name, Site};
use tokio::sync::watch;
use wasmtime_wasi::HostWallClock;

use crate::Message;
use crate::clock::Clock;
use crate::inner::Identity;
use crate::proc::Proc;

/// A native component: code that the kernel runs in its own process, which handles the requests sent
/// to it.
///
/// The kernel creates it as it starts, before it admits any request, and calls
/// [`close`](Native::close) once, when it stops.
pub trait Native: Any + Send + Sync {
    /// Handles `message`, the values of the request `function` of `interface`, which `from` sent
    /// and the kernel admitted, and returns the response.
    fn handle(
        &self,
        from: Caller,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> BoxFuture<'static, schema::Result<Message>>;

    /// Returns a receiver of the component's state, as its host's status reports it.
    fn state(&self) -> watch::Receiver<schema::kernel::State>;

    /// Stops the component: nothing it serves is answered again.
    fn close(&self) -> BoxFuture<'static, ()>;
}

/// The native components of a kernel, by name.
pub(crate) type Natives = BTreeMap<Name, Arc<dyn Native>>;

/// What creates a native component from its handle, as [`Builder::native`](crate::Builder::native)
/// registers it.
pub(crate) type New = Box<dyn FnOnce(Handle) -> Arc<dyn Native> + Send>;

/// What a native component has of the kernel that runs it.
#[derive(Clone)]
pub struct Handle {
    site: Site,
    directory: PathBuf,
    declarations: watch::Receiver<Option<Arc<Declaration>>>,
    clock: Clock,
    proc: Arc<dyn Proc>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("site", &self.site)
            .field("directory", &self.directory)
            .finish_non_exhaustive()
    }
}

impl Handle {
    /// Returns the handle of the native component `name` of the kernel identified by `identity`,
    /// whose clock is `clock`, whose host's programs `proc` runs, whose state directory is `state`,
    /// and which applies each declaration `declarations` receives.
    pub(crate) fn new(
        identity: &Identity,
        (clock, proc): (&Clock, &Arc<dyn Proc>),
        state: &Path,
        declarations: watch::Receiver<Option<Arc<Declaration>>>,
        name: &Name,
    ) -> Handle {
        Handle {
            site: identity.site(),
            directory: state.join(name.as_str()),
            declarations,
            clock: clock.clone(),
            proc: Arc::clone(proc),
        }
    }

    /// Returns the kernel's site: its host, or the operator's site.
    pub fn site(&self) -> &Site {
        &self.site
    }

    /// Returns the component's directory: its name, in the kernel's state directory. The
    /// component creates it.
    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Returns a receiver of each declaration the kernel applies, which is the declaration its
    /// admission reads.
    pub fn declarations(&self) -> watch::Receiver<Option<Arc<Declaration>>> {
        self.declarations.clone()
    }

    /// Returns the host's programs.
    pub fn proc(&self) -> &Arc<dyn Proc> {
        &self.proc
    }

    /// Returns the time of the kernel's wall clock.
    pub fn now(&self) -> SystemTime {
        UNIX_EPOCH + HostWallClock::now(&self.clock)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use parking_lot::Mutex;
    use schema::connection::{Connections, Names};
    use schema::declaration::{Component, Envelope, Instance, Source, World};
    use schema::kernel::State as Shown;
    use schema::test::{CLOUD, GUEST, LOCKET, declaration, root};

    use super::*;
    use crate::inner::Connected;

    /// The interface [`Echo`] serves.
    pub(crate) const ECHO: Interface = Interface::from_static("test:echo/echo@1.0.0");

    /// A component that imports [`ECHO`] and calls its `ping` as it is instantiated.
    const PINGING: &str = r#"
        (component
          (type $error' (variant (case "retry" string) (case "reject" string)))
          (import "test:echo/echo@1.0.0" (instance $echo
            (alias outer 1 $error' (type $refused))
            (export "error" (type $error (eq $refused)))
            (export "ping" (func (result (result (error $error)))))))
          (core module $memory
            (memory (export "memory") 1)
            (func (export "realloc") (param i32 i32 i32 i32) (result i32) (i32.const 1024)))
          (core instance $memory (instantiate $memory))
          (core func $ping (canon lower (func $echo "ping")
            (memory (core memory $memory "memory"))
            (realloc (core func $memory "realloc"))))
          (core module $pings
            (import "echo" "ping" (func $ping (param i32)))
            (func $start (call $ping (i32.const 0)))
            (start $start))
          (core instance (instantiate $pings
            (with "echo" (instance (export "ping" (func $ping)))))))
    "#;

    /// A native component that answers each request with the request's own values, recording who
    /// sent it.
    #[derive(Default)]
    pub(crate) struct Echo {
        pub(crate) handled: Mutex<Vec<(Caller, Interface, String)>>,
    }

    impl Native for Echo {
        fn handle(
            &self,
            from: Caller,
            interface: &Interface,
            function: &str,
            message: Message,
        ) -> BoxFuture<'static, schema::Result<Message>> {
            let handled = (from, interface.clone(), function.to_owned());
            self.handled.lock().push(handled);
            Box::pin(async move { Ok(message) })
        }

        fn state(&self) -> watch::Receiver<Shown> {
            watch::Sender::new(Shown::Running).subscribe()
        }

        fn close(&self) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
    }

    /// Returns the name of the native component.
    pub(crate) fn echo() -> Name {
        Name::from_static("echo")
    }

    /// Returns the name of the component that calls it.
    fn caller() -> Name {
        Name::from_static("caller")
    }

    /// Returns the native component as the declaration lists it on `host`.
    pub(crate) fn native(host: Name) -> Component {
        Component {
            instance: Instance {
                source: Source::Native,
                world: World {
                    imports: Vec::new(),
                    exports: vec![ECHO],
                },
                settings: BTreeMap::new(),
                connections: Connections::default(),
                memory: None,
            },
            hosts: vec![host],
            operator: false,
            hostnames: Vec::new(),
            sealed: BTreeMap::new(),
        }
    }

    /// Returns the declaration of the canonical locket with `echo` on `at`, and `caller`, of the
    /// release on `cloud`, connected to it.
    fn calling(at: Name) -> Declaration {
        let mut calls = native(CLOUD);
        calls.instance = Instance {
            source: Source::Release,
            world: World {
                imports: vec![ECHO],
                exports: Vec::new(),
            },
            settings: BTreeMap::new(),
            connections: Connections::default().with(ECHO, echo(), [Names::ALL]),
            memory: Some(1 << 20),
        };
        let mut declared = declaration();
        let components = [(echo(), native(at)), (caller(), calls)];
        declared.components.extend(components);
        declared
    }

    /// A native component that panics as it handles a request.
    struct Panicking;

    impl Native for Panicking {
        fn handle(
            &self,
            _: Caller,
            _: &Interface,
            _: &str,
            _: Message,
        ) -> BoxFuture<'static, schema::Result<Message>> {
            Box::pin(async { panic!("the native component fails") })
        }

        fn state(&self) -> watch::Receiver<Shown> {
            watch::Sender::new(Shown::Running).subscribe()
        }

        fn close(&self) -> BoxFuture<'static, ()> {
            Box::pin(async {})
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_instance_whose_kernel_code_panics_is_restarted_as_one_that_trapped() {
        let directory = tempfile::tempdir().expect("a directory");
        let release = directory.path().join("release");
        let component = release.join(caller().as_str());
        std::fs::create_dir_all(&component).expect("a directory");
        std::fs::write(component.join(schema::declaration::WASM), PINGING)
            .expect("the component is written");
        let network = net::Network::new(0);
        let kernel = crate::fixture::host(&network, directory.path(), CLOUD)
            .release(&release)
            .native(echo(), |_| Panicking)
            .start()
            .await
            .expect("the kernel starts");
        kernel
            .declare(Envelope::seal(&calling(CLOUD), &root(0).child(&LOCKET)))
            .expect("the declaration applies");
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let state = kernel.inner.status().components.get(&caller()).cloned();
        assert!(
            matches!(
                &state,
                Some(Shown::Restarting(schema::kernel::Ended::Trap(reason)))
                    if reason.contains("the native component fails")
            ),
            "{state:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_of_an_import_reaches_the_native_component_it_is_connected_to_on_its_host() {
        let signed = Envelope::seal(&calling(GUEST), &root(0).child(&LOCKET));
        let network = net::Network::new(0);
        let directory = tempfile::tempdir().expect("a directory");
        let mut kernels = BTreeMap::new();
        for host in [CLOUD, GUEST] {
            let directory = directory.path().join(host.as_str());
            let kernel = crate::fixture::host(&network, &directory, host.clone())
                .native(echo(), |_| Echo::default())
                .start()
                .await
                .expect("the kernel starts");
            kernel
                .declare(signed.clone())
                .expect("the declaration applies");
            kernels.insert(host, kernel);
        }
        let inner = Arc::downgrade(&kernels[&CLOUD].inner);
        let message = Message::from(vec![1, 2, 3]);
        let response = (Connected::new(inner, caller(), ECHO).call("ping", message)).await;
        assert_eq!(
            response.map(|response| response.value).ok(),
            Some(vec![1, 2, 3])
        );
        let handled = |host: &Name| {
            let native = kernels[host].native::<Echo>(&echo()).expect("registered");
            native.handled.lock().clone()
        };
        let from = Caller::Component(schema::Placement {
            component: caller(),
            site: Site::Host(CLOUD),
        });
        assert_eq!(handled(&GUEST), [(from, ECHO, "ping".to_owned())]);
        assert_eq!(handled(&CLOUD), []);
    }
}
