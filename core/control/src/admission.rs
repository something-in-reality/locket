//! [`Admission`]: who reaches the locket's endpoints, and what each principal may do there; and
//! the admission handshake, by which an operator is admitted ([`Handshake`], [`operator`]).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use identity::{EndpointId, Format as _, Host, Id, Locket, RelayUrl, SecretKey, Seed, Signature};
use iroh::endpoint::{Connection, VarInt};
use iroh::protocol::{AcceptError, ProtocolHandler};
use log::{Payload as _, Topic};
use net::Alpn;
use tokio::sync::watch;
use tracing::debug;

use crate::declaration::Declaration;
use crate::diagnostic::Diagnostic;
use crate::error::{Error, Result};
use crate::grant::Unit;
use crate::job::{Job, Run};
use crate::progress::Progress;
use crate::status::Status;
use crate::topology::Topology;

/// The ALPN of the admission handshake, which every endpoint of the locket accepts from any peer.
pub const ALPN: Alpn = Alpn::from_static("locket/admission/1");

/// A principal of the locket, as the newest `Declaration` and the operators' signatures name it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Principal<'a> {
    /// A `locket` process whose endpoint the locket's key signed.
    Operator,
    /// A host's daemon.
    Host(Id<Host>),
    /// A unit of a host.
    Unit(&'a Unit),
}

/// Who may do what in the locket: a pure function of the newest `Declaration` and the operators'
/// signatures, with one method for each action.
///
/// | Action | Admitted | Method |
/// |---|---|---|
/// | Connect to an endpoint of the locket | An operator, a host, a unit | [`connects`](Admission::connects) |
/// | Reach a protocol of a host's endpoint | Any peer the admission handshake; an operator and a host any; a unit those open to units | [`reaches`](Admission::reaches), [`host`] |
/// | Append to a core topic | `declaration` and `job` an operator, `run` a builder, `status`, `progress` and `diagnostic` a host | [`appends`](Admission::appends) |
/// | Append to any other topic, among them an entry naming a blob to keep | The one unit granted a prefix of it | [`appends`](Admission::appends) |
/// | Read a topic | An operator, any; a host, the core's; a unit, `declaration` and those it is granted, and a builder `job` and `run` | [`reads`](Admission::reads) |
/// | Fetch a blob by its hash | Any principal | [`fetches`](Admission::fetches) |
/// | Connect to a unit on an ALPN | Any principal, on an ALPN its grant serves | [`serves`](Admission::serves) |
///
/// A builder is the unit [`Unit::BUILDER`], granted by the core's rule rather than its grant.
/// Before a `Declaration`, operators alone are principals. The log's server and each endpoint ask
/// it alike: a host's endpoint admits by [`host`], and it is a [`log::Authorizer`], asked of a
/// `watch::Receiver<Admission>` that [`Handshake`] and the daemon's fold of the log keep current.
///
/// # Examples
///
/// ```
/// use identity::{Root, Seed};
/// use control::admission::Admission;
///
/// let locket = Seed::<Root>::generate().child(&"home".parse()?);
/// let operator = identity::SecretKey::from_bytes(&[7; 32]).public();
/// let mut admission = Admission::new(locket.id());
/// assert!(!admission.connects(&operator));
/// admission.insert_operator(operator, &locket.sign(&operator))?;
/// assert!(admission.connects(&operator));
/// assert!(admission.appends(&operator, &"declaration".parse()?));
/// assert!(!admission.appends(&operator, &"status".parse()?));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug, Clone)]
pub struct Admission {
    locket: Id<Locket>,
    topology: Option<Topology>,
    operators: BTreeSet<EndpointId>,
}

impl Admission {
    /// Returns the admission of the locket `locket`, before any `Declaration` or operator.
    #[must_use]
    pub fn new(locket: Id<Locket>) -> Admission {
        Admission {
            locket,
            topology: None,
            operators: BTreeSet::new(),
        }
    }

    /// Takes `declaration` as the newest `Declaration`.
    pub fn declare(&mut self, declaration: &Declaration) {
        self.topology = Some(declaration.topology().clone());
    }

