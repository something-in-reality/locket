//! The log's mesh transport: the broker's own wire over one long-lived iroh
//! bidi stream on [`crate::ALPN`]. This is the client half of the log wire.
//! The log host's [`crate::Bridge`] carries an accepted stream to the broker's
//! loopback socket, and logs in there, so this side presents nothing: the
//! connection is the credential.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use async_broadcast::{Receiver, Sender, broadcast};
use async_trait::async_trait;
use bytes::Bytes;
use iggy_common::{
    BinaryClient, BinaryTransport, Client, ClientState, DiagnosticEvent, IggyDuration, IggyError,
    IggyErrorDiscriminants,
};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr, EndpointId};
use tokio::sync::Mutex;
use tracing::error;

/// The request frame prefixes the command code; the length counts it.
const CODE_LENGTH: usize = 4;
pub(crate) const RESPONSE_HEADER_LENGTH: usize = 8;

/// The largest response this transport will allocate for.
///
/// The length is a `u32` off the wire and the peer is whichever endpoint a
/// Deploy fact named, so a bare `as usize` zero-fills up to 4 GiB of this
/// host's memory on one header. The bound clears every real answer by orders of
/// magnitude, since a poll draws a thousand records of protobuf facts, so
/// exceeding it is a peer claiming something the log does not hold.
const MAX_RESPONSE: u32 = 64 * 1024 * 1024;

/// How long reaching the broker across the mesh may take: the connect and the
/// stream open together.
///
/// An unreachable log host costs this much per attempt, never a hang.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one whole exchange may take, the request written and the response
/// read.
///
/// A broker that accepted the stream and then hung costs this much: the
/// connection is closed as failed, the caller sees a transport error, and the
/// one-reconnect contract below takes over.
const EXCHANGE: Duration = Duration::from_secs(30);

/// The whole of one reconnect, worst case.
///
/// Every deadline
/// [`send_raw_with_response`](BinaryTransport::send_raw_with_response) can
/// spend before it answers, which is the exchange that failed, the re-dial, and
/// the one retry.
///
/// The client's own bound clears this ([`crate::client`]), so nothing layered
/// above the transport can cut a reconnect into a timeout of its own.
pub(crate) const RECONNECT: Duration =
    Duration::from_secs(EXCHANGE.as_secs() * 2 + CONNECT_TIMEOUT.as_secs());

/// One connection's exchange path.
///
/// Requests and responses interleave strictly: the lock on the containing
/// `Option` serializes whole exchanges.
struct Stream {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

/// The mesh analogue of iggy's TCP client.
///
/// Same framing, same login flow, same error mapping, carried by an iroh stream
/// instead of a socket.
///
/// The blanket impls over [`BinaryClient`] supply the whole command surface.
pub(crate) struct MeshClient {
    endpoint: Endpoint,
    broker: EndpointAddr,
    stream: Arc<Mutex<Option<Stream>>>,
    state: Mutex<ClientState>,
    events: (Sender<DiagnosticEvent>, Receiver<DiagnosticEvent>),
    /// The transport's two deadlines: [`CONNECT_TIMEOUT`] and [`EXCHANGE`] in
    /// production.
    ///
    /// A test wedging a broker shortens them.
    dial: Duration,
    exchange: Duration,
    /// Held while the one reconnect runs: without it a broker that dials but
    /// never answers would recurse reconnects without bound.
    ///
    /// [`Reconnecting`] owns its lifetime.
    reconnecting: AtomicBool,
}

/// The reconnect flag raised, and lowered however the reconnect ends.
///
/// The retry's answer, an error on the way out, or the drop a cancelled caller
/// leaves behind.
///
/// A flag left raised is a client that can never reconnect again, so the
/// lowering belongs to a drop rather than to a path.
struct Reconnecting<'a>(&'a AtomicBool);

impl Drop for Reconnecting<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

