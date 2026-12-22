//! The calls of the host's users: what a program of a user asks of its own host's kernel, which
//! calls on as the user.
//!
//! The kernel vouches for the user as it does for a component, by its host's key. It makes a call
//! only for a user that the declaration gives its host, of the component that answers the
//! interface, and the kernel of the component's host checks the same before it answers.

use std::sync::Arc;

use net::Message;
use schema::wire::Call;
use schema::{Error, Result, UserName, declaration};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::inner::{Inner, sender_on, undeclared};
use crate::refused::{self, Refused};
use crate::wire::{Sender, encoded};

impl Inner {
    /// Answers the call that arrives on `connection` as `user` ([`Kernel::answer`]).
    ///
    /// [`Kernel::answer`]: crate::Kernel::answer
    pub(crate) async fn answer<C>(&self, user: UserName, connection: C) -> net::Result<()>
    where
        C: AsyncRead + AsyncWrite + Send + Unpin + 'static,
    {
        let line = Arc::clone(self.lines.lock().entry(user.clone()).or_default());
        let answer = async |message: Message| {
            let call = message.try_map(|value| schema::decode::<Call>(&value));
            encoded(match call {
                Ok(call) => self.call(user, call).await,
                Err(error) => Err(Error::from(error)),
            })
        };
        line.answer(connection, answer).await
    }

    /// Makes the call in `message` as `user` of the kernel's host, and returns the answer.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Retry`] if the kernel has no declaration or the target is not reached, and
    /// [`Error::Reject`] if the declaration gives the host no such user, no one component answers
    /// the interface, or no host runs that component.
    async fn call(&self, user: UserName, message: Message<Call>) -> Result<Message> {
        let Message {
            value: call,
            streams,
        } = message;
        let sender = Sender::User(user);
        let caller = sender_on(self.identity.host(), &sender);
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let answering = || declaration::answering(&declaration.components, &call.interface);
        let target = call.component.as_ref().or_else(answering);
        let target = target.ok_or_else(|| Refused::Unanswered(call.interface.clone()))?;
        refused::admit(Some(&declaration), &caller, target, &call.interface)?;
        let host = match call.host {
            Some(host) => host,
            None => (declaration.host(target, self.identity.host()).cloned())
                .ok_or_else(|| Refused::Unplaced(target.clone()))?,
        };
        let head = self.head(sender, target.clone(), call.interface, &call.function);
        let message = Message {
            value: call.values,
            streams,
        };
        self.send(head, Some(&host), message).await
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;
    use std::collections::BTreeSet;

    use identity::EndpointId;
    use schema::declaration::{Declaration, Envelope};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, root};
    use schema::wire::{Answer, Request};
    use schema::{Caller, Interface, Name};

    use super::*;
    use crate::Kernel;
    use crate::native::tests::{ECHO, Echo, echo, native};

    /// What a call to `echo` holds, and its answer.
    const SAID: &str = "hello";

    /// Returns the canonical declaration with `echo` on `guest`, and the user `alice` on the
    /// laptop.
    fn calling() -> Declaration {
        let mut declaration = declaration();
        declaration.components.insert(echo(), native(GUEST));
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users.insert(user("alice"));
        declaration
    }

    /// Returns the user `name`.
    fn user(name: &str) -> UserName {
        name.parse().expect("a user's name")
    }

    /// Returns the kernel of `host` on `network`, under the declaration [`calling`].
    async fn started(network: &net::Network, directory: &tempfile::TempDir, host: Name) -> Kernel {
        let directory = directory.path().join(host.as_str());
        let kernel =
            crate::fixture::host(network, &directory, host).native(echo(), |_| Echo::default());
        let kernel = kernel.start().await.expect("the kernel starts");
        let signed = Envelope::seal(&calling(), &root(0).child(&LOCKET));
        kernel.declare(signed).expect("the declaration applies");
        kernel
    }

    /// Returns what the component of `host` that answers `interface` answers a program that runs as
    /// `name` on the host of `kernel`.
    async fn asked(
        kernel: &Kernel,
        name: &str,
        host: Option<Name>,
        interface: Interface,
    ) -> Answer {
        let (program, socket) = tokio::io::duplex(1 << 10);
        let answering = kernel.clone();
        let name = user(name);
        tokio::spawn(async move { answering.answer(name, socket).await });
        let call = Call {
            component: None,
            host,
            interface,
            function: "ping".to_owned(),
            values: schema::encode(&SAID),
        };
        let answer = net::local::call(program, Message::from(schema::encode(&call))).await;
        schema::decode(&answer.expect("an answer").value).expect("an answer's postcard")
    }

