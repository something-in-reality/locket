//! The log's mesh transport: iggy's own wire over one long-lived iroh bidi
//! stream on [`crate::ALPN`]. The member half of the settled log wire — the
//! log host bridges accepted streams to the broker's loopback socket.

use std::fmt;
use std::sync::Arc;

use async_broadcast::{Receiver, Sender, broadcast};
use async_trait::async_trait;
use bytes::Bytes;
use iggy_common::{
    BinaryClient, BinaryTransport, Client, ClientState, DiagnosticEvent, IggyDuration, IggyError,
    IggyErrorDiscriminants, UserClient,
};
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::{Endpoint, EndpointAddr};
use tokio::sync::Mutex;
use tracing::error;

/// The request frame prefixes the command code; the length counts it.
const CODE_LENGTH: usize = 4;
const RESPONSE_HEADER_LENGTH: usize = 8;

/// One connection's exchange path. Requests and responses interleave
/// strictly: the lock on the containing `Option` serializes whole exchanges.
struct Stream {
    connection: Connection,
    send: SendStream,
    recv: RecvStream,
}

/// The mesh analogue of iggy's TCP client: same framing, same login flow,
/// same error mapping, carried by an iroh stream instead of a socket. The
/// blanket impls over [`BinaryClient`] supply the whole command surface.
pub(crate) struct MeshClient {
    endpoint: Endpoint,
    broker: EndpointAddr,
    user: String,
    credential: String,
    stream: Arc<Mutex<Option<Stream>>>,
    state: Mutex<ClientState>,
    events: (Sender<DiagnosticEvent>, Receiver<DiagnosticEvent>),
}

impl fmt::Debug for MeshClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MeshClient")
            .field("broker", &self.broker.id)
            .finish_non_exhaustive()
    }
}

impl MeshClient {
    pub(crate) fn new(
        endpoint: Endpoint,
        broker: EndpointAddr,
        user: &str,
        credential: &str,
    ) -> Self {
        let (mut sender, receiver) = broadcast(1000);
        // Diagnostics must never block an exchange: drop the oldest instead.
        sender.set_overflow(true);
        Self {
            endpoint,
            broker,
            user: user.to_owned(),
            credential: credential.to_owned(),
            stream: Arc::new(Mutex::new(None)),
            state: Mutex::new(ClientState::Disconnected),
            events: (sender, receiver),
        }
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

        self.set_state(ClientState::Authenticating).await;
        // On success `login_user` sets Authenticated and emits SignedIn.
        if let Err(e) = self.login_user(&self.user, &self.credential).await {
            self.close(ClientState::Disconnected, DiagnosticEvent::Disconnected)
                .await;
            return Err(e);
        }
        Ok(())
    }

    async fn open(&self) -> Result<Stream, IggyError> {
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
    }

    async fn close(&self, state: ClientState, event: DiagnosticEvent) {
        if let Some(stream) = self.stream.lock().await.take() {
            stream.connection.close(0u32.into(), b"");
        }
        self.set_state(state).await;
        self.publish_event(event).await;
    }

    async fn send_raw(&self, code: u32, payload: Bytes) -> Result<Bytes, IggyError> {
        match self.get_state().await {
            ClientState::Shutdown => return Err(IggyError::ClientShutdown),
            ClientState::Disconnected | ClientState::Connecting => {
                return Err(IggyError::NotConnected);
            }
            _ => {}
        }

        let stream = self.stream.clone();
        // The exchange runs in its own task: a caller dropped mid-exchange
        // would otherwise abandon the stream half-written and desync every
        // request behind it.
        tokio::spawn(async move {
            let mut guard = stream.lock().await;
            let Some(stream) = guard.as_mut() else {
                return Err(IggyError::NotConnected);
            };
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
            let (status, length) = response_header(&header);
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
            let mut payload = vec![0u8; length as usize];
            stream
                .recv
                .read_exact(&mut payload)
                .await
                .map_err(|_| IggyError::Disconnected)?;
            Ok(Bytes::from(payload))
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
            Err(e) if recoverable(&e) => {
                // One reconnect, one retry — the reference transport's contract.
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

/// The errors that mean the transport, not the command, failed.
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

/// The request frame: length (code + payload), command code, payload — all
/// little-endian, iggy's TCP framing verbatim.
fn request(code: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(RESPONSE_HEADER_LENGTH + payload.len());
    frame.extend_from_slice(&((payload.len() + CODE_LENGTH) as u32).to_le_bytes());
    frame.extend_from_slice(&code.to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

/// The response header: status, then payload length, little-endian.
fn response_header(header: &[u8; RESPONSE_HEADER_LENGTH]) -> (u32, u32) {
    let status = u32::from_le_bytes(header[..4].try_into().expect("4 bytes"));
    let length = u32::from_le_bytes(header[4..].try_into().expect("4 bytes"));
    (status, length)
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn response_header_round_trips() {
        let mut header = [0u8; RESPONSE_HEADER_LENGTH];
        header[..4].copy_from_slice(&7u32.to_le_bytes());
        header[4..].copy_from_slice(&512u32.to_le_bytes());
        assert_eq!(response_header(&header), (7, 512));
    }
}