impl fmt::Debug for MeshClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeshClient")
            .field("broker", &self.broker.id)
            .finish_non_exhaustive()
    }
}

impl MeshClient {
    /// Returns a client that reaches `broker` from `endpoint`.
    pub(crate) fn new(endpoint: Endpoint, broker: EndpointAddr) -> Self {
        let (mut sender, receiver) = broadcast(1000);
        // Diagnostics must never block an exchange: drop the oldest instead.
        sender.set_overflow(true);
        Self {
            endpoint,
            broker,
            stream: Arc::new(Mutex::new(None)),
            state: Mutex::new(ClientState::Disconnected),
            events: (sender, receiver),
            dial: CONNECT_TIMEOUT,
            exchange: EXCHANGE,
            reconnecting: AtomicBool::new(false),
        }
    }

    /// Shortens the deadlines so a test can hold a broker unresponsive
    /// without waiting out the production values.
    #[cfg(test)]
    fn with_deadlines(mut self, dial: Duration, exchange: Duration) -> Self {
        self.dial = dial;
        self.exchange = exchange;
        self
    }

    pub(crate) async fn connect(&self) -> Result<(), IggyError> {
        match self.get_state().await {
            ClientState::Shutdown => return Err(IggyError::ClientShutdown),
            ClientState::Connecting
            | ClientState::Connected
            | ClientState::Authenticating
            | ClientState::Authenticated => return Ok(()),
            ClientState::Disconnected => {}
        }

        self.set_state(ClientState::Connecting).await;
        let stream = match self.open().await {
            Ok(stream) => stream,
            Err(e) => {
                self.set_state(ClientState::Disconnected).await;
                return Err(e);
            }
        };
        self.stream.lock().await.replace(stream);
        self.set_state(ClientState::Connected).await;
        self.publish_event(DiagnosticEvent::Connected).await;

        // The front logged the stream in before it handed it to the broker,
        // so an accepted stream is an authenticated session: the state the
        // command surface checks is set here rather than exchanged for.
        self.set_state(ClientState::Authenticated).await;
        self.publish_event(DiagnosticEvent::SignedIn).await;
        Ok(())
    }

    async fn open(&self) -> Result<Stream, IggyError> {
        let opened = async {
            let connection = self
                .endpoint
                .connect(self.broker.clone(), crate::ALPN)
                .await
                .map_err(|e| {
                    error!("failed to reach the log across the mesh: {e}");
                    IggyError::CannotEstablishConnection
                })?;
            let (send, recv) = connection.open_bi().await.map_err(|e| {
                error!("failed to open the log stream: {e}");
                IggyError::CannotEstablishConnection
            })?;
            Ok(Stream {
                connection,
                send,
                recv,
            })
        };
        tokio::time::timeout(self.dial, opened).await.map_err(|_| {
            error!(
                "the log host {} did not answer the dial within {:?}",
                self.broker.id, self.dial
            );
            IggyError::CannotEstablishConnection
        })?
    }

    async fn close(&self, state: ClientState, event: DiagnosticEvent) {
        if let Some(stream) = self.stream.lock().await.take() {
            stream.connection.close(0u32.into(), b"");
        }
        self.set_state(state).await;
        self.publish_event(event).await;
    }

