//! The proxy for host software: HTTP `CONNECT` (RFC 9110 §9.3.6) and SOCKS5 `CONNECT` (RFC 1928)
//! on a port of each host's loopback address, the setting [`PROXY`]. Its first byte tells one from
//! the other: SOCKS5 begins with its version, 5.
//!
//! A client is a unit of the host's software that `locket.egress` lists. It presents the unit's
//! name as its user and the unit's token as its password (`egress`): SOCKS5's
//! username and password (RFC 1929), or HTTP's `Proxy-Authorization: Basic` (RFC 7617). The proxy
//! refuses a client that is no unit of the host, and a destination the host does not list for the
//! unit. A connection reaches the internet from the nearest edge
//! ([`exit`](locket::schema::edge::exit)), which resolves the name there and refuses every local
//! address.
//!
//! The functions that read a client's messages ([`greeting`], [`credentials`], [`request`] and
//! [`connect`]) take the bytes received so far and keep no state: each returns `Ok(None)` while
//! the bytes are the start of its message, and the message and its length once they hold it.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use locket::schema::edge::Destination;
use locket::schema::{Name, Result};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use wasip3::sockets::types::ErrorCode;

use crate::carry::{self, Target};
use crate::refusal::Refusal;
use crate::state::{self, Served};
use crate::tcp::{Listener, Tcp};

/// The setting that holds the proxy's port.
pub const PROXY: &str = "proxy";

/// The version of SOCKS this proxy speaks.
const SOCKS: u8 = 5;

/// SOCKS5's method of username and password (RFC 1929), the one method the proxy accepts.
const PASSWORD: u8 = 2;

/// The version of RFC 1929's negotiation of a username and password.
const NEGOTIATION: u8 = 1;

/// The longest message of a client: a SOCKS5 message, or the head of an HTTP `CONNECT` request.
const LONGEST: usize = 8 * 1024;

/// The most fields the head of a `CONNECT` request has.
const FIELDS: usize = 32;

/// A message of a client, read: its value, and the number of bytes it took. `None` while the bytes
/// are only the start of the message.
pub type Read<T> = std::result::Result<Option<(T, usize)>, Answer>;

/// The user and password a client presents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    /// The user: a unit's name.
    pub user: String,
    /// The password: the unit's token.
    pub password: String,
}

/// An HTTP `CONNECT` request: its destination, and the credentials of its
/// `Proxy-Authorization` field, if it has one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connect {
    /// Where the client asks to connect.
    pub destination: Destination,
    /// The credentials it presents.
    pub credentials: Option<Credentials>,
}

/// The proxy's answer to a client that asked for a connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// The connection is made.
    Connected,
    /// The destination did not answer, or is local.
    Unreached,
    /// The client asked for something other than a connection, or sent what is not a request.
    Unsupported,
    /// The client offered no username and password.
    Unoffered,
    /// The client presented no credentials, or credentials of no unit of the host.
    Unauthenticated,
    /// The host does not list the destination for the client's unit.
    Forbidden,
}

impl Answer {
    /// Returns the answer as SOCKS5 replies to a request (RFC 1928 §6); for
    /// [`Answer::Unoffered`], as it answers a greeting with no method it accepts (§3); and for
    /// [`Answer::Unauthenticated`], as RFC 1929 answers a username and password.
    pub fn socks(self) -> Vec<u8> {
        let reply = match self {
            Answer::Connected => 0,
            Answer::Forbidden => 2,
            Answer::Unreached => 5,
            Answer::Unsupported => 7,
            Answer::Unoffered => return vec![SOCKS, 0xff],
            Answer::Unauthenticated => return vec![NEGOTIATION, 1],
        };
        vec![SOCKS, reply, 0, 1, 0, 0, 0, 0, 0, 0]
    }

