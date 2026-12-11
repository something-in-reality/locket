//! A component reaches nothing outside its world: each import the kernel serves reaches only what
//! the component's grant names.

use std::collections::BTreeMap;
use std::path::Path;

use locket_test::{LOCKET, Sim};
use schema::declaration::{Grants, Mode, Sockets};
use schema::test::{CLOUD, GUEST, LAPTOP};

/// The directory the guest `bind` writes how each bind ended to, as `kernel/guests/bind` states.
const DATA: &str = "/data";

/// The TCP port the guest `bind` binds, as `kernel/guests/bind` states.
const PORT: u16 = 47391;

/// Starts the canonical locket with no component of the release.
async fn started() -> Sim {
    Sim::builder(LOCKET).release(&[]).start().await
}

#[tokio::test(start_paused = true)]
async fn a_socket_listens_only_on_granted_ports() {
    let sim = started().await;
    let stated = [
        (CLOUD, "listen", vec![PORT], vec![]),
        (GUEST, "loopback", vec![], vec![PORT]),
        (LAPTOP, "other", vec![PORT + 1], vec![]),
    ];
    let mut bound = Vec::new();
    for (host, name, listen, loopback) in stated {
        let filesystem = BTreeMap::from([(DATA.to_owned(), Mode::Write)]);
        let sockets = Sockets {
            listen,
            loopback,
            ..Sockets::default()
        };
        let grants = Grants {
            filesystem,
            sockets,
            ..Grants::default()
        };
        sim.place(
            name,
            "bind",
            std::slice::from_ref(&host),
            grants,
            BTreeMap::new(),
        )
        .await;
        let file = sim.until(async || sim.files(&host, DATA).remove(Path::new("bound")));
        bound.push(String::from_utf8(file.await).expect("the guest writes text"));
    }
    assert_eq!(
        bound,
        [
            "loopback bound\nany bound\n",
            "loopback bound\nany ErrorCode::AccessDenied\n",
            "loopback ErrorCode::AccessDenied\nany ErrorCode::AccessDenied\n",
        ]
    );
}