    /// Admits `operator` as an operator, its endpoint id signed by the locket's key.
    ///
    /// # Errors
    ///
    /// [`Error::Signature`] if `signature` is not the locket's over `operator`.
    pub fn insert_operator(&mut self, operator: EndpointId, signature: &Signature) -> Result<()> {
        self.locket
            .verify(&operator, signature)
            .map_err(Error::Signature)?;
        self.operators.insert(operator);
        Ok(())
    }

    /// Admits `operator` as an operator no longer.
    pub fn remove_operator(&mut self, operator: &EndpointId) {
        self.operators.remove(operator);
    }

    /// Returns the principal `endpoint` is, if it is one.
    #[must_use]
    pub fn principal(&self, endpoint: &EndpointId) -> Option<Principal<'_>> {
        if self.operators.contains(endpoint) {
            return Some(Principal::Operator);
        }
        let topology = self.topology.as_ref()?;
        let host = topology.host(endpoint).map(Principal::Host);
        host.or_else(|| topology.unit(endpoint).map(Principal::Unit))
    }

    /// Returns whether `endpoint` may connect to an endpoint of the locket: it is a principal.
    #[must_use]
    pub fn connects(&self, endpoint: &EndpointId) -> bool {
        self.principal(endpoint).is_some()
    }

    /// Returns whether `endpoint` may connect to the locket's relay carrying `token`, its relay
    /// auth token: it is a principal, or `token` is the locket key's signature over `endpoint` in
    /// hex, as [`operator`]'s endpoint carries it. The relay's handshake proves `endpoint`'s key,
    /// so a token is of no use to another endpoint.
    ///
    /// # Examples
    ///
    /// ```
    /// use identity::{Root, SecretKey, Seed};
    /// use control::admission::Admission;
    ///
    /// let locket = Seed::<Root>::generate().child(&"home".parse()?);
    /// let [operator, other] = [[7; 32], [8; 32]].map(|key| SecretKey::from_bytes(&key).public());
    /// let token = hex::encode(locket.sign(&operator).to_bytes());
    /// let admission = Admission::new(locket.id());
    /// assert!(admission.relays(&operator, Some(&token)));
    /// assert!(!admission.relays(&other, Some(&token)));
    /// assert!(!admission.relays(&operator, None));
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn relays(&self, endpoint: &EndpointId, token: Option<&str>) -> bool {
        let signature = token.and_then(|token| hex::decode(token).ok());
        let signature = signature.and_then(|bytes| Signature::try_from(bytes.as_slice()).ok());
        self.connects(endpoint)
            || signature.is_some_and(|signature| self.locket.verify(endpoint, &signature).is_ok())
    }

    /// Returns whether `endpoint` may append to `topic`: by the core's rule for a core topic, and
    /// as the unit granted a prefix of it for any other.
    #[must_use]
    pub fn appends(&self, endpoint: &EndpointId, topic: &Topic) -> bool {
        let Some(principal) = self.principal(endpoint) else {
            return false;
        };
        match (principal, Core::of(topic)) {
            (Principal::Operator, Some(Core::Operator))
            | (Principal::Host(_), Some(Core::Host)) => true,
            (Principal::Unit(unit), Some(Core::Builder)) => unit.is_builder(),
            (Principal::Unit(unit), None) => unit.grant.appends(topic),
            _ => false,
        }
    }

    /// Returns whether `endpoint` may read `topic`: an operator any, a host the core's, and a
    /// unit `declaration` and those it is granted, a builder also `job` and `run`.
    #[must_use]
    pub fn reads(&self, endpoint: &EndpointId, topic: &Topic) -> bool {
        match self.principal(endpoint) {
            Some(Principal::Operator) => true,
            Some(Principal::Host(_)) => Core::of(topic).is_some(),
            Some(Principal::Unit(unit)) => {
                let core = [Declaration::TOPIC, Job::TOPIC, Run::TOPIC];
                let builds = unit.is_builder() && core.contains(topic);
                *topic == Declaration::TOPIC || builds || unit.grant.reads(topic)
            }
            None => false,
        }
    }

    /// Returns whether `peer` may reach a host's endpoint on `alpn`, where `open_to_units` lists
    /// the protocols the endpoint serves to units: any peer the admission handshake ([`ALPN`]),
    /// an operator and a host every protocol, and a unit those of `open_to_units`.
    #[must_use]
    pub fn reaches(&self, peer: &EndpointId, alpn: &Alpn, open_to_units: &[Alpn]) -> bool {
        if *alpn == ALPN {
            return true;
        }
        match self.principal(peer) {
            Some(Principal::Operator | Principal::Host(_)) => true,
            Some(Principal::Unit(_)) => open_to_units.contains(alpn),
            None => false,
        }
    }

    /// Returns whether `endpoint` may fetch a blob by its hash: it is a principal.
    #[must_use]
    pub fn fetches(&self, endpoint: &EndpointId) -> bool {
        self.connects(endpoint)
    }

    /// Returns whether `endpoint` may connect to `unit` on `alpn`: it is a principal, and `unit`'s
    /// grant serves `alpn`.
    #[must_use]
    pub fn serves(&self, unit: Id<identity::Unit>, endpoint: &EndpointId, alpn: &Alpn) -> bool {
        let Some(topology) = self.topology.as_ref().filter(|_| self.connects(endpoint)) else {
            return false;
        };
        let served = topology.unit(&EndpointId::from(unit));
        served.is_some_and(|unit| unit.grant.serves.contains(alpn))
    }

    /// Returns whether `endpoint` follows the log: it is a store host of the newest
    /// `Declaration`.
    #[must_use]
    pub fn follows(&self, endpoint: &EndpointId) -> bool {
        let Some(topology) = &self.topology else {
            return false;
        };
        topology
            .host(endpoint)
            .is_some_and(|host| topology.stores(host))
    }
}