    /// Returns the answer as HTTP's status line, with the `Proxy-Authenticate` field of
    /// `407 Proxy Authentication Required`.
    pub fn http(self) -> Vec<u8> {
        let status = match self {
            Answer::Connected => "200 Connection Established",
            Answer::Unreached => "502 Bad Gateway",
            Answer::Unsupported => "405 Method Not Allowed",
            Answer::Forbidden => "403 Forbidden",
            Answer::Unoffered | Answer::Unauthenticated => {
                return b"HTTP/1.1 407 Proxy Authentication Required\r\n\
                    Proxy-Authenticate: Basic realm=\"locket\"\r\n\r\n"
                    .to_vec();
            }
        };
        format!("HTTP/1.1 {status}\r\n\r\n").into_bytes()
    }
}

/// Reads a SOCKS5 greeting (RFC 1928 §3) and returns whether it offers a username and password.
///
/// # Errors
///
/// Returns [`Answer::Unsupported`] for a greeting of another version.
pub fn greeting(bytes: &[u8]) -> Read<bool> {
    let Some(&[version, count]) = bytes.first_chunk() else {
        return Ok(None);
    };
    if version != SOCKS {
        return Err(Answer::Unsupported);
    }
    let end = 2 + usize::from(count);
    let Some(methods) = bytes.get(2..end) else {
        return Ok(None);
    };
    Ok(Some((methods.contains(&PASSWORD), end)))
}

/// Reads RFC 1929's username and password.
///
/// # Errors
///
/// Returns [`Answer::Unauthenticated`] for a negotiation of another version, or a username or a
/// password that is not UTF-8.
pub fn credentials(bytes: &[u8]) -> Read<Credentials> {
    let Some(&[version, length]) = bytes.first_chunk() else {
        return Ok(None);
    };
    if version != NEGOTIATION {
        return Err(Answer::Unauthenticated);
    }
    let Some((user, rest)) = bytes[2..].split_at_checked(usize::from(length)) else {
        return Ok(None);
    };
    let Some((&length, rest)) = rest.split_first() else {
        return Ok(None);
    };
    let Some(password) = rest.get(..usize::from(length)) else {
        return Ok(None);
    };
    let text =
        |bytes: &[u8]| String::from_utf8(bytes.to_vec()).map_err(|_| Answer::Unauthenticated);
    let credentials = Credentials {
        user: text(user)?,
        password: text(password)?,
    };
    Ok(Some((credentials, 3 + user.len() + password.len())))
}

/// Reads a SOCKS5 request (RFC 1928 §4) and returns its destination.
///
/// # Errors
///
/// Returns [`Answer::Unsupported`] for a request of another version, a command other than
/// `CONNECT`, an address of an unknown type, or a name that is not UTF-8.
pub fn request(bytes: &[u8]) -> Read<Destination> {
    let Some(&[version, command, _, kind]) = bytes.first_chunk() else {
        return Ok(None);
    };
    if version != SOCKS || command != 1 {
        return Err(Answer::Unsupported);
    }
    let rest = &bytes[4..];
    let (host, rest) = match kind {
        1 => match rest.split_first_chunk::<4>() {
            Some((address, rest)) => (Ipv4Addr::from(*address).to_string(), rest),
            None => return Ok(None),
        },
        4 => match rest.split_first_chunk::<16>() {
            Some((address, rest)) => (Ipv6Addr::from(*address).to_string(), rest),
            None => return Ok(None),
        },
        3 => {
            let Some((&length, rest)) = rest.split_first() else {
                return Ok(None);
            };
            let Some((name, rest)) = rest.split_at_checked(usize::from(length)) else {
                return Ok(None);
            };
            let name = String::from_utf8(name.to_vec()).map_err(|_| Answer::Unsupported)?;
            (name, rest)
        }
        _ => return Err(Answer::Unsupported),
    };
    let Some(port) = rest.first_chunk() else {
        return Ok(None);
    };
    let used = bytes.len() - rest.len() + 2;
    Ok(Some((
        Destination::new(&host, u16::from_be_bytes(*port)),
        used,
    )))
}

