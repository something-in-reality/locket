//! The log host's mesh front: every stream accepted on [`crate::ALPN`] is one
//! client connection, carried to the broker's loopback socket after a login
//! as the broker's unit-local [`Account`]. The only place the broker's wire
//! touches loopback; everywhere else it crosses the mesh.
//!
//! The front reads no member set of its own. The host's mesh endpoint decides
//! admission, as a rule on the endpoint rather than on any one ALPN: it holds a
//! connection to the cluster's membership once a fold has produced a topology,
//! and admits every peer until one has, so the bootstrap window reaches this
//! front too. Admission is the whole of the boundary. The pipe carries bytes it
//! does not read and logs them in under the broker's root [`Account`], so an
//! admitted peer holds the broker's administrative surface, creating users and
//! deleting streams included; per-topic rights arrive when the log front is
//! re-cut to speak belmont's own wire. What this front bounds is what a
//! connection costs the broker: the carries run inside the future iroh drives,
//! so the router's shutdown reaches them; a connection runs at most
//! [`STREAMS`] of them at once; and a stream that says nothing inside
//! [`OPENING`] is dropped before it ever reaches the broker.

use std::net::SocketAddr;
use std::time::Duration;

use crate::error::{Error, Result};
use iggy_binary_protocol::codec::WireEncode;
use iggy_binary_protocol::codes::LOGIN_USER_CODE;
use iggy_binary_protocol::primitives::identifier::WireName;
use iggy_binary_protocol::requests::users::LoginUserRequest;
use iroh::endpoint::{Connection, RecvStream, SendStream};
use iroh::protocol::{AcceptError, ProtocolHandler};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::task::JoinSet;

use crate::client::Account;
use crate::mesh::{RESPONSE_HEADER_LENGTH, request, response_header};

/// How many carried streams one connection runs at once.
///
/// Every carry is a broker session, so this is the fan-in one connection
/// imposes on the broker. A client opens one stream per connection
/// ([`crate::mesh`]), so the bound clears every real use and caps the rest: a
/// stream opened past it waits unaccepted, holding no session.
const STREAMS: usize = 4;

/// How long an accepted stream may stay silent before it is dropped.
///
/// A client writes its first command as it opens the stream. Nothing touches
/// the broker until those bytes arrive, so a stream opened and abandoned costs
/// a QUIC stream and no session at all.
const OPENING: Duration = Duration::from_secs(30);

/// How much of a client's opening command this front holds while it reaches
/// the broker. Whatever does not fit follows down the pipe.
const OPENING_BYTES: usize = 1024;

/// The front: the broker's loopback address and the account every carried
/// stream logs in under.
#[derive(Clone)]
pub struct Bridge {
    addr: SocketAddr,
    account: Account,
}

impl Bridge {
    /// Returns the front that carries a stream to the broker at `addr`,
    /// logging in as `account`.
    #[must_use]
    pub fn new(addr: SocketAddr, account: Account) -> Self {
        Bridge { addr, account }
    }

    /// Carries one client connection: reads its opening command, dials the
    /// broker, logs the socket in, then pipes.
    ///
    /// The opening command is read first so that a session is spent on a
    /// client that speaks, and only on one.
    async fn carry(&self, send: SendStream, mut recv: RecvStream) -> Result<()> {
        let mut opening = [0u8; OPENING_BYTES];
        let read = tokio::time::timeout(OPENING, recv.read(&mut opening))
            .await
            .map_err(|_| Error::Silent { after: OPENING })?
            .map_err(std::io::Error::from)?;
        // The stream finished before it said anything: nothing to carry.
        let Some(read) = read else { return Ok(()) };
        let mut tcp = TcpStream::connect(self.addr).await?;
        login(&mut tcp, &self.account).await?;
        tcp.write_all(&opening[..read]).await?;
        let mut stream = tokio::io::join(recv, send);
        tokio::io::copy_bidirectional(&mut tcp, &mut stream).await?;
        Ok(())
    }
}

/// Prints the address alone: the account is a credential.
impl std::fmt::Debug for Bridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Bridge")
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl ProtocolHandler for Bridge {
    async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
        // The carries run in this future's own set rather than in tasks of
        // their own, so `Router::shutdown` cancels and joins them with it, and
        // the set's own size is the bound.
        let mut carried = JoinSet::new();
        loop {
            while carried.len() >= STREAMS {
                carried.join_next().await;
            }
            // The loop ends when the peer's connection does.
            let Ok((send, recv)) = connection.accept_bi().await else {
                break;
            };
            let front = self.clone();
            carried.spawn(async move {
                if let Err(e) = front.carry(send, recv).await {
                    tracing::warn!(
                        error = &e as &dyn std::error::Error,
                        addr = %front.addr,
                        "the log front failed"
                    );
                }
            });
        }
        Ok(())
    }
}