/// The writers the core's rule names for a core topic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Core {
    /// An operator: `declaration` and `job`.
    Operator,
    /// A builder: `run`.
    Builder,
    /// A host: `status`, `progress` and `diagnostic`.
    Host,
}

impl Core {
    /// Returns the writers of `topic`, if it is a core topic.
    fn of(topic: &Topic) -> Option<Core> {
        let writers = [
            (Declaration::TOPIC, Core::Operator),
            (Job::TOPIC, Core::Operator),
            (Run::TOPIC, Core::Builder),
            (Status::TOPIC, Core::Host),
            (Progress::TOPIC, Core::Host),
            (Diagnostic::TOPIC, Core::Host),
        ];
        let mut writers = writers.into_iter();
        writers.find_map(|(core, writers)| (core == *topic).then_some(writers))
    }
}

/// Returns what a host's endpoint admits by the newest admission `admission` holds, serving
/// `open_to_units` to units: [`Admission::reaches`].
///
/// # Examples
///
/// The log's endpoint, open to units on the log alone:
///
/// ```no_run
/// use control::admission::{self, Admission};
/// use tokio::sync::watch;
///
/// # async fn serve(key: identity::SecretKey, admitted: watch::Receiver<Admission>) -> net::Result<()> {
/// let admit = admission::host(admitted, [log::ALPN]);
/// let endpoint = net::Builder::new(key, None).admit(admit).bind().await?;
/// # Ok(())
/// # }
/// ```
pub fn host(
    admission: watch::Receiver<Admission>,
    open_to_units: impl IntoIterator<Item = Alpn>,
) -> impl net::Admit {
    Reaches {
        admission,
        open_to_units: open_to_units.into_iter().collect(),
    }
}

/// A host's endpoint's [`net::Admit`], of [`host`].
struct Reaches {
    admission: watch::Receiver<Admission>,
    open_to_units: Vec<Alpn>,
}

impl net::Admit for Reaches {
    fn admits(&self, peer: &EndpointId, alpn: &Alpn) -> bool {
        let admission = self.admission.borrow();
        admission.reaches(peer, alpn, &self.open_to_units)
    }
}

impl log::Authorizer for Admission {
    fn appends(&self, principal: &EndpointId, topic: &Topic) -> bool {
        Admission::appends(self, principal, topic)
    }

    fn reads(&self, principal: &EndpointId, topic: &Topic) -> bool {
        Admission::reads(self, principal, topic)
    }

    fn follows(&self, principal: &EndpointId) -> bool {
        Admission::follows(self, principal)
    }

    /// Returns the host a `Declaration` names first in `store`, which leads the log after it.
    /// A record of another topic, or one this build cannot read, names none.
    fn leader(&self, topic: &Topic, payload: &[u8]) -> Option<EndpointId> {
        let declaration = (*topic == Declaration::TOPIC).then(|| Declaration::decode(payload));
        let declaration = declaration?.ok()?;
        Some(EndpointId::from(declaration.topology().log()))
    }
}