/// Reads the head of an HTTP `CONNECT` request: the destination of its authority, and the
/// credentials of its `Proxy-Authorization` field.
///
/// # Errors
///
/// Returns [`Answer::Unsupported`] for a head that is not an HTTP/1 request's, a method other
/// than `CONNECT`, a target that is no destination, or more than 32 fields, and
/// [`Answer::Unauthenticated`] for a `Proxy-Authorization` field that is not `Basic` credentials.
pub fn connect(bytes: &[u8]) -> Read<Connect> {
    let mut fields = [httparse::EMPTY_HEADER; FIELDS];
    let mut head = httparse::Request::new(&mut fields);
    let used = match head.parse(bytes) {
        Ok(httparse::Status::Complete(used)) => used,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(_) => return Err(Answer::Unsupported),
    };
    if head.method != Some("CONNECT") {
        return Err(Answer::Unsupported);
    }
    let target = head.path.ok_or(Answer::Unsupported)?;
    let destination = target.parse().map_err(|_| Answer::Unsupported)?;
    let authorization =
        (head.headers.iter()).find(|field| field.name.eq_ignore_ascii_case("proxy-authorization"));
    let credentials = authorization.map(|field| basic(field.value)).transpose()?;
    let connect = Connect {
        destination,
        credentials,
    };
    Ok(Some((connect, used)))
}

/// Returns the credentials of `value`, a `Proxy-Authorization` field's: `Basic`, then the
/// base64 of the user, `:` and the password (RFC 7617).
fn basic(value: &[u8]) -> std::result::Result<Credentials, Answer> {
    let value = std::str::from_utf8(value).map_err(|_| Answer::Unauthenticated)?;
    let (scheme, encoded) = value
        .trim()
        .split_once(' ')
        .ok_or(Answer::Unauthenticated)?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return Err(Answer::Unauthenticated);
    }
    let decoded = STANDARD
        .decode(encoded.trim())
        .map_err(|_| Answer::Unauthenticated)?;
    let decoded = String::from_utf8(decoded).map_err(|_| Answer::Unauthenticated)?;
    let (user, password) = decoded.split_once(':').ok_or(Answer::Unauthenticated)?;
    Ok(Credentials {
        user: user.to_owned(),
        password: password.to_owned(),
    })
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
                    let report = locket::schema::Report::new(&error);
                    eprintln!("a client of the proxy is refused: {report}");
                }
            });
        }
    });
    Ok(())
}

/// Serves one client: reads where it asks to connect and the unit it authenticates as, connects
/// there from the nearest edge where the host lists the destination for the unit, answers, and
/// carries the connection.
///
/// # Errors
///
/// Returns the [`Refusal`] of the client, or the error of the connection.
async fn serve(mut connection: Tcp) -> Result<()> {
    let first = connection.read_u8().await.map_err(Refusal::Cut)?;
    let socks = first == SOCKS;
    let answer = |answer: Answer| if socks { answer.socks() } else { answer.http() };
    let mut read = vec![first];
    let served = state::served().ok_or(Refusal::Undeclared)?;
    let asked = match socks {
        true => socks_ask(&mut connection, &mut read, &served).await,
        false => http_ask(&mut connection, &mut read, &served).await,
    };
    let (unit, destination) = match asked {
        Ok(asked) => asked,
        Err((refused, refusal)) => {
            // A client that is gone is refused all the same.
            drop(reply(&mut connection, &answer(refused)).await);
            return Err(refusal.into());
        }
    };
    connection.unread(&read);
    let here = served.host.as_ref().map_or("", Name::as_str);
    let exit = locket::schema::edge::exit(&served.declaration, here).cloned();
    let target = Target::Internet(destination.host.clone(), destination.port);
    let opened = match exit {
        Some(exit) => carry::open(&exit, target, None).await,
        None => Err(Refusal::Edgeless.into()),
    };
    match opened {
        Ok(opened) => {
            let connected = reply(&mut connection, &answer(Answer::Connected)).await;
            connected.map_err(Refusal::Cut)?;
            Ok(carry::join(connection, opened)
                .await
                .map_err(Refusal::Cut)?)
        }
        Err(error) => {
            drop(reply(&mut connection, &answer(Answer::Unreached)).await);
            eprintln!("`{unit}` did not reach `{destination}`");
            Err(error)
        }
    }
}