    // iggy owns `ClientState`; a wildcard is the only arm a foreign
    // non-exhaustive enum admits.
    #[allow(clippy::wildcard_enum_match_arm)]
    async fn send_raw(&self, code: u32, payload: Bytes) -> Result<Bytes, IggyError> {
        match self.get_state().await {
            ClientState::Shutdown => return Err(IggyError::ClientShutdown),
            ClientState::Disconnected | ClientState::Connecting => {
                return Err(IggyError::NotConnected);
            }
            _ => {}
        }

        let stream = self.stream.clone();
        let deadline = self.exchange;
        let broker = self.broker.id;
        // The exchange runs in its own task: a caller dropped mid-exchange
        // would otherwise abandon the stream half-written and desync every
        // request behind it.
        tokio::spawn(async move {
            let mut guard = stream.lock().await;
            let Some(stream) = guard.as_mut() else {
                return Err(IggyError::NotConnected);
            };
            let exchange = async {
                stream
                    .send
                    .write_all(&request(code, &payload))
                    .await
                    .map_err(|_| IggyError::Disconnected)?;
                let mut header = [0u8; RESPONSE_HEADER_LENGTH];
                stream
                    .recv
                    .read_exact(&mut header)
                    .await
                    .map_err(|_| IggyError::Disconnected)?;
                let (status, length) = response_header(header);
                if status != 0 {
                    // The server names benign conditions with these statuses;
                    // callers treat them as success (apache/iggy#604).
                    if already_exists(status) {
                        tracing::debug!(
                            "resource already exists: {status} ({})",
                            IggyError::from_code_as_string(status)
                        );
                    } else {
                        error!(
                            "the log answered with status {status} ({})",
                            IggyError::from_code_as_string(status)
                        );
                    }
                    return Err(IggyError::from_code(status));
                }
                if length <= 1 {
                    return Ok(Bytes::new());
                }
                let mut payload = vec![0u8; payload_length(length, &broker)?];
                stream
                    .recv
                    .read_exact(&mut payload)
                    .await
                    .map_err(|_| IggyError::Disconnected)?;
                Ok(Bytes::from(payload))
            };
            match tokio::time::timeout(deadline, exchange).await {
                // A response this transport refused to read leaves its bytes
                // on the stream, so every exchange behind it would misparse:
                // the connection is failed the way a deadline fails it.
                Ok(Err(IggyError::InvalidBytesResponse)) => {
                    if let Some(stream) = guard.take() {
                        stream.connection.close(0u32.into(), b"response bound");
                    }
                    Err(IggyError::InvalidBytesResponse)
                }
                Ok(answer) => answer,
                // A broker that took the request and never answered has
                // stalled this stream for every exchange behind it: the
                // connection is failed here, under the same lock the
                // exchange held, so the one-reconnect contract opens a
                // fresh one.
                Err(_) => {
                    error!("the log did not answer within {deadline:?} — failing the connection");
                    if let Some(stream) = guard.take() {
                        stream.connection.close(0u32.into(), b"exchange deadline");
                    }
                    Err(IggyError::Disconnected)
                }
            }
        })
        .await
        .map_err(|_| IggyError::Disconnected)?
    }
}

#[async_trait]
impl BinaryTransport for MeshClient {
    async fn get_state(&self) -> ClientState {
        *self.state.lock().await
    }

    async fn set_state(&self, state: ClientState) {
        *self.state.lock().await = state;
    }

    async fn publish_event(&self, event: DiagnosticEvent) {
        if let Err(e) = self.events.0.broadcast(event).await {
            error!("failed to send a diagnostic event: {e}");
        }
    }

    async fn send_raw_with_response(&self, code: u32, payload: Bytes) -> Result<Bytes, IggyError> {
        match self.send_raw(code, payload.clone()).await {
            // One reconnect, one retry: the reference transport's contract.
            // The flag holds the "one": the reconnect's login lands back
            // here, and a failure inside the reconnecting pass surfaces instead
            // of opening another.
            Err(e) if recoverable(&e) && !self.reconnecting.swap(true, Ordering::SeqCst) => {
                let _reconnecting = Reconnecting(&self.reconnecting);
                self.disconnect().await?;
                self.connect().await?;
                self.send_raw(code, payload).await
            }
            result => result,
        }
    }

    fn get_heartbeat_interval(&self) -> IggyDuration {
        IggyDuration::new_from_secs(5)
    }
}

#[async_trait]
impl Client for MeshClient {
    async fn connect(&self) -> Result<(), IggyError> {
        MeshClient::connect(self).await
    }

