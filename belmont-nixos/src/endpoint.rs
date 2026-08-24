//! This host's mesh endpoint: bound under the credential's identity, and
//! closed to the endpoints the cluster's lock does not name.
//!
//! The lock is membership. Every `Deploy` carries the cluster's topology and
//! the topology names every host the lock holds, so the converge fold writes
//! the whole membership through the watch — the same one
//! [`crate::log::LogDialer`] reads the log hosts from. The refusal rides
//! iroh's `after_handshake` hook, which sits on the endpoint rather than
//! inside a handler, so it covers every ALPN this daemon routes and every one
//! a later cycle adds.
//!
//! A host whose fold has produced no topology holds no membership and admits
//! every peer. That window is what a cluster bootstraps through: the first
//! `Deploy` a cluster ever has is published to a log host that has folded
//! nothing and can name nobody. A fold that has run names every member, and a
//! host the lock has just gained is named by its own `Deploy`, which every
//! other host folds.

use anyhow::{Context, Result};
use identity::{EndpointId, SecretKey};
use iroh::Endpoint;
use iroh::endpoint::{AfterHandshakeOutcome, Connection, EndpointHooks, Side, VarInt, presets};
use protocol::Topology;
use tokio::sync::watch::Receiver;
use tracing::warn;

/// The connection close code a refused peer receives.
const REFUSED: VarInt = VarInt::from_u32(1);

/// The words that ride the close frame, so the refusal reads as itself in the
/// refused host's journal rather than as an outage.
const REFUSAL: &[u8] = b"the cluster's lock does not name this endpoint";

/// The cluster's membership, read at the moment a connection completes its
/// handshake.
#[derive(Debug)]
struct Membership {
    /// The cluster's newest topology, written by the converge fold; `None`
    /// until a `Deploy` names one.
    topology: Receiver<Option<Topology>>,
}

impl Membership {
    /// Returns whether `peer` reaches this host.
    ///
    /// A topology in hand is the whole cluster, so it decides. No topology is
    /// a host that has folded nothing, which admits every peer: the log host
    /// a cluster's first `Deploy` is published through is exactly a host in
    /// that state.
    fn admits(&self, peer: EndpointId) -> bool {
        match self.topology.borrow().as_ref() {
            Some(topology) => topology.member.contains(&peer),
            None => true,
        }
    }
}

impl EndpointHooks for Membership {
    async fn after_handshake(&self, connection: &Connection) -> AfterHandshakeOutcome {
        // The rule is inbound. A connection this host opened is one it dialled
        // at an address the newest `Deploy` carried, and any publisher writes
        // that record.
        if connection.side() == Side::Client {
            return AfterHandshakeOutcome::Accept;
        }
        let peer = connection.remote_id();
        if self.admits(peer) {
            return AfterHandshakeOutcome::Accept;
        }
        warn!(
            %peer,
            alpn = %String::from_utf8_lossy(connection.alpn()),
            "refused a connection the lock does not name"
        );
        AfterHandshakeOutcome::Reject {
            error_code: REFUSED,
            reason: REFUSAL.to_vec(),
        }
    }
}