/// Returns the builder of an operator's endpoint: a fresh key, which `locket` signs, presenting
/// the signature on [`ALPN`] to each peer before it connects, and to `relay` as its relay auth
/// token, in lowercase hex ([`Admission::relays`]).
pub fn operator(locket: &Seed<Locket>, relay: Option<RelayUrl>) -> net::Builder {
    let key = SecretKey::generate();
    let signature = locket.sign(&key.public());
    net::Builder::new(key, relay)
        .present(signature, ALPN)
        .relay_token(hex::encode(signature.to_bytes()))
}

/// The application error code of a handshake whose signature fails to verify.
const REFUSED: VarInt = VarInt::from_u32(2);

/// The application error code of a handshake that presents no signature within [`PRESENT`].
const TIMED_OUT: VarInt = VarInt::from_u32(3);

/// The application error code of a handshake opened past the bounds on unsigned connections.
const BUSY: VarInt = VarInt::from_u32(4);

/// The longest a handshake takes to present its signature.
const PRESENT: Duration = Duration::from_secs(5);

/// The most unsigned handshakes one endpoint holds open.
const UNSIGNED_PER_ENDPOINT: usize = 4;

/// The most unsigned handshakes an endpoint accepts at once.
const UNSIGNED: usize = 256;

/// Open handshakes, counted by their peer.
type Connections = Arc<Mutex<BTreeMap<EndpointId, usize>>>;

/// The admission handshake's [`ProtocolHandler`], on [`ALPN`]: a peer sends the locket key's
/// signature over its endpoint id, as [`operator`]'s endpoint does, and is an operator of the
/// admission it holds while that connection stays open. Clones share one state.
///
/// Any peer may open a handshake, so the endpoint bounds unsigned ones as a QUIC server bounds its
/// handshakes: each has five seconds to present a signature, one peer holds 4 open, and the
/// endpoint 256.
///
/// # Examples
///
/// A host's endpoint, admitting by the admission its handshake keeps:
///
/// ```no_run
/// use identity::{Credential, Host};
/// use control::admission::{self, Admission, Handshake};
/// use tokio::sync::watch;
///
/// # async fn serve(credential: Credential<Host>) -> net::Result<()> {
/// let (admission, admitted) = watch::channel(Admission::new(credential.locket()));
/// let admit = admission::host(admitted, [blob::ALPN]);
/// let endpoint = net::Endpoint::builder(&credential).admit(admit).bind().await?;
/// let router = endpoint.router().accept(admission::ALPN, Handshake::new(admission)).spawn();
/// # Ok(())
/// # }
/// ```
#[derive(Debug, Clone)]
pub struct Handshake {
    admission: Arc<watch::Sender<Admission>>,
    signed: Connections,
    unsigned: Connections,
}

impl Handshake {
    /// Returns the handshake admitting operators to `admission`.
    #[must_use]
    pub fn new(admission: watch::Sender<Admission>) -> Handshake {
        Handshake {
            admission: Arc::new(admission),
            signed: Connections::default(),
            unsigned: Connections::default(),
        }
    }
}

impl ProtocolHandler for Handshake {
    /// Verifies the peer's signature over its endpoint id and holds it as an operator until the
    /// connection closes.
    ///
    /// Closes a connection whose signature fails to verify or takes longer than five seconds, or
    /// that is opened past the bounds on unsigned handshakes.
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        let remote = connection.remote_id();
        let Some(unsigned) = Guard::within(&self.unsigned, remote) else {
            debug!(%remote, "closed handshake past bound on unsigned ones");
            connection.close(BUSY, b"too many connections without a signature");
            return Ok(());
        };
        let presented = async {
            let (send, mut recv) = connection.accept_bi().await?;
            let bytes = recv
                .read_to_end(Signature::LENGTH)
                .await
                .map_err(AcceptError::from_err)?;
            Ok::<_, AcceptError>((send, bytes))
        };
        let Ok(presented) = tokio::time::timeout(PRESENT, presented).await else {
            debug!(%remote, "closed handshake without signature");
            connection.close(TIMED_OUT, b"no signature presented");
            return Ok(());
        };
        let (mut send, bytes) = presented?;
        let signature = <[u8; Signature::LENGTH]>::try_from(bytes.as_slice()).ok();
        let signature = signature.map(|bytes| Signature::from_bytes(&bytes));
        let verified = signature.is_some_and(|signature| {
            let mut verified = false;
            self.admission.send_if_modified(|admission| {
                verified = admission.insert_operator(remote, &signature).is_ok();
                verified
            });
            verified
        });
        if !verified {
            debug!(%remote, "refused signature that fails to verify");
            connection.close(REFUSED, b"the signature fails to verify");
            return Ok(());
        }
        let _signed = Signed::new(self, remote);
        drop(unsigned);
        send.write_all(&[net::PRESENTED])
            .await
            .map_err(AcceptError::from_err)?;
        send.finish()?;
        debug!(%remote, "admitted operator");
        connection.closed().await;
        Ok(())
    }
}

