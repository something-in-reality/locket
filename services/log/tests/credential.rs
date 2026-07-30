//! The three sides of the log, against a real broker: the host that runs it,
//! the seed-holder that dials it, and a member that is neither. Each derives
//! what it presents from a root it already holds, and this proof is where
//! they are held compatible.

use belmont_log::{At, Log, ROOT_USER, STREAM, credential, fixture::Broker};
use protocol::{CLOSURE, DEPLOY, Deploy, HostRoot, Outcome, STATUS, Status};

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
        &[STATUS],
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
        &[STATUS],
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
            &[STATUS],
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

/// Re-provisioning updates in place: the account exists for the whole of it,
/// so a create that fails after a delete cannot leave a host with no account
/// at all — the failure mode of every release under delete-then-create. The
/// proof is that no moment of the second run has the member locked out.
#[tokio::test]
async fn re_provisioning_never_takes_the_account_away() {
    let (broker, root) = broker_and_root().await;
    let (user, secret) = (
        credential::user("dev-3"),
        credential::member(&member_host()),
    );
    let open = || Log::open(At::Local(broker.addr.to_string()), &user, &secret);
    root.ensure_member(
        &credential::user("dev-3"),
        &credential::member(&member_host()),
        &[STATUS],
    )
    .await
    .expect("the seed-holder provisions the member");
    let held = open().await.expect("the member opens the log as itself");

    // The grant is rewritten in place, so the connection the member already
    // holds keeps working and a fresh one still opens.
    root.ensure_member(
        &credential::user("dev-3"),
        &credential::member(&member_host()),
        &[STATUS, CLOSURE],
    )
    .await
    .expect("re-provisioning updates the account it found");
    held.publish(
        STATUS,
        &Status::of("dev-3", "/nix/store/0-toplevel", Outcome::Switched, ""),
    )
    .await
    .expect("the account the update left is the account the member had");
    open().await.expect("and a fresh open works too");

    // A rotated seed derives a credential the broker no longer answers to:
    // that account cannot be updated into the new one and is replaced, which
    // is the only path a delete rides on. What matters is the account the run
    // leaves behind.
    let rotated = credential::member(&HostRoot::new([11u8; 32]));
    root.ensure_member(&credential::user("dev-3"), &rotated, &[STATUS])
        .await
        .expect("a rotation replaces the account it cannot update");
    Log::open(
        At::Local(broker.addr.to_string()),
        &credential::user("dev-3"),
        &rotated,
    )
    .await
    .expect("the rotated credential is what the account now answers to");
}

/// A member appends only where its own duties publish. Every member reports
/// its status; the topics that carry the instructions — and the closure facts
/// under them — belong to whoever the lock places the services on. And no
/// member holds `manage_topics`, which iggy scopes to creation *and*
/// deletion: the topic every deploy is instructed on is not a member's to
/// retire.
#[tokio::test]
async fn a_member_appends_only_to_the_topics_it_publishes() {
    let (broker, root) = broker_and_root().await;
    // The platform's topics exist because the seed-holder made them: the
    // reporter is granted one of them and can make none.
    root.ensure_member(
        &credential::user("dev-3"),
        &credential::member(&member_host()),
        &[STATUS],
    )
    .await
    .expect("the seed-holder provisions the reporter");
    root.ensure_member(
        &credential::user("builder-1"),
        &credential::member(&HostRoot::new([9u8; 32])),
        &[STATUS, CLOSURE, DEPLOY],
    )
    .await
    .expect("the seed-holder provisions the builder");

    let reporter = Log::open(
        At::Local(broker.addr.to_string()),
        &credential::user("dev-3"),
        &credential::member(&member_host()),
    )
    .await
    .expect("the reporter opens the log as itself");
    let status = Status::of("dev-3", "/nix/store/0-toplevel", Outcome::Switched, "");
    reporter
        .publish(STATUS, &status)
        .await
        .expect("a member reports its own outcome");
    let instruction = Deploy {
        host: "dev-3".into(),
        closure: "/nix/store/0-toplevel".into(),
        revision: "r1".into(),
        topology: None,
    };
    assert!(
        reporter.publish(DEPLOY, &instruction).await.is_err(),
        "a member instructed itself"
    );
    assert!(
        reporter.delete_topic(DEPLOY).await.is_err(),
        "a member retired the topic every deploy is instructed on"
    );
    // And it still reads the whole plane: every member folds all of it.
    assert_eq!(
        reporter.replay(STATUS).await.expect("a member reads").len(),
        1
    );

    let builder = Log::open(
        At::Local(broker.addr.to_string()),
        &credential::user("builder-1"),
        &credential::member(&HostRoot::new([9u8; 32])),
    )
    .await
    .expect("the builder opens the log as itself");
    builder
        .publish(DEPLOY, &instruction)
        .await
        .expect("the builder instructs the hosts it built for");
    assert!(
        builder.delete_topic(DEPLOY).await.is_err(),
        "the builder retired the topic it publishes to"
    );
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
