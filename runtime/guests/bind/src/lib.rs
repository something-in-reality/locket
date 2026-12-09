//! Exports `wasi:cli/run`: binds TCP port [`PORT`] on the loopback address, then on any address,
//! and writes a line for each to `/data/bound`: `loopback` or `any`, then `bound` or the error.

use wasip3::sockets::types::{IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, TcpSocket};

wasip3::cli::command::export!(Bind);

/// The port it binds.
const PORT: u16 = 47391;

struct Bind;

impl wasip3::exports::cli::run::Guest for Bind {
    async fn run() -> Result<(), ()> {
        let mut bound = String::new();
        for (name, address) in [("loopback", (127, 0, 0, 1)), ("any", (0, 0, 0, 0))] {
            let socket = TcpSocket::create(IpAddressFamily::Ipv4).map_err(drop)?;
            let local = IpSocketAddress::Ipv4(Ipv4SocketAddress {
                port: PORT,
                address,
            });
            let ended = match socket.bind(local) {
                Ok(()) => "bound".to_owned(),
                Err(error) => format!("{error:?}"),
            };
            bound.push_str(&format!("{name} {ended}\n"));
        }
        std::fs::write("/data/bound", bound).map_err(drop)
    }
}
