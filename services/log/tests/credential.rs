//! The three sides of the log, against a real broker: the host that runs it,
//! the seed-holder that dials it, and a member that is neither. Each derives
//! what it presents from a root it already holds, and this proof is where
//! they are held compatible.

use belmont_log::{At, Log, ROOT_USER, STREAM, credential, fixture::Broker};
use protocol::{HostRoot, Outcome, STATUS, Status};

/// The two roots a cluster's log involves: the log host's, which the broker's
/// account derives from, and a member's, which its own account derives from.
/// In a cluster both come from the seed; here they are just two roots, which
/// is exactly the point — the derivations never meet.
fn log_host() -> HostRoot {
    HostRoot::new([7u8; 32])
}

fn member_host() -> HostRoot {
    HostRoot::new([8u8; 32])
}

/// The broker as its own host provisions it: the root account is a leaf of
/// the log host's root, so the seed-holder — who reaches that root — is the
/// only other party that can open it as root.
async fn broker_and_root() -> (Broker, Log) {
    let broker = Broker::start_as(&credential::root(&log_host()));
    let root = Log::open(
        At::Local(broker.addr.to_string()),
        ROOT_USER,
        &credential::root(&log_host()),
    )
    .await
    .expect("the seed-holder opens the broker it provisioned");
    (broker, root)
}

/// The whole loop: the broker starts under its derived root, the seed-holder
/// dials it, gives a member the account its own root derives, and the member
/// — holding no seed and no file — reaches the log and appends to it.
#[tokio::test]
async fn a_member_reaches_the_log_on_its_own_derivation() {
    let (broker, root) = broker_and_root().await;

    root.ensure_member(
        &credential::user("dev-3"),
        &credential::member(&member_host()),
    )
    .await
    .expect("the seed-holder provisions the member");

    let member = Log::open(
        At::Local(broker.addr.to_string()),
        &credential::user("dev-3"),
        &credential::member(&member_host()),
    )
    .await
    .expect("the member opens the log as itself");

    let published = Status::of("dev-3", "/nix/store/0-toplevel", Outcome::Switched, "");
    member
        .publish(STATUS, &published)
        .await
        .expect("a member appends its own facts");
    let read = member.replay(STATUS).await.expect("and reads them back");
    assert_eq!(read.len(), 1);
    assert_eq!(read[0].decode::<Status>().unwrap(), published);
}

/// A member's reach stops at the cluster's own stream. The account the
/// seed-holder provisions is scoped to it, so a member appends and reads
/// there and has nothing at all on any other stream — and no stream,
/// including the durable log, is a member's to delete.
#[tokio::test]
async fn a_member_reaches_the_cluster_stream_and_no_other() {
    let (broker, root) = broker_and_root().await;
    root.create_stream("foreign")
        .await
        .expect("another tenant's stream, made by the broker's root");
    root.ensure_member(
        &credential::user("dev-3"),
        &credential::member(&member_host()),
    )
    .await
    .expect("the seed-holder provisions the member");

    let member = Log::open(
        At::Local(broker.addr.to_string()),
        &credential::user("dev-3"),
        &credential::member(&member_host()),
    )
    .await
    .expect("the member opens the log as itself");

    assert!(
        member.delete_stream("foreign").await.is_err(),
        "a member reaches no stream but the cluster's"
    );
    assert!(
        member.delete_stream(STREAM).await.is_err(),
        "the durable log is nobody's to delete but the broker's root"
    );
    assert!(
        member.create_stream("second").await.is_err(),
        "minting a stream is the broker's root's, not a member's"
    );

    // And the member still does its whole job on the stream it was given.
    member
        .publish(
            STATUS,
            &Status::of("dev-3", "/nix/store/0-toplevel", Outcome::Switched, ""),
        )
        .await
        .expect("a member appends its own facts");
    assert_eq!(
        member.replay(STATUS).await.expect("and reads them").len(),
        1
    );
    root.delete_stream("foreign")
        .await
        .expect("the root the member could not delete it as");
}

/// Provisioning tracks the current derivation: running it again replaces the
/// account, which is what makes `palm release` idempotent across a rotation.
#[tokio::test]
async fn provisioning_twice_leaves_one_working_account() {
    let (broker, root) = broker_and_root().await;
    for _ in 0..2 {
        root.ensure_member(
            &credential::user("dev-3"),
            &credential::member(&member_host()),
        )
        .await
        .expect("provisioning is idempotent");
    }
    Log::open(
        At::Local(broker.addr.to_string()),
        &credential::user("dev-3"),
        &credential::member(&member_host()),
    )
    .await
    .expect("the account the second run left is the one that works");
}

/// A host that was never provisioned holds no account, and a member's own
/// credential is not the broker's root — the two leaves are separate, and
/// the broker treats them as separate principals.
#[tokio::test]
async fn an_underived_credential_is_refused() {
    let (broker, _root) = broker_and_root().await;

    assert!(
        Log::open(
            At::Local(broker.addr.to_string()),
            &credential::user("never-provisioned"),
            &credential::member(&member_host()),
        )
        .await
        .is_err(),
        "a member the seed-holder never provisioned has no account"
    );

    assert!(
        Log::open(
            At::Local(broker.addr.to_string()),
            ROOT_USER,
            &credential::member(&log_host()),
        )
        .await
        .is_err(),
        "the member leaf is not the root leaf, even under one root"
    );
}