/// Binds this host's endpoint at `port`, admitting the peers `topology` names.
///
/// The port is fixed so the firewall can name it. Local peers resolve over
/// mDNS where multicast exists; everything else uses the n0 defaults.
pub(crate) async fn bind(
    identity: SecretKey,
    port: u16,
    topology: Receiver<Option<Topology>>,
) -> Result<Endpoint> {
    let builder = || {
        Ok::<_, anyhow::Error>(
            Endpoint::builder(presets::N0)
                .secret_key(identity.clone())
                .hooks(Membership {
                    topology: topology.clone(),
                })
                .bind_addr((std::net::Ipv4Addr::UNSPECIFIED, port))?,
        )
    };
    match builder()?
        .address_lookup(iroh_mdns_address_lookup::MdnsAddressLookup::builder())
        .bind()
        .await
    {
        Ok(endpoint) => Ok(endpoint),
        Err(e) => {
            warn!(
                error = &e as &dyn std::error::Error,
                "mdns unavailable; no local discovery"
            );
            builder()?
                .bind()
                .await
                .context("binding this host's mesh endpoint")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use iroh::protocol::{AcceptError, ProtocolHandler, Router};
    use iroh::{EndpointAddr, RelayMode};
    use tokio::sync::watch;

    use super::*;

    const ALPN: &[u8] = b"test/membership";

    // Answers one byte per stream: reaching it is what a peer that got past
    // the hook can do, and what a refused one cannot.
    #[derive(Debug)]
    struct Echo;

    impl ProtocolHandler for Echo {
        async fn accept(&self, connection: Connection) -> Result<(), AcceptError> {
            while let Ok((mut send, _)) = connection.accept_bi().await {
                send.write_all(b"!").await.map_err(AcceptError::from_err)?;
                send.finish()?;
            }
            Ok(())
        }
    }

    // One host under the rule: a relayless loopback endpoint admitting
    // `members`, an echo handler behind it, and the sender that moves them.
    struct Host {
        endpoint: Endpoint,
        router: Router,
        topology: watch::Sender<Option<Topology>>,
    }

    // Returns a host admitting `members`, or every peer where it is `None`.
    async fn host(members: Option<Vec<EndpointId>>) -> Host {
        let (sender, topology) = watch::channel(members.map(|member| Topology {
            member,
            ..Topology::default()
        }));
        let endpoint = Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .hooks(Membership { topology })
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .expect("a loopback socket")
            .bind()
            .await
            .expect("an endpoint");
        let router = Router::builder(endpoint.clone()).accept(ALPN, Echo).spawn();
        Host {
            endpoint,
            router,
            topology: sender,
        }
    }

    // Returns a relayless loopback endpoint that dials, admitting anyone.
    async fn peer() -> Endpoint {
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .bind_addr((Ipv4Addr::LOCALHOST, 0))
            .expect("a loopback socket")
            .bind()
            .await
            .expect("an endpoint")
    }

    // Returns the address `endpoint` answers on.
    fn addr(endpoint: &Endpoint) -> EndpointAddr {
        EndpointAddr::new(endpoint.id()).with_ip_addr(endpoint.bound_sockets()[0])
    }

    // Returns what the handler behind `to` answered `from`, or the refusal
    // that stopped it reaching one.
    //
    // The hook runs after the handshake, so a refused connection is opened and
    // then closed: the words ride the close frame, and a stream on a closed
    // connection reports the connection rather than the reason.
    async fn reaches(from: &Endpoint, to: &Endpoint) -> Result<Vec<u8>, String> {
        let connection = from
            .connect(addr(to), ALPN)
            .await
            .map_err(|e| e.to_string())?;
        let answered = async {
            let (mut send, mut recv) = connection.open_bi().await.map_err(|e| e.to_string())?;
            send.write_all(b"?").await.map_err(|e| e.to_string())?;
            send.finish().map_err(|e| e.to_string())?;
            recv.read_to_end(1).await.map_err(|e| e.to_string())
        }
        .await;
        match connection.close_reason() {
            Some(closed) => Err(closed.to_string()),
            None => answered,
        }
    }

    // The bootstrap: a host that has never folded a Deploy holds no
    // membership and must still be reachable, or the cluster's first Deploy
    // can never be published and nothing after it can happen either.
    #[tokio::test]
    async fn a_host_that_has_folded_nothing_admits_every_peer() {
        let host = host(None).await;
        let stranger = peer().await;
        assert_eq!(reaches(&stranger, &host.endpoint).await, Ok(b"!".to_vec()));
        host.router.shutdown().await.expect("the router shuts down");
    }

    // The lock is membership: with a topology in hand the endpoint answers
    // only the peers it names, and the refusal reads as itself.
    #[tokio::test]
    async fn a_folded_topology_admits_its_members_and_refuses_the_rest() {
        let member = peer().await;
        let stranger = peer().await;
        let host = host(Some(vec![member.id()])).await;

        assert_eq!(reaches(&member, &host.endpoint).await, Ok(b"!".to_vec()));

        let refused = reaches(&stranger, &host.endpoint)
            .await
            .expect_err("the lock does not name this peer");
        assert!(
            refused.contains("does not name this endpoint"),
            "a refusal names itself: {refused}"
        );
        host.router.shutdown().await.expect("the router shuts down");
    }

    // The topology is read at the moment of use, so a host added to the lock
    // reaches the fleet as an ordinary deploy rather than at the next reboot.
    #[tokio::test]
    async fn a_newer_topology_admits_a_host_the_older_one_refused() {
        let joining = peer().await;
        let host = host(Some(Vec::new())).await;
        assert!(reaches(&joining, &host.endpoint).await.is_err());

        host.topology
            .send(Some(Topology {
                member: vec![joining.id()],
                ..Topology::default()
            }))
            .expect("the endpoint holds the watch");
        assert_eq!(reaches(&joining, &host.endpoint).await, Ok(b"!".to_vec()));
        host.router.shutdown().await.expect("the router shuts down");
    }

    // Removal is the only revocation the design has, so the refusal direction
    // is read at the moment of use exactly as the admission direction is: a
    // host the lock no longer names stops reaching this one on the Deploy that
    // carries the smaller member set, without a reboot and without a rebuild.
    #[tokio::test]
    async fn a_newer_topology_refuses_a_host_the_older_one_admitted() {
        let leaving = peer().await;
        let staying = peer().await;
        let host = host(Some(vec![leaving.id(), staying.id()])).await;
        assert_eq!(reaches(&leaving, &host.endpoint).await, Ok(b"!".to_vec()));

        host.topology
            .send(Some(Topology {
                member: vec![staying.id()],
                ..Topology::default()
            }))
            .expect("the endpoint holds the watch");
        let refused = reaches(&leaving, &host.endpoint)
            .await
            .expect_err("the lock no longer names this peer");
        assert!(
            refused.contains("does not name this endpoint"),
            "a refusal names itself: {refused}"
        );
        assert_eq!(reaches(&staying, &host.endpoint).await, Ok(b"!".to_vec()));
        host.router.shutdown().await.expect("the router shuts down");
    }

    // The rule is on connections this host accepts. A dial it makes is its own
    // decision, derived from the same fold, and a membership that has not
    // caught up must not stop it reaching the log.
    #[tokio::test]
    async fn a_dial_is_not_checked_against_the_membership() {
        let open = host(None).await;
        let dialing = host(Some(Vec::new())).await;
        assert_eq!(
            reaches(&dialing.endpoint, &open.endpoint).await,
            Ok(b"!".to_vec())
        );
        open.router.shutdown().await.expect("the router shuts down");
        dialing
            .router
            .shutdown()
            .await
            .expect("the router shuts down");
    }
}
