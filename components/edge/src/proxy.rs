//! The proxy for host software: HTTP `CONNECT` (RFC 9110 §9.3.6) and SOCKS5 `CONNECT` (RFC 1928,
//! without authentication) on a port of each host's loopback address, the setting [`PROXY`]. Its
//! first byte tells one from the other: SOCKS5 begins with its version, 5. A connection reaches
//! the internet from the nearest edge ([`exit`](locket::schema::edge::exit)), which resolves the
//! name there and refuses every local address. A module opts in by pointing its software at it.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use locket::schema::{Error, Result};
use locket::tcp::{Listener, Tcp};
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};
use wasip3::sockets::types::ErrorCode;

use crate::carry::{self, Target};
use crate::state;

/// The setting that holds the proxy's port.
pub const PROXY: &str = "proxy";

/// The version of SOCKS this proxy speaks.
const SOCKS: u8 = 5;

/// The longest head of a `CONNECT` request.
const LONGEST: usize = 8 * 1024;

/// Where a client of the proxy asks to connect: a DNS name or an address, and a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Destination {
    /// The name or the address.
    pub host: String,
    /// The port.
    pub port: u16,
}

/// Listens on `port` of the loopback address, and serves each client as a task of its own.
///
/// # Errors
///
/// Returns the error of `wasi:sockets` if the port cannot be listened on.
pub(crate) fn listen(port: u16) -> std::result::Result<(), ErrorCode> {
    let mut listener = Listener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))?;
    wit_bindgen::spawn_local(async move {
        while let Some(connection) = listener.accept().await {
            wit_bindgen::spawn_local(async move {
                if let Err(error) = serve(connection).await {
                    eprintln!("a connection of the proxy ended: {error}");
                }
            });
        }
    });
    Ok(())
}

/// Serves one client: reads where it asks to connect, connects there from the nearest edge,
/// answers, and carries the connection.
async fn serve(mut connection: Tcp) -> Result<()> {
    let failed = |error: io::Error| Error::Retry(error.to_string());
    let first = connection.read_u8().await.map_err(failed)?;
    connection.unread(&[first]);
    let socks = first == SOCKS;
    let destination = if socks {
        socks_request(&mut connection).await
    } else {
        connect_request(&mut connection).await
    };
    let destination = match destination {
        Ok(destination) => destination,
        Err(refusal) => {
            reply(&mut connection, refusal, socks)
                .await
                .map_err(failed)?;
            return Err(Error::Reject(format!("{refusal:?}")));
        }
    };
    let served = state::served().ok_or_else(|| Error::Retry("no declaration yet".into()))?;
    let here = served.host.as_ref().map_or("", |host| host.as_str());
    let exit = locket::schema::edge::exit(&served.declaration, here).cloned();
    let target = Target::Internet(destination.host.clone(), destination.port);
    let opened = match exit {
        Some(exit) => carry::open(&exit, target, Vec::new()).await,
        None => Err(Error::Reject("the locket has no edge".into())),
    };
    match opened {
        Ok(opened) => {
            reply(&mut connection, Answer::Connected, socks)
                .await
                .map_err(failed)?;
            carry::join(connection, opened).await.map_err(failed)
        }
        Err(error) => {
            reply(&mut connection, Answer::Unreached, socks)
                .await
                .map_err(failed)?;
            Err(error)
        }
    }
}

/// Writes `answer` to `connection` and sends it at once: a client reads it before it writes more.
async fn reply(connection: &mut Tcp, answer: Answer, socks: bool) -> io::Result<()> {
    connection.write_all(&answer.answer(socks)).await?;
    connection.flush().await
}

/// The proxy's answer to a client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The connection is made.
    Connected,
    /// The destination did not answer, or is local.
    Unreached,
    /// The client asked for something other than a connection.
    Unsupported,
    /// The client offered no method of authentication the proxy accepts: none.
    Unauthenticated,
}

impl Answer {
    /// Returns the bytes of the answer: SOCKS5's reply if `socks`, and HTTP's status line
    /// otherwise.
    pub fn answer(self, socks: bool) -> Vec<u8> {
        if socks {
            let reply = match self {
                Answer::Connected => 0,
                Answer::Unreached => 5,
                Answer::Unsupported => 7,
                Answer::Unauthenticated => return vec![SOCKS, 0xff],
            };
            return vec![SOCKS, reply, 0, 1, 0, 0, 0, 0, 0, 0];
        }
        let status = match self {
            Answer::Connected => "200 Connection Established",
            Answer::Unreached => "502 Bad Gateway",
            Answer::Unsupported | Answer::Unauthenticated => "405 Method Not Allowed",
        };
        format!("HTTP/1.1 {status}\r\n\r\n").into_bytes()
    }
}

/// Reads a SOCKS5 greeting and `CONNECT` request from `io`, accepting no authentication, and
/// returns the destination.
///
/// # Errors
///
/// Returns the [`Answer`] that refuses the client.
pub async fn socks_request<T: AsyncRead + AsyncWrite + Unpin>(
    io: &mut T,
) -> std::result::Result<Destination, Answer> {
    let unsupported = |_: io::Error| Answer::Unsupported;
    let [version, count] = read_array(io).await.map_err(unsupported)?;
    let mut methods = vec![0; usize::from(count)];
    io.read_exact(&mut methods).await.map_err(unsupported)?;
    if version != SOCKS || !methods.contains(&0) {
        return Err(Answer::Unauthenticated);
    }
    io.write_all(&[SOCKS, 0]).await.map_err(unsupported)?;
    io.flush().await.map_err(unsupported)?;
    let [version, command, _, kind] = read_array(io).await.map_err(unsupported)?;
    if version != SOCKS || command != 1 {
        return Err(Answer::Unsupported);
    }
    let host = match kind {
        1 => Ipv4Addr::from(read_array::<_, 4>(io).await.map_err(unsupported)?).to_string(),
        4 => Ipv6Addr::from(read_array::<_, 16>(io).await.map_err(unsupported)?).to_string(),
        3 => {
            let length = io.read_u8().await.map_err(unsupported)?;
            let mut name = vec![0; usize::from(length)];
            io.read_exact(&mut name).await.map_err(unsupported)?;
            String::from_utf8(name).map_err(|_| Answer::Unsupported)?
        }
        _ => return Err(Answer::Unsupported),
    };
    let port = io.read_u16().await.map_err(unsupported)?;
    Ok(Destination { host, port })
}

