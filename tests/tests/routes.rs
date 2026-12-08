//! A request from one component to another, on its own host and on another: each handler sees
//! its sender as the kernel names it.

use echo::{Echo, Said, Say};
use locket::{Client as _, Event as _, Interface, Package as _, Request as _};
use tests::{at, client, locket, prove, start, wasm};
use verify::proofs::Proof;
use verify::prover::Prove;

/// Returns what `echo` on `host` answers `caller` on `one`.
async fn said_on(host: &str) -> Said {
    let builder = client(
        locket(1, &["one", "two"]),
        "caller",
        &["one"],
        &[(Echo::NAME, Interface::Client)],
    )
    .component("echo", wasm("echo"), &[host]);
    let locket = start(builder).await;
    let caller = locket.host("one").native("caller");
    caller.send(Say("hi".into())).await.expect("echo answers")
}

#[tokio::test(start_paused = true)]
async fn a_handler_on_the_senders_host_sees_the_sending_component() {
    let said = said_on("one").await;
    assert_eq!(
        said,
        Said {
            text: "hi".into(),
            principal: at("caller", "one")
        }
    );
}

#[tokio::test(start_paused = true)]
async fn a_handler_on_another_host_sees_the_sending_component_on_its_host() {
    let said = said_on("two").await;
    assert_eq!(
        said,
        Said {
            text: "hi".into(),
            principal: at("caller", "one")
        }
    );
}

#[tokio::test(start_paused = true)]
async fn each_hop_names_its_own_sender() {
    let imports = [
        (Prove::PACKAGE, Interface::Client),
        (Proof::TOPIC, Interface::Reader),
    ];
    let builder = client(locket(1, &["one", "two"]), "asker", &["one"], &imports).component(
        "prover",
        wasm("prover"),
        &["two"],
    );
    let locket = start(builder).await;
    let asker = locket.host("one").native("asker");
    let proved = prove(&asker, "sha-chain", 100).await;

    let record = asker
        .get::<Proof>(&"sha-chain".into())
        .await
        .expect("the proofs read");
    let record = record.expect("a proof of `sha-chain`");
    assert_eq!(record.offset, proved.offset);
    assert_eq!(record.author, at("prover", "two"));
    let proof = record.value.expect("a proof, not a removal");
    assert_eq!(proof, tests::proof("sha-chain", 100, at("asker", "one")));
    assert_eq!(proof.transcript, proved.transcript);
}