    /// Returns whether `answer` is a refusal for good that says `reason`.
    fn refused(answer: &Answer, reason: &str) -> bool {
        matches!(answer, Err(Error::Reject(refused)) if refused.contains(reason))
    }

    #[tokio::test(start_paused = true)]
    async fn a_user_calls_what_a_component_exports_from_the_host_that_has_them() {
        let network = net::Network::new(0);
        let directory = tempfile::tempdir().expect("a directory");
        let laptop = started(&network, &directory, LAPTOP).await;
        let guest = started(&network, &directory, GUEST).await;
        for host in [Some(GUEST), None] {
            let answer = asked(&laptop, "alice", host, ECHO).await;
            assert_eq!(answer, Ok(schema::encode(&SAID)));
        }
        let handled = &guest.native::<Echo>(&echo()).expect("registered").handled;
        let alice = Caller::User {
            user: user("alice"),
            host: LAPTOP,
        };
        let from: Vec<Caller> = (handled.lock().drain(..))
            .map(|(from, _, _)| from)
            .collect();
        assert_eq!(from, [alice.clone(), alice]);
        let absent = Interface::from_static("test:absent/absent@1.0.0");
        let other = asked(&laptop, "alice", None, absent).await;
        assert!(
            refused(
                &other,
                "no one component exports `test:absent/absent@1.0.0`"
            ),
            "{other:?}"
        );
        for name in ["bob", "root"] {
            let answer = asked(&laptop, name, None, ECHO).await;
            let absent = format!("`laptop` has no user `{name}`");
            assert!(refused(&answer, &absent), "{answer:?}");
        }
        let elsewhere = asked(&guest, "alice", None, ECHO).await;
        assert!(
            refused(&elsewhere, "`guest` has no user `alice`"),
            "{elsewhere:?}"
        );
        assert!(handled.lock().is_empty());
    }

    // The laptop's kernel refuses the calls above before they leave it. A host whose kernel does
    // not is refused by the kernel of the component.
    #[tokio::test(start_paused = true)]
    async fn a_host_vouches_for_no_user_but_those_the_declaration_gives_it() {
        let network = net::Network::new(0);
        let directory = tempfile::tempdir().expect("a directory");
        let guest = started(&network, &directory, GUEST).await;
        let locket = root(0).child(&LOCKET);
        let sent = async |id: EndpointId, sender: &str| {
            let endpoint = network.endpoint(id, BTreeSet::new());
            endpoint.admit(|_: EndpointId| true);
            let request = Request {
                head: crate::wire::Head {
                    serial: Some(calling().serial),
                    sender: Sender::User(user(sender)),
                    target: echo(),
                    interface: ECHO,
                    function: "ping".to_owned(),
                },
                values: schema::encode(&SAID),
            };
            let peer = EndpointId::from(locket.child(&GUEST).id());
            let message = Message::from(schema::encode(&request));
            let answer = endpoint.call(peer, message).await?;
            let answer = schema::decode::<Answer>(&answer.value);
            Ok(answer.expect("an answer's postcard"))
        };
        let stranger = EndpointId::from(root(1).child(&LOCKET).child(&LAPTOP).id());
        let refused_at_once = sent(stranger, "alice").await;
        assert_matches!(refused_at_once, Err(net::Error::Refused { .. }));
        let sent = async |id, sender| sent(id, sender).await.expect("an answer");
        let laptop = EndpointId::from(locket.child(&LAPTOP).id());
        assert_eq!(sent(laptop, "alice").await, Ok(schema::encode(&SAID)));
        let bob = sent(laptop, "bob").await;
        assert!(refused(&bob, "`laptop` has no user `bob`"), "{bob:?}");
        let cloud = EndpointId::from(locket.child(&CLOUD).id());
        let alice = sent(cloud, "alice").await;
        assert!(refused(&alice, "`cloud` has no user `alice`"), "{alice:?}");
        let holder = sent(EndpointId::from(locket.id()), "alice").await;
        assert!(
            refused(&holder, "permission denied to locket-key"),
            "{holder:?}"
        );
        let handled = &guest.native::<Echo>(&echo()).expect("registered").handled;
        assert_eq!(handled.lock().len(), 1);
    }
}
