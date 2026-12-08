//! Grants on the filesystem and sockets: a preopened directory, and the ports a grant listens on
//! through `WasiCtxBuilder::socket_addr_check`.

use std::net::TcpListener;

use floor::{Instance, State};
use wasmtime_wasi::sockets::SocketAddrUse;
use wasmtime_wasi::{FsPerms, WasiCtx};

/// The guest's instance with `directory` at `/data` and listening on `port` alone.
async fn grants(directory: &std::path::Path, port: u16) -> Instance<State> {
    let mut wasi = WasiCtx::builder();
    wasi.preopened_dir(directory, "/data", FsPerms::ReadOnly)
        .expect("the directory opens");
    // TCP is off until allowed; the check then scopes each address.
    wasi.allow_tcp(true);
    wasi.socket_addr_check(move |address, using| {
        let granted = match using {
            SocketAddrUse::TcpBind | SocketAddrUse::TcpListen => address.port() == port,
            SocketAddrUse::TcpAccept => true,
            _ => false,
        };
        Box::pin(async move { granted })
    });
    super::start("grants", super::state(wasi.build())).await
}

/// Returns a port no socket holds now.
fn free_port() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    listener.local_addr().expect("its address").port()
}

// A path inside the preopened directory is read; one outside it, by `..` or by its host path, is
// not.
#[tokio::test(flavor = "multi_thread")]
async fn a_path_outside_the_preopened_directory_is_not_opened() {
    let root = tempfile::tempdir().expect("a directory");
    let inside = root.path().join("inside");
    std::fs::create_dir(&inside).expect("the granted directory");
    std::fs::write(inside.join("granted.txt"), "granted").expect("a granted file");
    let outside = root.path().join("outside.txt");
    std::fs::write(&outside, "outside").expect("a file outside");

    let instance = grants(&inside, free_port()).await;
    let open = instance.func::<(String,), (Result<String, String>,)>("open").await.expect("`open`");
    let read = |path: String| instance.call_func(open, (path,));
    let (granted,) = read("/data/granted.txt".into()).await.expect("the guest answers");
    assert_eq!(granted.as_deref(), Ok("granted"));
    for path in ["/data/../outside.txt".to_owned(), outside.display().to_string()] {
        let (refused,) = read(path.clone()).await.expect("the guest answers");
        assert!(refused.is_err(), "`{path}` is not read: {refused:?}");
    }
}

// A guest whose grant listens on one port binds and listens on it, and is denied another.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_granted_port_is_bound() {
    let directory = tempfile::tempdir().expect("a directory");
    let (granted, other) = (free_port(), free_port());
    let instance = grants(directory.path(), granted).await;
    let listen = instance.func::<(u16,), (Result<(), String>,)>("listen").await.expect("`listen`");
    let (listened,) = instance.call_func(listen, (granted,)).await.expect("the guest answers");
    assert_eq!(listened, Ok(()));
    let (refused,) = instance.call_func(listen, (other,)).await.expect("the guest answers");
    assert!(
        matches!(&refused, Err(code) if code.contains("AccessDenied")),
        "{refused:?}"
    );
}
