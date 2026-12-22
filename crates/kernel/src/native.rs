//! Native components: code linked into the program that runs the kernel, registered by name
//! ([`Builder::native`](crate::Builder::native)) and declared like any other component, with
//! `Source::Native`.
//!
//! The kernel creates each native component as it starts, from the [`Handle`] through which the
//! component reaches the kernel: the declarations the kernel applies, requests to its own instance
//! on another host, the host's programs, the kernel's clock, its tokens, and requests to the
//! internet through `edge`, to the authorities it is connected for. A native component links each
//! import it answers
//! ([`Native::add_to_linker`]), whose functions ask [`State::admits`] whether the calling instance
//! is connected for the call and find its caller with [`State::caller`], and handles each
//! admitted request whose target is its name ([`Native::handle`]).

use std::any::Any;
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::{SystemTime, UNIX_EPOCH};

use futures::future::BoxFuture;
use schema::declaration::Declaration;
use schema::{Caller, Error, Interface, Name, Site};
use tokio::sync::watch;
use wasmtime::component::Linker;
use wasmtime_wasi::HostWallClock;

use crate::Message;
use crate::clock::Clock;
use crate::inner::{Identity, Inner};
use crate::proc::Proc;
use crate::refused::Refused;
use crate::signer::Signer;
use crate::state::State;
use crate::web::{HttpRequest, HttpResponse};
use crate::wire::Sender;

/// A native component: code that the kernel runs in its own process, which serves the instances
/// whose imports it answers and handles the requests sent to it.
///
/// The kernel creates it as it starts, before it admits any request, and calls
/// [`close`](Native::close) once, when it stops.
pub trait Native: Any + Send + Sync {
    /// Defines in `linker` each interface the component serves to an instance that imports it.
    /// Each function finds the caller of the calling instance with [`State::caller`].
    ///
    /// # Errors
    ///
    /// Returns wasmtime's error if `linker` already defines one of the interfaces.
    fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()>;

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

/// What a native component reaches of the kernel that runs it. A handle does not keep the
/// kernel running: before the kernel has started and once it is dropped, each request through it
/// fails.
#[derive(Clone)]
pub struct Handle {
    inner: Weak<Inner>,
    /// The native component's name.
    name: Name,
    site: Site,
    directory: PathBuf,
    declarations: watch::Receiver<Option<Arc<Declaration>>>,
    proc: Arc<dyn Proc>,
    signer: Arc<Signer>,
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Handle")
            .field("name", &self.name)
            .field("site", &self.site)
            .finish_non_exhaustive()
    }
}

