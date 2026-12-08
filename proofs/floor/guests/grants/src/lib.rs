//! Paths read through `std::fs` over `wasi:filesystem`, and ports bound through `wasi:sockets`.

use wasip3::sockets::types::{IpAddressFamily, IpSocketAddress, Ipv4SocketAddress, TcpSocket};

wit_bindgen::generate!({ path: "wit", world: "floor:grants/guest" });

struct Grants;

export!(Grants);

impl Guest for Grants {
    async fn open(path: String) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|error| format!("{:?}", error.kind()))
    }

    async fn listen(port: u16) -> Result<(), String> {
        let socket = TcpSocket::create(IpAddressFamily::Ipv4).map_err(|code| format!("{code:?}"))?;
        let address = Ipv4SocketAddress {
            port,
            address: (127, 0, 0, 1),
        };
        socket
            .bind(IpSocketAddress::Ipv4(address))
            .map_err(|code| format!("{code:?}"))?;
        let accepted = socket.listen().map_err(|code| format!("{code:?}"))?;
        drop(accepted);
        Ok(())
    }
}
