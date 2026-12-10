//! The locket's relay, iroh's `iroh-relay` beside the edge: the certificate of its name, written
//! as files it reloads, and its admission, which it asks of a loopback port by `POST` with the
//! endpoint's id in `X-Iroh-Endpoint-Id`.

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
use rustls::pki_types::PrivatePkcs8KeyDer;
use wasip3::filesystem::types::{Descriptor, DescriptorFlags, OpenFlags, PathFlags};

use crate::{Error, RELAY_CHAIN, RELAY_KEY};

/// The header of the endpoint's id in the relay's request of admission.
const ENDPOINT_ID: &str = "x-iroh-endpoint-id";

/// The component's state directory, which the kernel keeps, and the relay's certificate's files
/// are written in.
const STATE: &str = "/state";

/// The relay, as the settings state it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Relay {
    /// The name it is served at.
    pub(crate) name: String,
    /// The loopback address it serves HTTPS on, which a connection for its name is passed to.
    pub(crate) address: SocketAddr,
    /// The loopback port its admission is answered on.
    pub(crate) access: u16,
}

/// The endpoints the relay admits: the locket's, and each host's of the newest declaration.
#[derive(Debug)]
pub(crate) struct Admitted {
    locket: EndpointId,
    hosts: RefCell<BTreeSet<EndpointId>>,
}

impl Admitted {
    /// Returns the admission of the locket whose id is `locket`, before a declaration is read:
    /// the locket's endpoint alone.
    pub(crate) fn new(locket: Id<Locket>) -> Admitted {
        Admitted {
            locket: locket.into(),
            hosts: RefCell::new(BTreeSet::new()),
        }
    }

    /// Admits each host of `declaration` beside the locket, and no other host.
    pub(crate) fn declare(&self, declaration: &Declaration) {
        let hosts = declaration
            .hosts
            .values()
            .map(|host| EndpointId::from(host.id));
        *self.hosts.borrow_mut() = hosts.collect();
    }

    /// Returns whether the endpoint whose id `id` writes is admitted.
    pub(crate) fn admits(&self, id: &str) -> bool {
        id.trim()
            .parse::<EndpointId>()
            .is_ok_and(|id| id == self.locket || self.hosts.borrow().contains(&id))
    }
}

/// Answers the relay's requests of admission on the loopback `port`: `200` and `true` for an
/// endpoint `admitted` admits, `403` for any other. Returns why it stopped.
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
    Error::Ended(port)
}

/// Writes the certificate `chain` of the relay's name and its private key `key` into the state
/// directory, as [`RELAY_CHAIN`] and [`RELAY_KEY`], each replacing the file it held at once.
///
/// # Errors
///
/// Returns [`Error::Locket`] where the directory is not granted or a file is not written, and
/// [`Error::Challenge`] where the key does not encode.
pub(crate) async fn write(chain: &str, key: &PrivatePkcs8KeyDer<'_>) -> Result<(), Error> {
    let key = rcgen::KeyPair::try_from(key).map_err(Error::Challenge)?;
    let directory = directory(STATE)?;
    replace(&directory, RELAY_KEY, key.serialize_pem().into_bytes()).await?;
    replace(&directory, RELAY_CHAIN, chain.as_bytes().to_vec()).await
}

/// Writes `bytes` to the file `name` of `directory`: to a file beside it, then renamed over it.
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
        return Err(locket::schema::Error::Retry(format!("`{name}` was not written whole")).into());
    }
    directory
        .rename_at(part, directory, name.to_owned())
        .await
        .map_err(writing)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use locket::schema::Name;
    use locket::schema::declaration::{Host, Platform};
    use locket::schema::identity::{Root, Seed};

    use super::*;

    fn name(text: &str) -> Name {
        text.parse().expect("a name")
    }

    #[test]
    fn the_locket_is_admitted_before_a_declaration_and_each_host_of_the_newest_after() {
        let root = Seed::<Root>::from_hex(&"07".repeat(32)).expect("a seed");
        let locket = root.child(&name("home"));
        let host = |host: &str| locket.child(&name(host)).id();
        let admitted = Admitted::new(locket.id());
        let id = |id: EndpointId| id.to_string();
        assert!(admitted.admits(&id(locket.id().into())));
        assert!(!admitted.admits(&id(host("exeter").into())));
        let declaration = Declaration {
            locket: name("home"),
            serial: 1,
            hosts: BTreeMap::from([(
                name("exeter"),
                Host {
                    id: host("exeter"),
                    platform: Platform::Aarch64Linux,
                    system: None,
                    machine: None,
                    objects: None,
                    hostnames: BTreeMap::new(),
                },
            )]),
            logs: Vec::new(),
            objects: Vec::new(),
            builders: Vec::new(),
            edges: Vec::new(),
            components: BTreeMap::new(),
            topics: BTreeMap::new(),
        };
        admitted.declare(&declaration);
        assert!(admitted.admits(&id(host("exeter").into())));
        assert!(admitted.admits(&id(locket.id().into())));
        assert!(!admitted.admits(&id(host("york").into())));
        assert!(!admitted.admits("not an id"));
    }
}