/// Reads an HTTP `CONNECT` request's head from `io`, leaving whatever follows it unread, and
/// returns the destination of its authority.
///
/// # Errors
///
/// Returns [`Answer::Unsupported`] for any other request, or a head longer than 8 KiB.
pub async fn connect_request(io: &mut Tcp) -> std::result::Result<Destination, Answer> {
    let mut read = Vec::new();
    let mut chunk = vec![0; 1024];
    let end = loop {
        if let Some(end) = read.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        if read.len() > LONGEST {
            return Err(Answer::Unsupported);
        }
        let length = io.read(&mut chunk).await.map_err(|_| Answer::Unsupported)?;
        if length == 0 {
            return Err(Answer::Unsupported);
        }
        read.extend_from_slice(&chunk[..length]);
    };
    io.unread(&read[end..]);
    destination(&read[..end]).ok_or(Answer::Unsupported)
}

/// Returns the destination of `head`, an HTTP request's head, if it is a `CONNECT` request.
pub fn destination(head: &[u8]) -> Option<Destination> {
    let line = head.split(|&byte| byte == b'\r').next()?;
    let mut words = std::str::from_utf8(line).ok()?.split(' ');
    let (method, target) = (words.next()?, words.next()?);
    if method != "CONNECT" || !words.next()?.starts_with("HTTP/1.") {
        return None;
    }
    let authority: http::uri::Authority = target.parse().ok()?;
    let host = authority
        .host()
        .trim_start_matches('[')
        .trim_end_matches(']');
    Some(Destination {
        host: host.to_owned(),
        port: authority.port_u16()?,
    })
}

/// Reads `N` bytes from `io`.
async fn read_array<T: AsyncRead + Unpin, const N: usize>(io: &mut T) -> io::Result<[u8; N]> {
    let mut bytes = [0; N];
    io.read_exact(&mut bytes).await?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads a SOCKS5 request from `bytes`, and returns it with what the proxy wrote.
    fn socks(bytes: &[u8]) -> (std::result::Result<Destination, Answer>, Vec<u8>) {
        let (mut client, mut proxy) = tokio::io::duplex(1024);
        futures::executor::block_on(async {
            client.write_all(bytes).await.expect("written");
            let request = socks_request(&mut proxy).await;
            drop(proxy);
            let mut written = Vec::new();
            client.read_to_end(&mut written).await.expect("read");
            (request, written)
        })
    }

    #[test]
    fn a_socks_client_connects_to_a_name_or_an_address_without_authentication() {
        let named = [
            5, 1, 0, 5, 1, 0, 3, 11, b'e', b'x', b'a', b'm', b'p', b'l', b'e', b'.', b'o', b'r',
            b'g', 1, 187,
        ];
        let (request, written) = socks(&named);
        let expected = Destination {
            host: "example.org".to_owned(),
            port: 443,
        };
        assert_eq!(request, Ok(expected));
        assert_eq!(written, [5, 0]);
        let addressed = [5, 1, 0, 5, 1, 0, 1, 192, 0, 2, 1, 0, 25];
        let (request, _) = socks(&addressed);
        let expected = Destination {
            host: "192.0.2.1".to_owned(),
            port: 25,
        };
        assert_eq!(request, Ok(expected));
    }

    #[test]
    fn a_socks_client_is_refused_authentication_and_any_command_but_connect() {
        assert_eq!(socks(&[5, 1, 2]).0, Err(Answer::Unauthenticated));
        let bound = [5, 1, 0, 5, 2, 0, 1, 192, 0, 2, 1, 0, 25];
        assert_eq!(socks(&bound).0, Err(Answer::Unsupported));
    }

    #[test]
    fn an_http_client_connects_to_the_authority_of_its_connect_request() {
        let expected = Destination {
            host: "example.org".to_owned(),
            port: 443,
        };
        let head = b"CONNECT example.org:443 HTTP/1.1\r\nHost: example.org:443\r\n\r\n";
        assert_eq!(destination(head), Some(expected));
        let v6 = b"CONNECT [2001:db8::1]:22 HTTP/1.1\r\n\r\n";
        assert_eq!(
            destination(v6).map(|to| to.host),
            Some("2001:db8::1".to_owned())
        );
        assert_eq!(
            destination(b"GET http://example.org/ HTTP/1.1\r\n\r\n"),
            None
        );
        assert_eq!(destination(b"CONNECT example.org HTTP/1.1\r\n\r\n"), None);
    }

    #[test]
    fn an_answer_is_a_socks_reply_or_an_http_status_line() {
        assert_eq!(
            Answer::Connected.answer(true),
            [5, 0, 0, 1, 0, 0, 0, 0, 0, 0]
        );
        assert_eq!(Answer::Unauthenticated.answer(true), [5, 0xff]);
        assert_eq!(
            Answer::Unreached.answer(false),
            b"HTTP/1.1 502 Bad Gateway\r\n\r\n"
        );
    }
}