    async fn disconnect(&self) -> Result<(), IggyError> {
        if self.get_state().await == ClientState::Disconnected {
            return Ok(());
        }
        self.close(ClientState::Disconnected, DiagnosticEvent::Disconnected)
            .await;
        Ok(())
    }

    async fn shutdown(&self) -> Result<(), IggyError> {
        if self.get_state().await == ClientState::Shutdown {
            return Ok(());
        }
        self.close(ClientState::Shutdown, DiagnosticEvent::Shutdown)
            .await;
        Ok(())
    }

    async fn subscribe_events(&self) -> Receiver<DiagnosticEvent> {
        self.events.1.clone()
    }
}

impl BinaryClient for MeshClient {}

/// Returns whether `e` means the transport, not the command, failed.
fn recoverable(e: &IggyError) -> bool {
    matches!(
        e,
        IggyError::Disconnected
            | IggyError::EmptyResponse
            | IggyError::Unauthenticated
            | IggyError::StaleClient
            | IggyError::NotConnected
            | IggyError::CannotEstablishConnection
            | IggyError::TcpError
    )
}

fn already_exists(status: u32) -> bool {
    status == IggyErrorDiscriminants::TopicNameAlreadyExists as u32
        || status == IggyErrorDiscriminants::StreamNameAlreadyExists as u32
        || status == IggyErrorDiscriminants::UserAlreadyExists as u32
        || status == IggyErrorDiscriminants::PersonalAccessTokenAlreadyExists as u32
        || status == IggyErrorDiscriminants::ConsumerGroupNameAlreadyExists as u32
}

