//! The locket's relay, iroh's `iroh-relay`, running next to the edge: the certificate for its
//! name, written as files that it reloads, and its admission checks, which it sends to a loopback
//! port as a `POST` with the endpoint's id in `X-Iroh-Endpoint-Id`.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::rc::Rc;

use bytes::Bytes;
use http::{Method, Response, StatusCode};
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use locket::filesystem::{directory, failed};
use locket::schema::declaration::Declaration;
use locket::schema::identity::{EndpointId, Id, Locket};
use locket::tcp::Listener;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, OpenFlags, PathFlags};

use crate::{Error, RELAY_CHAIN, RELAY_KEY};

/// The header that contains the endpoint's id in the relay's admission request.
const ENDPOINT_ID: &str = "x-iroh-endpoint-id";

/// The component's state directory, which the kernel preserves, and in which the relay's
/// certificate files are written.
const STATE: &str = "/state";

/// The relay, as configured by the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Relay {
    /// The name it is served at.
    pub(crate) name: String,
    /// The loopback address it serves HTTPS on, to which a connection for its name is passed.
    pub(crate) address: SocketAddr,
    /// The loopback port on which its admission requests are answered.
    pub(crate) access: u16,
}

/// The endpoints the relay admits: the locket's endpoint, and the endpoint of each host in the
/// newest declaration.
#[derive(Debug)]
pub(crate) struct Admitted {
    locket: EndpointId,
    hosts: RefCell<BTreeSet<EndpointId>>,
}

impl Admitted {
    /// Creates the admission set of the locket with id `locket`, before any declaration is read:
    /// only the locket's endpoint.
    pub(crate) fn new(locket: Id<Locket>) -> Admitted {
        Admitted {
            locket: locket.into(),
            hosts: RefCell::new(BTreeSet::new()),
        }
    }

    /// Admits each host of `declaration` in addition to the locket, and no other host.
    pub(crate) fn declare(&self, declaration: &Declaration) {
        let hosts = declaration
            .hosts
            .values()
            .map(|host| EndpointId::from(host.id));
        *self.hosts.borrow_mut() = hosts.collect();
    }

    /// Returns whether the endpoint whose id is encoded in `id` is admitted.
    pub(crate) fn admits(&self, id: &str) -> bool {
        id.trim()
            .parse::<EndpointId>()
            .is_ok_and(|id| id == self.locket || self.hosts.borrow().contains(&id))
    }
}

/// Answers the relay's admission requests on the loopback `port`: `200` and `true` for an
/// endpoint that `admitted` admits, `403` for any other. Returns the reason it stopped.
pub(crate) async fn admit(admitted: Rc<Admitted>, port: u16) -> Error {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut listener = match Listener::bind(address) {
        Ok(listener) => listener,
        Err(source) => return Error::Listen { port, source },
    };
    while let Some(tcp) = listener.accept().await {
        let admitted = Rc::clone(&admitted);
        let service = service_fn(move |request: http::Request<Incoming>| {
            let id = request
                .headers()
                .get(ENDPOINT_ID)
                .and_then(|id| id.to_str().ok());
            let admits =
                request.method() == Method::POST && id.is_some_and(|id| admitted.admits(id));
            let mut response = Response::new(Full::new(Bytes::from_static(b"true")));
            if !admits {
                *response.body_mut() = Full::new(Bytes::new());
                *response.status_mut() = StatusCode::FORBIDDEN;
            }
            std::future::ready(Ok::<_, Infallible>(response))
        });
        wit_bindgen::spawn_local(async move {
            let served = http1::Builder::new().serve_connection(TokioIo::new(tcp), service);
            if let Err(error) = served.await {
                eprintln!(
                    "relay admission failed: {}",
                    locket::schema::Report::new(&error)
                );
            }
        });
    }
    Error::connection(format!("listener on port {port} ended"))
}

/// Writes the certificate `chain` for the relay's name and its private key `key` into the state
/// directory, as [`RELAY_CHAIN`] and [`RELAY_KEY`], each atomically replacing the existing file.
///
/// # Errors
///
/// Returns [`Error::Locket`] if the directory is not granted or a file cannot be written.
pub(crate) async fn write(chain: &str, key: &rcgen::KeyPair) -> Result<(), Error> {
    let directory = directory(STATE)?;
    replace(&directory, RELAY_KEY, key.serialize_pem().into_bytes()).await?;
    replace(&directory, RELAY_CHAIN, chain.as_bytes().to_vec()).await
}

/// Writes `bytes` to the file `name` in `directory` by writing a temporary file next to it and
/// renaming it over `name`.
async fn replace(directory: &Descriptor, name: &str, bytes: Vec<u8>) -> Result<(), Error> {
    let part = format!("{name}.part");
    let writing = |code| failed(&format!("write `{name}`"), code);
    let file = directory
        .open_at(
            PathFlags::empty(),
            part.clone(),
            OpenFlags::CREATE | OpenFlags::TRUNCATE,
            DescriptorFlags::WRITE,
        )
        .await
        .map_err(writing)?;
    let (mut writer, reader) = wasip3::wit_stream::new::<u8>();
    let done = file.write_via_stream(reader, 0);
    let fed = async move {
        let rest = writer.write_all(bytes).await;
        drop(writer);
        rest.is_empty()
    };
    let (whole, done) = futures::join!(fed, async { done.await });
    done.map_err(writing)?;
    if !whole {
        return Err(locket::schema::Error::Retry(format!("`{name}` was not fully written")).into());
    }
    directory
        .rename_at(part, directory, name.to_owned())
        .await
        .map_err(writing)?;
    Ok(())
}
