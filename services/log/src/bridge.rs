//! The log host's mesh front: every stream accepted on [`crate::ALPN`] is one
//! client connection, carried to the broker's loopback socket after a login
//! as the broker's unit-local [`Account`]. The only place the broker's wire
//! touches loopback; everywhere else it crosses the mesh.
//!
//! The connection is the whole gate, and it is a coarse one: the mesh
//! connection proves possession of an endpoint key, and this front admits
//! every peer that dials the ALPN — it holds no member set to check the
//! endpoint against, and the pipe carries bytes it does not read, so no
//! client's rights are narrowed by topic either. Membership arrives when the
//! lock reaches a host as data; topic-level rights arrive when the log front
//! is re-cut to speak belmont's own wire.

use std::net::SocketAddr;

use anyhow::{Context, Result, bail};
use iggy_binary_protocol::codec::WireEncode;
use iggy_binary_protocol::codes::LOGIN_USER_CODE;
use iggy_binary_protocol::primitives::identifier::WireName;
use iggy_binary_protocol::requests::users::LoginUserRequest;
use mesh::{AcceptError, Connection, ProtocolHandler, RecvStream, SendStream};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::client::Account;
use crate::mesh::{RESPONSE_HEADER_LENGTH, request, response_header};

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
    pub fn new(addr: SocketAddr, account: Account) -> Self {
        Bridge { addr, account }
    }

    /// Carries one client connection: dials the broker, logs the socket in,
    /// then pipes.
    async fn carry(&self, send: SendStream, recv: RecvStream) -> Result<()> {
        let mut tcp = TcpStream::connect(self.addr)
            .await
            .with_context(|| format!("dialing {}", self.addr))?;
        login(&mut tcp, &self.account).await?;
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
        // The loop ends when the peer's connection does.
        while let Ok((send, recv)) = connection.accept_bi().await {
            let front = self.clone();
            tokio::spawn(async move {
                if let Err(e) = front.carry(send, recv).await {
                    tracing::warn!(error = %e, addr = %front.addr, "the log front failed");
                }
            });
        }
        Ok(())
    }
}

/// Authenticates `tcp` as `account`, in the broker's own framing: the login
/// command, then its answer read off and discarded — the client behind this
/// socket issues commands, never a login of its own.
async fn login(tcp: &mut TcpStream, account: &Account) -> Result<()> {
    let command = LoginUserRequest {
        username: WireName::new(account.user.clone())
            .map_err(|e| anyhow::anyhow!("the broker's account names `{}`: {e}", account.user))?,
        password: account.credential.to_string(),
        version: Some(env!("CARGO_PKG_VERSION").to_string()),
        context: Some(String::new()),
    };
    tcp.write_all(&request(LOGIN_USER_CODE, &command.to_bytes()))
        .await
        .context("sending the broker's login")?;

    let mut header = [0u8; RESPONSE_HEADER_LENGTH];
    tcp.read_exact(&mut header)
        .await
        .context("reading the broker's login answer")?;
    let (status, length) = response_header(header);
    if status != 0 {
        bail!("the broker refused the login with status {status}");
    }
    // The identity the broker answers with belongs to this socket, not to the
    // client behind it: read it off so the pipe starts on a frame boundary.
    if length > 1 {
        let mut answer = vec![0u8; length as usize];
        tcp.read_exact(&mut answer)
            .await
            .context("reading the broker's identity answer")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The frame the broker reads first on every carried stream: the login
    /// command's code, and a payload naming the account.
    #[test]
    fn the_login_frame_carries_the_account() {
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
}