/// What a client asked for, or the answer and the refusal that refuse it.
type Asked = std::result::Result<(Name, Destination), (Answer, Refusal)>;

/// Reads a SOCKS5 client's greeting, credentials and request from `connection`, after the bytes
/// of `read`, answering the greeting and the credentials. Returns the unit it authenticates as
/// and the destination it asks for, leaving in `read` the bytes received after its request.
async fn socks_ask(connection: &mut Tcp, read: &mut Vec<u8>, served: &Served) -> Asked {
    let cut = |error| (Answer::Unsupported, Refusal::Cut(error));
    let offered = receive(connection, read, greeting).await;
    if !offered.map_err(|answer| (answer, Refusal::Unsupported))? {
        return Err((Answer::Unoffered, Refusal::Uncredentialed));
    }
    reply(connection, &[SOCKS, PASSWORD]).await.map_err(cut)?;
    let presented = receive(connection, read, credentials).await;
    let presented = presented.map_err(|answer| (answer, Refusal::Uncredentialed))?;
    let unit = served
        .tokens
        .authenticate(Some(&presented))
        .map_err(|refusal| (Answer::Unauthenticated, refusal))?;
    reply(connection, &[NEGOTIATION, 0]).await.map_err(cut)?;
    let destination = receive(connection, read, request).await;
    let destination = destination.map_err(|answer| (answer, Refusal::Unsupported))?;
    let admitted = crate::egress::admit(served, &unit, &destination);
    admitted.map_err(|refusal| (Answer::Forbidden, refusal))?;
    Ok((unit, destination))
}

/// Reads an HTTP client's `CONNECT` request from `connection`, after the bytes of `read`. Returns
/// the unit it authenticates as and the destination it asks for, leaving in `read` the bytes
/// received after its head.
async fn http_ask(connection: &mut Tcp, read: &mut Vec<u8>, served: &Served) -> Asked {
    let asked = receive(connection, read, connect).await;
    let asked = asked.map_err(|answer| (answer, Refusal::Unsupported))?;
    let unit = served
        .tokens
        .authenticate(asked.credentials.as_ref())
        .map_err(|refusal| (Answer::Unauthenticated, refusal))?;
    let admitted = crate::egress::admit(served, &unit, &asked.destination);
    admitted.map_err(|refusal| (Answer::Forbidden, refusal))?;
    Ok((unit, asked.destination))
}

/// Reads from `connection` into `read` until `parse` reads a message from it, and returns the
/// message, leaving in `read` the bytes after it.
///
/// # Errors
///
/// Returns the answer of `parse`, and [`Answer::Unsupported`] where the connection ends or fails
/// first, or sends more than [`LONGEST`] bytes without a message.
async fn receive<T>(
    connection: &mut Tcp,
    read: &mut Vec<u8>,
    parse: fn(&[u8]) -> Read<T>,
) -> std::result::Result<T, Answer> {
    let mut chunk = [0; 1024];
    loop {
        if let Some((message, used)) = parse(read)? {
            read.drain(..used);
            return Ok(message);
        }
        if read.len() > LONGEST {
            return Err(Answer::Unsupported);
        }
        match connection.read(&mut chunk).await {
            Ok(0) | Err(_) => return Err(Answer::Unsupported),
            Ok(length) => read.extend_from_slice(&chunk[..length]),
        }
    }
}