impl Handle {
    /// Returns the handle of the native component `name` of the kernel `inner`, identified by
    /// `identity`, whose clock is `clock`, whose host's programs `proc` runs, whose state directory
    /// is `state`, and which applies each declaration `declarations` receives.
    pub(crate) fn new(
        inner: &Weak<Inner>,
        identity: &Identity,
        (clock, proc): (&Clock, &Arc<dyn Proc>),
        state: &Path,
        declarations: watch::Receiver<Option<Arc<Declaration>>>,
        name: &Name,
    ) -> Handle {
        Handle {
            inner: inner.clone(),
            name: name.clone(),
            site: identity.site(),
            directory: state.join(name.as_str()),
            declarations,
            proc: Arc::clone(proc),
            signer: Arc::new(Signer::new(identity, clock, inner.clone(), name)),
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

    /// Sends `message`, the values of the request `function` of `interface`, from this component
    /// to its own instance on `host`, and returns the response.
    ///
    /// # Errors
    ///
    /// Returns the request's error, and [`Error::Retry`] if the kernel has stopped or `host` is
    /// unreachable.
    pub async fn send(
        &self,
        host: &Name,
        interface: &Interface,
        function: &str,
        message: Message,
    ) -> schema::Result<Message> {
        let inner = self.inner.upgrade().ok_or_else(stopped)?;
        let head = inner.head(
            Sender::Component(self.name.clone()),
            self.name.clone(),
            interface.clone(),
            function,
        );
        inner.send(head, Some(host), message).await
    }

    /// Returns the time of the kernel's wall clock.
    pub fn now(&self) -> SystemTime {
        UNIX_EPOCH + HostWallClock::now(&self.signer.clock)
    }

    /// Returns the component's token for `audience`, issued by the locket's relay.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Reject`] if the kernel issues no tokens.
    pub fn token(&self, audience: &str) -> schema::Result<String> {
        self.signer.token(audience)
    }

    /// Sends `request` to the internet as this component, as a WebAssembly component's
    /// `wasi:http/client` sends it: to the component the import is connected to, `edge`, on this
    /// kernel, if the connection is for the request's authority. Returns the response.
    ///
    /// # Errors
    ///
    /// Returns `edge`'s error, [`HttpRequestDenied`] if the component is not connected for the
    /// request, [`DestinationNotFound`] if `edge` does not run here, and
    /// [`DestinationUnavailable`] if the kernel has stopped.
    ///
    /// [`HttpRequestDenied`]: wasmtime_wasi_http::Error::HttpRequestDenied
    /// [`DestinationNotFound`]: wasmtime_wasi_http::Error::DestinationNotFound
    /// [`DestinationUnavailable`]: wasmtime_wasi_http::Error::DestinationUnavailable
    pub async fn fetch(
        &self,
        request: HttpRequest,
    ) -> Result<HttpResponse, wasmtime_wasi_http::Error> {
        let inner =
            (self.inner.upgrade()).ok_or(wasmtime_wasi_http::Error::DestinationUnavailable)?;
        inner.fetch(&self.name, request).await
    }
}

/// Returns the error of a request through the handle of a kernel that has stopped.
fn stopped() -> Error {
    Refused::Stopped.into()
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
    use crate::assignment::Assignment;

    /// The interface [`Echo`] serves.
    pub(crate) const ECHO: Interface = Interface::from_static("test:echo/echo@1.0.0");

    /// A component that imports [`ECHO`], whose `ping` answers a `u32`.
    const CALLER: &str = r#"
        (component
          (import "test:echo/echo@1.0.0" (instance
            (export "ping" (func (result u32))))))
    "#;

    /// A component that imports [`ECHO`] and calls its `ping` as it is instantiated.
    const PINGING: &str = r#"
        (component
          (import "test:echo/echo@1.0.0" (instance $echo
            (export "ping" (func (result u32)))))
          (core func $ping (canon lower (func $echo "ping")))
          (core module $pings
            (import "echo" "ping" (func $ping (result i32)))
            (func $start (drop (call $ping)))
            (start $start))
          (core instance (instantiate $pings
            (with "echo" (instance (export "ping" (func $ping)))))))
    "#;

    /// A native component that serves [`ECHO`], keeps its handle, and answers each request it
    /// handles with the request's own values, recording who sent it.
    pub(crate) struct Echo {
        kernel: Handle,
        pub(crate) handled: Mutex<Vec<(Caller, Interface, String)>>,
    }

    impl Echo {
        /// Returns the component that reaches its kernel through `kernel`.
        pub(crate) fn new(kernel: Handle) -> Echo {
            Echo {
                kernel,
                handled: Mutex::default(),
            }
        }
    }

    impl Native for Echo {
        fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()> {
            let mut echo = linker.instance(&ECHO)?;
            echo.func_wrap("ping", |_, (): ()| Ok((7_u32,)))
        }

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

    /// Returns the name of [`Echo`].
    pub(crate) fn echo() -> Name {
        Name::from_static("echo")
    }

    /// Returns [`Echo`] as the declaration lists it: native on `hosts`, importing what it
    /// exports, connected to itself, so that it reaches its own instance on another host.
    pub(crate) fn native(hosts: &[Name]) -> Component {
        Component {
            instance: Instance {
                source: Source::Native,
                world: World {
                    imports: vec![ECHO],
                    exports: vec![ECHO],
                },
                settings: BTreeMap::new(),
                connections: Connections::default().with(ECHO, echo(), [Names::ALL]),
                memory: None,
            },
            hosts: hosts.to_vec(),
            operator: true,
            hostnames: Vec::new(),
            sealed: BTreeMap::new(),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_import_connected_to_a_native_component_is_linked_by_it() {
        let exporter = native(&[]);
        let caller = Component {
            instance: Instance {
                source: Source::Release,
                world: World {
                    imports: vec![ECHO],
                    exports: Vec::new(),
                },
                ..exporter.instance.clone()
            },
            ..exporter
        };
        let components =
            BTreeMap::from([(Name::from_static("caller"), caller), (echo(), native(&[]))]);
        let directory = tempfile::tempdir().expect("a directory");
        let kernel = crate::fixture::operator(directory.path(), None, components.clone())
            .native(echo(), Echo::new)
            .start()
            .await
            .expect("the kernel starts");
        let assignment = Assignment::new(components, |name| *name == echo());
        let component = wasmtime::component::Component::new(crate::engine::engine(), CALLER)
            .expect("the component compiles");
        let linker = crate::state::linker(
            &kernel.inner,
            &assignment,
            &Name::from_static("caller"),
            &component,
        )
        .expect("the import is linked");
        assert!(linker.instantiate_pre(&component).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn a_native_components_request_to_the_internet_is_denied_but_to_an_authority_it_is_connected_for()
     {
        use http_body_util::{BodyExt as _, Empty};
        use schema::interface::http::CLIENT;
        use wasmtime_wasi_http::Error as HttpError;

        let mut fetcher = native(&[]);
        fetcher.instance.world.imports.push(CLIENT);
        let edge = Name::from_static("edge");
        let names = "example.org".parse::<Names>().expect("names");
        fetcher.instance.connections = Connections::default().with(CLIENT, edge, [names]);
        let directory = tempfile::tempdir().expect("a directory");
        let components = BTreeMap::from([(echo(), fetcher)]);
        let kernel = crate::fixture::operator(directory.path(), None, components)
            .native(echo(), Echo::new)
            .start()
            .await
            .expect("the kernel starts");
        let handle = &kernel.native::<Echo>(&echo()).expect("registered").kernel;
        let fetched = async |uri: &str| {
            let body = Empty::new().map_err(|never| match never {}).boxed_unsync();
            let request = http::Request::get(uri).body(body).expect("a request");
            handle.fetch(request).await.err()
        };
        let denied = fetched("https://example.com/").await;
        assert!(
            matches!(denied, Some(HttpError::HttpRequestDenied)),
            "{denied:?}"
        );
        let absent = fetched("https://example.org/").await;
        assert!(
            matches!(absent, Some(HttpError::DestinationNotFound)),
            "{absent:?}"
        );
    }

    /// A native component that serves [`ECHO`], whose `ping` panics.
    struct Panicking;

    impl Native for Panicking {
        fn add_to_linker(&self, linker: &mut Linker<State>) -> wasmtime::Result<()> {
            let mut echo = linker.instance(&ECHO)?;
            echo.func_wrap("ping", |_, (): ()| -> wasmtime::Result<(u32,)> {
                panic!("the native component fails")
            })
        }

        fn handle(
            &self,
            _: Caller,
            _: &Interface,
            _: &str,
            message: Message,
        ) -> BoxFuture<'static, schema::Result<Message>> {
            Box::pin(async move { Ok(message) })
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
        let caller = Name::from_static("caller");
        let mut declared = declaration();
        let mut calling = native(&[CLOUD]);
        calling.instance.source = Source::Release;
        calling.instance.world.exports.clear();
        calling.instance.memory = Some(1 << 20);
        declared
            .components
            .extend([(caller.clone(), calling), (echo(), native(&[CLOUD]))]);
        let directory = tempfile::tempdir().expect("a directory");
        let release = directory.path().join("release");
        std::fs::create_dir_all(release.join(caller.as_str())).expect("a directory");
        let wasm = release
            .join(caller.as_str())
            .join(schema::declaration::WASM);
        std::fs::write(wasm, PINGING).expect("the component is written");
        let network = net::Network::new(0);
        let kernel = crate::fixture::host(&network, directory.path(), CLOUD)
            .release(&release)
            .native(echo(), |_| Panicking)
            .start()
            .await
            .expect("the kernel starts");
        kernel
            .declare(Envelope::seal(&declared, &root(0).child(&LOCKET)))
            .expect("the declaration applies");
        tokio::time::sleep(std::time::Duration::from_secs(10)).await;
        let state = kernel.inner.status().components.get(&caller).cloned();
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
    async fn a_request_from_another_host_to_a_native_component_reaches_its_handle() {
        let mut declared = declaration();
        declared.components.insert(echo(), native(&[CLOUD, GUEST]));
        let signed = Envelope::seal(&declared, &root(0).child(&LOCKET));
        let network = net::Network::new(0);
        let directory = tempfile::tempdir().expect("a directory");
        let mut kernels = BTreeMap::new();
        for host in [CLOUD, GUEST] {
            let directory = directory.path().join(host.as_str());
            let kernel = crate::fixture::host(&network, &directory, host.clone())
                .native(echo(), Echo::new)
                .start()
                .await
                .expect("the kernel starts");
            kernel
                .declare(signed.clone())
                .expect("the declaration applies");
            kernels.insert(host, kernel);
        }
        let echoes = |host: &Name| kernels[host].native::<Echo>(&echo()).expect("registered");
        let message = Message::from(vec![1, 2, 3]);
        let response = (echoes(&CLOUD).kernel)
            .send(&GUEST, &ECHO, "ping", message)
            .await;
        assert_eq!(
            response.map(|response| response.value).ok(),
            Some(vec![1, 2, 3])
        );
        let from = Caller::Component(schema::Placement {
            component: echo(),
            site: Site::Host(CLOUD),
        });
        assert_eq!(
            *echoes(&GUEST).handled.lock(),
            [(from, ECHO, "ping".to_owned())]
        );
    }
}