/// An operator's open handshake, counted while it lives; the last to close removes the operator.
struct Signed {
    handshake: Handshake,
    endpoint: EndpointId,
}

impl Signed {
    /// Counts one more open handshake of `endpoint`.
    fn new(handshake: &Handshake, endpoint: EndpointId) -> Signed {
        *lock(&handshake.signed).entry(endpoint).or_default() += 1;
        Signed {
            handshake: handshake.clone(),
            endpoint,
        }
    }
}

impl Drop for Signed {
    /// Counts one fewer, removing the operator at zero.
    fn drop(&mut self) {
        let mut signed = lock(&self.handshake.signed);
        let Some(count) = signed.get_mut(&self.endpoint) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            signed.remove(&self.endpoint);
            let admission = &self.handshake.admission;
            admission.send_modify(|admission| admission.remove_operator(&self.endpoint));
        }
    }
}

/// The guard of one open unsigned handshake, counted while it lives.
struct Guard {
    connections: Connections,
    endpoint: EndpointId,
}

impl Guard {
    /// Counts one more unsigned handshake of `endpoint` among `unsigned`, or returns `None` if
    /// `endpoint` holds [`UNSIGNED_PER_ENDPOINT`] or the endpoint [`UNSIGNED`].
    fn within(unsigned: &Connections, endpoint: EndpointId) -> Option<Self> {
        let mut counts = lock(unsigned);
        let held = counts.get(&endpoint).copied().unwrap_or_default();
        if held >= UNSIGNED_PER_ENDPOINT || counts.values().sum::<usize>() >= UNSIGNED {
            return None;
        }
        counts.insert(endpoint, held + 1);
        Some(Guard {
            connections: Arc::clone(unsigned),
            endpoint,
        })
    }
}

impl Drop for Guard {
    /// Counts one fewer, removing the endpoint at zero.
    fn drop(&mut self) {
        let mut connections = lock(&self.connections);
        if let Some(count) = connections.get_mut(&self.endpoint) {
            *count -= 1;
            if *count == 0 {
                connections.remove(&self.endpoint);
            }
        }
    }
}

/// Locks `mutex`, recovering its value from a poisoned lock: each value here is replaced whole.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn endpoint(index: u16) -> EndpointId {
        let mut seed = [0; 32];
        seed[..2].copy_from_slice(&index.to_be_bytes());
        SecretKey::from_bytes(&seed).public()
    }

    // An endpoint holds 256 unsigned handshakes and refuses the next from any peer, until one of
    // them closes; one peer holds 4.
    #[test]
    fn unsigned_handshakes_are_bounded_in_total_and_per_peer() {
        let unsigned = Connections::default();
        let mut held: Vec<Guard> = (0..64)
            .flat_map(|index| [index; UNSIGNED_PER_ENDPOINT])
            .map(|index| Guard::within(&unsigned, endpoint(index)).expect("within the bounds"))
            .collect();
        assert_eq!(held.len(), UNSIGNED);
        assert!(Guard::within(&unsigned, endpoint(64)).is_none());
        held.pop();
        assert!(Guard::within(&unsigned, endpoint(64)).is_some());

        let unsigned = Connections::default();
        let _held: Vec<Guard> = (0..UNSIGNED_PER_ENDPOINT)
            .map(|_| Guard::within(&unsigned, endpoint(0)).expect("within the bounds"))
            .collect();
        assert!(Guard::within(&unsigned, endpoint(0)).is_none());
        assert!(Guard::within(&unsigned, endpoint(1)).is_some());
    }
}