/// Writes `answer` to `connection` and sends it at once: a client reads it before it writes more.
async fn reply(connection: &mut Tcp, answer: &[u8]) -> std::io::Result<()> {
    connection.write_all(answer).await?;
    connection.flush().await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Returns the bytes of RFC 1929's negotiation of `user` and `password`.
    fn negotiation(user: &str, password: &str) -> Vec<u8> {
        let mut bytes = vec![NEGOTIATION, u8::try_from(user.len()).expect("a short user")];
        bytes.extend_from_slice(user.as_bytes());
        bytes.push(u8::try_from(password.len()).expect("a short password"));
        bytes.extend_from_slice(password.as_bytes());
        bytes
    }

    /// Returns what `parse` reads from each prefix of `bytes`: nothing from each shorter one, and
    /// from `bytes` the message and its length.
    fn whole<T: std::fmt::Debug>(parse: fn(&[u8]) -> Read<T>, bytes: &[u8]) -> Option<(T, usize)> {
        for end in 0..bytes.len() {
            assert!(
                matches!(parse(&bytes[..end]), Ok(None)),
                "a prefix of {end} bytes"
            );
        }
        parse(bytes).expect("a message")
    }

    #[test]
    fn a_socks_client_is_asked_for_a_password_only_where_it_offers_one() {
        assert_eq!(whole(greeting, &[5, 2, 0, 2]), Some((true, 4)));
        assert_eq!(whole(greeting, &[5, 1, 0]), Some((false, 3)));
        assert_eq!(greeting(&[4, 1, 0]), Err(Answer::Unsupported));
    }

    #[test]
    fn a_socks_client_presents_a_unit_and_its_token() {
        let bytes = negotiation("stalwart", "0f1e");
        let expected = Credentials {
            user: "stalwart".to_owned(),
            password: "0f1e".to_owned(),
        };
        assert_eq!(whole(credentials, &bytes), Some((expected, bytes.len())));
        assert_eq!(credentials(&[2, 0, 0]), Err(Answer::Unauthenticated));
    }

    #[test]
    fn a_socks_client_connects_to_a_name_or_an_address() {
        let mut named = vec![5, 1, 0, 3, 14];
        named.extend_from_slice(b"api.github.com");
        named.extend_from_slice(&443_u16.to_be_bytes());
        let github = Destination::new("api.github.com", 443);
        assert_eq!(whole(request, &named), Some((github, named.len())));
        let addressed = [5, 1, 0, 1, 192, 0, 2, 1, 0, 25];
        let address = Destination::new("192.0.2.1", 25);
        assert_eq!(whole(request, &addressed), Some((address, 10)));
        let bound = [5, 2, 0, 1, 192, 0, 2, 1, 0, 25];
        assert_eq!(request(&bound), Err(Answer::Unsupported));
    }

    #[test]
    fn an_http_client_connects_to_the_authority_of_its_connect_request() {
        let head = b"CONNECT api.github.com:443 HTTP/1.1\r\n\
            Proxy-Authorization: Basic c3RhbHdhcnQ6MGYxZQ==\r\n\r\n";
        let asked = Connect {
            destination: Destination::new("api.github.com", 443),
            credentials: Some(Credentials {
                user: "stalwart".to_owned(),
                password: "0f1e".to_owned(),
            }),
        };
        assert_eq!(whole(connect, head), Some((asked, head.len())));
        let v6 = b"CONNECT [2001:db8::1]:22 HTTP/1.1\r\n\r\n";
        let (asked, _) = connect(v6).expect("a request").expect("a whole head");
        assert_eq!(asked.destination, Destination::new("2001:db8::1", 22));
        assert_eq!(asked.credentials, None);
    }

    #[test]
    fn an_http_client_is_refused_any_request_but_connect() {
        let get = b"GET http://example.org/ HTTP/1.1\r\n\r\n";
        assert_eq!(connect(get), Err(Answer::Unsupported));
        let portless = b"CONNECT example.org HTTP/1.1\r\n\r\n";
        assert_eq!(connect(portless), Err(Answer::Unsupported));
        let bearer = b"CONNECT example.org:443 HTTP/1.1\r\nProxy-Authorization: Bearer x\r\n\r\n";
        assert_eq!(connect(bearer), Err(Answer::Unauthenticated));
    }

    #[test]
    fn an_answer_is_a_socks_reply_or_an_http_status_line() {
        assert_eq!(Answer::Connected.socks(), [5, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
        assert_eq!(Answer::Forbidden.socks()[1], 2);
        assert_eq!(Answer::Unauthenticated.socks(), [1, 1]);
        assert_eq!(Answer::Forbidden.http(), b"HTTP/1.1 403 Forbidden\r\n\r\n");
        let required = Answer::Unauthenticated.http();
        assert!(required.starts_with(b"HTTP/1.1 407 Proxy Authentication Required\r\n"));
    }
}