/// Returns the request frame: length (code + payload), command code and
/// payload, all little-endian, iggy's TCP framing verbatim.
///
/// # Panics
///
/// Panics if `payload` is longer than `u32::MAX - 4` bytes, which no command
/// the broker takes can be: the frame's length field is a `u32`.
pub(crate) fn request(code: u32, payload: &[u8]) -> Vec<u8> {
    let length =
        u32::try_from(payload.len() + CODE_LENGTH).expect("a command frame's length is a u32");
    let mut frame = Vec::with_capacity(RESPONSE_HEADER_LENGTH + payload.len());
    frame.extend_from_slice(&length.to_le_bytes());
    frame.extend_from_slice(&code.to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// Returns the payload length a response header claims, refused past
/// [`MAX_RESPONSE`].
///
/// The peer's claim is named, and nothing is allocated on a peer's claim alone.
fn payload_length(length: u32, broker: &EndpointId) -> Result<usize, IggyError> {
    if length > MAX_RESPONSE {
        error!(
            "the log host {broker} claims a {length}-byte response, past the \
             {MAX_RESPONSE}-byte bound — failing the connection"
        );
        return Err(IggyError::InvalidBytesResponse);
    }
    Ok(length as usize)
}

/// Returns the response header read: status, then payload length,
/// little-endian.
pub(crate) fn response_header(header: [u8; RESPONSE_HEADER_LENGTH]) -> (u32, u32) {
    let status = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
    let length = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
    (status, length)
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use iroh::{RelayMode, endpoint::presets};

    use super::*;

    // The deadlines both tests run at: long enough to tell one leg of a
    // reconnect from the next, short enough to wait out.
    const TEST_DEADLINE: Duration = Duration::from_millis(300);

    // A broker that accepts the stream and answers nothing, which is what
    // both tests stand a client against.
    async fn unresponsive_broker() -> EndpointAddr {
        let server = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .alpns(vec![crate::ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let addr = server.addr();
        tokio::spawn(async move {
            while let Some(incoming) = server.accept().await {
                tokio::spawn(async move {
                    let Ok(connection) = incoming.await else {
                        return;
                    };
                    while let Ok((send, mut recv)) = connection.accept_bi().await {
                        tokio::spawn(async move {
                            // The send half is held open: dropping it would
                            // finish the peer's read, and an unresponsive
                            // broker answers with silence, not an end.
                            let _held = send;
                            let mut buf = [0u8; 1024];
                            while recv.read(&mut buf).await.ok().flatten().is_some() {}
                        });
                    }
                });
            }
        });
        addr
    }

    async fn client_to(broker: EndpointAddr) -> MeshClient {
        let host = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind()
            .await
            .unwrap();
        MeshClient::new(host, broker).with_deadlines(TEST_DEADLINE, TEST_DEADLINE)
    }

    // One exchange against a connected client, which is what every command
    // the blanket impls offer comes down to.
    async fn exchange(client: &MeshClient) -> Result<Bytes, IggyError> {
        client.send_raw_with_response(1, Bytes::new()).await
    }

    // The named defect this deadline dissolves is a broker that accepts the
    // stream and answers nothing. Every exchange costs [`EXCHANGE`] (shortened
    // for the test), the connection is failed, the one reconnect is tried, and
    // the caller gets an error rather than a hang.
    #[tokio::test]
    async fn unresponsive_broker_costs_the_deadline_not_a_hang() {
        let client = client_to(unresponsive_broker().await).await;
        MeshClient::connect(&client).await.unwrap();
        let started = Instant::now();
        exchange(&client).await.unwrap_err();
        let elapsed = started.elapsed();
        // One exchange timed out and the reconnect's retry timed out again,
        // and nothing waited past the two deadlines plus slack.
        assert!(elapsed >= TEST_DEADLINE, "returned before the deadline");
        assert!(elapsed < Duration::from_secs(10), "hung for {elapsed:?}");
    }

    // The cut lands after the first exchange has failed and the reconnect has
    // raised the flag. The drop lowers it, so a later exchange still gets its
    // one reconnect instead of meeting a client latched against dialing again.
    #[tokio::test]
    async fn cancelled_reconnect_lowers_the_flag() {
        let client = client_to(unresponsive_broker().await).await;
        MeshClient::connect(&client).await.unwrap();
        tokio::time::timeout(TEST_DEADLINE + TEST_DEADLINE / 2, exchange(&client))
            .await
            .unwrap_err();
        assert!(!client.reconnecting.load(Ordering::SeqCst));
    }

    #[test]
    fn request_frame_round_trips() {
        let payload = b"poll".as_slice();
        let frame = request(42, payload);
        let length = u32::from_le_bytes(frame[..4].try_into().unwrap());
        let code = u32::from_le_bytes(frame[4..8].try_into().unwrap());
        assert_eq!(length as usize, payload.len() + CODE_LENGTH);
        assert_eq!(code, 42);
        assert_eq!(&frame[8..], payload);
        // The wire carries exactly `length` bytes after the prefix.
        assert_eq!(frame.len(), 4 + length as usize);
    }

    #[test]
    fn empty_request_is_the_bare_code() {
        let frame = request(1, &[]);
        assert_eq!(frame.len(), 8);
        assert_eq!(u32::from_le_bytes(frame[..4].try_into().unwrap()), 4);
    }

    // The length is a `u32` a peer chose, and the peer is whichever endpoint a
    // Deploy fact named. A claim past the bound is refused before a byte is
    // allocated for it, and the claim itself is named in the refusal.
    #[test]
    fn response_past_the_bound_is_refused_rather_than_allocated() {
        let broker = iroh::SecretKey::from_bytes(&[3u8; 32]).public();
        assert_eq!(
            payload_length(MAX_RESPONSE, &broker).unwrap(),
            MAX_RESPONSE as usize
        );
        assert_eq!(
            payload_length(u32::MAX, &broker).unwrap_err(),
            IggyError::InvalidBytesResponse
        );
    }

    #[test]
    fn response_header_round_trips() {
        let mut header = [0u8; RESPONSE_HEADER_LENGTH];
        header[..4].copy_from_slice(&7u32.to_le_bytes());
        header[4..].copy_from_slice(&512u32.to_le_bytes());
        assert_eq!(response_header(header), (7, 512));
    }
}