/// Authenticates `tcp` as `account`, in the broker's own framing: the login
/// command, then its answer read off and discarded.
///
/// The client behind this socket issues commands, never a login of its own.
async fn login(tcp: &mut TcpStream, account: &Account) -> Result<()> {
    let command = LoginUserRequest {
        username: WireName::new(account.user.clone()).map_err(|e| {
            Error::fold(format!(
                "expected an account name the broker's wire carries, found `{}`: {e}",
                account.user
            ))
        })?,
        password: account.credential.to_string(),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        context: Some(String::new()),
    };
    tcp.write_all(&request(LOGIN_USER_CODE, &command.to_bytes()))
        .await?;

    let mut header = [0u8; RESPONSE_HEADER_LENGTH];
    tcp.read_exact(&mut header).await?;
    let (status, length) = response_header(header);
    if status != 0 {
        return Err(Error::Login { status });
    }
    // The identity the broker answers with belongs to this socket, not to the
    // client behind it: read it off so the pipe starts on a frame boundary.
    if length > 1 {
        let mut answer = vec![0u8; length as usize];
        tcp.read_exact(&mut answer).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use iroh::protocol::Router;
    use iroh::{Endpoint, EndpointAddr, RelayMode, endpoint::presets};
    use tokio::net::TcpListener;

    use super::*;

    // The frame the broker reads first on every carried stream: the login
    // command's code, and a payload naming the account.
    #[test]
    fn login_frame_carries_the_account() {
        let account = Account::new("iggy", "abc123");
        let command = LoginUserRequest {
            username: WireName::new(account.user.clone()).unwrap(),
            password: account.credential.to_string(),
            version: None,
            context: None,
        };
        let frame = request(LOGIN_USER_CODE, &command.to_bytes());
        let length = u32::from_le_bytes(frame[..4].try_into().unwrap());
        assert_eq!(
            u32::from_le_bytes(frame[4..8].try_into().unwrap()),
            LOGIN_USER_CODE
        );
        assert_eq!(frame.len(), 4 + length as usize);
        assert!(
            frame.windows(6).any(|w| w == b"abc123"),
            "the credential reaches the broker"
        );
    }

    // Counts what reaches the broker's socket, and answers nothing: what these
    // tests measure is how many sessions a peer costs, not what rides them.
    async fn counted() -> (SocketAddr, Arc<AtomicUsize>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sessions = Arc::new(AtomicUsize::new(0));
        let counting = sessions.clone();
        tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((socket, _)) = listener.accept().await {
                counting.fetch_add(1, Ordering::SeqCst);
                held.push(socket);
            }
        });
        (addr, sessions)
    }

    // Returns a relayless endpoint on loopback.
    async fn endpoint() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .bind()
            .await
            .unwrap()
    }

    // Returns the address `endpoint` answers on.
    fn addr(endpoint: &Endpoint) -> EndpointAddr {
        EndpointAddr::new(endpoint.id()).with_ip_addr(endpoint.bound_sockets()[0])
    }

    // A stream that opens and says nothing must not cost a broker session:
    // opening streams is what a peer can do without permission, so it is what
    // the front must not spend anything on.
    #[tokio::test]
    async fn a_stream_that_says_nothing_reaches_no_broker_session() {
        let (broker, sessions) = counted().await;
        let host = endpoint().await;
        let to = addr(&host);
        let router = Router::builder(host)
            .accept(crate::ALPN, Bridge::new(broker, Account::new("iggy", "x")))
            .spawn();

        let client = endpoint().await;
        let connection = client.connect(to, crate::ALPN).await.unwrap();
        for _ in 0..4 {
            connection.open_bi().await.unwrap();
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(sessions.load(Ordering::SeqCst), 0);

        // The same connection, speaking: one stream, one session.
        let (mut send, _recv) = connection.open_bi().await.unwrap();
        send.write_all(b"hello").await.unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(sessions.load(Ordering::SeqCst), 1);

        router.shutdown().await.unwrap();
    }

    // A peer that opens and speaks on more streams than the bound costs the
    // broker the bound and no more: the rest wait unaccepted.
    #[tokio::test]
    async fn a_connection_costs_the_broker_the_stream_bound_and_no_more() {
        let (broker, sessions) = counted().await;
        let host = endpoint().await;
        let to = addr(&host);
        let router = Router::builder(host)
            .accept(crate::ALPN, Bridge::new(broker, Account::new("iggy", "x")))
            .spawn();

        let client = endpoint().await;
        let connection = client.connect(to, crate::ALPN).await.unwrap();
        let mut streams = Vec::new();
        for _ in 0..STREAMS * 8 {
            let (mut send, recv) = connection.open_bi().await.unwrap();
            send.write_all(b"hello").await.unwrap();
            streams.push((send, recv));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(sessions.load(Ordering::SeqCst), STREAMS);

        router.shutdown().await.unwrap();
    }
}
