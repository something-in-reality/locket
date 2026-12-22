//! The calls of the host's users: what a program of a user asks of its own host's kernel, which
//! calls on as the user.
//!
//! The kernel vouches for the user as it does for a component, by its host's key. It makes a call
//! only for a user that the declaration gives its host, of the component that users are connected to
//! for it, and the kernel of the component's host checks the same before it answers.

use std::sync::Arc;

use net::Message;
use schema::wire::Call;
use schema::{Error, Result, UserName};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::inner::{Inner, sender_at, undeclared};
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
    /// [`Error::Reject`] if the declaration does not connect the user for the call, or no host runs
    /// the component it is connected to.
    async fn call(&self, user: UserName, message: Message<Call>) -> Result<Message> {
        let Message {
            value: call,
            streams,
        } = message;
        let sender = Sender::User(user);
        let caller = sender_at(self.identity.site(), &sender)?;
        let declaration = self.declaration().ok_or_else(undeclared)?;
        let target = declaration.users.target(&call.interface);
        let target = target.ok_or_else(|| Refused::Unconnected {
            sender: sender.clone(),
            interface: call.interface.clone(),
        })?;
        let name = refused::name(&call.values);
        refused::admit(Some(&declaration), &caller, target, &call.interface, name)?;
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
    use std::collections::BTreeSet;

    use identity::EndpointId;
    use schema::connection::Connections;
    use schema::declaration::{Declaration, Envelope};
    use schema::test::{CLOUD, GUEST, LAPTOP, LOCKET, declaration, root};
    use schema::wire::{Answer, Request};
    use schema::{Caller, Name};

    use super::*;
    use crate::Kernel;
    use crate::native::tests::{ECHO, Echo, echo, native};

    /// The one name that users are connected to `echo` for.
    const NAME: &str = "hello";

    /// Returns the canonical declaration with `echo` on `guest`, to which users are connected for
    /// [`NAME`], and the user `alice` on the laptop.
    fn connected() -> Declaration {
        let mut declaration = declaration();
        declaration.components.insert(echo(), native(GUEST));
        let name = NAME.parse().expect("names");
        declaration.users = Connections::default().with(ECHO, echo(), [name]);
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users.insert(user("alice"));
        declaration
    }

    /// Returns the user `name`.
    fn user(name: &str) -> UserName {
        name.parse().expect("a user's name")
    }

    /// Returns the kernel of `host` on `network`, under the declaration [`connected`].
    async fn started(network: &net::Network, directory: &tempfile::TempDir, host: Name) -> Kernel {
        let directory = directory.path().join(host.as_str());
        let kernel =
            crate::fixture::host(network, &directory, host).native(echo(), |_| Echo::default());
        let kernel = kernel.start().await.expect("the kernel starts");
        let signed = Envelope::seal(&connected(), &root(0).child(&LOCKET));
        kernel.declare(signed).expect("the declaration applies");
        kernel
    }

    /// Returns what `echo` of `host` answers a program that runs as `name` on the host of
    /// `kernel`, whose call has the name `called`.
    async fn asked(kernel: &Kernel, name: &str, host: Option<Name>, called: &str) -> Answer {
        let (program, socket) = tokio::io::duplex(1 << 10);
        let answering = kernel.clone();
        let name = user(name);
        tokio::spawn(async move { answering.answer(name, socket).await });
        let call = Call {
            host,
            interface: ECHO,
            function: "ping".to_owned(),
            values: schema::encode(&called),
        };
        let answer = net::local::call(program, Message::from(schema::encode(&call))).await;
        schema::decode(&answer.expect("an answer").value).expect("an answer's postcard")
    }

    /// Returns whether `answer` is a refusal for good that says `reason`.
    fn refused(answer: &Answer, reason: &str) -> bool {
        matches!(answer, Err(Error::Reject(refused)) if refused.contains(reason))
    }

    #[tokio::test(start_paused = true)]
    async fn a_user_calls_what_the_declaration_connects_them_to_and_nothing_else() {
        let network = net::Network::new(0);
        let directory = tempfile::tempdir().expect("a directory");
        let laptop = started(&network, &directory, LAPTOP).await;
        let guest = started(&network, &directory, GUEST).await;
        for host in [Some(GUEST), None] {
            let answer = asked(&laptop, "alice", host, NAME).await;
            assert_eq!(answer, Ok(schema::encode(&NAME)));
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
        let other = asked(&laptop, "alice", None, "other").await;
        assert!(
            refused(&other, "is not connected to `echo` for `other`"),
            "{other:?}"
        );
        for name in ["bob", "root"] {
            let answer = asked(&laptop, name, None, NAME).await;
            let absent = format!("`laptop` has no user `{name}`");
            assert!(refused(&answer, &absent), "{answer:?}");
        }
        let elsewhere = asked(&guest, "alice", None, NAME).await;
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
                    serial: Some(connected().serial),
                    sender: Sender::User(user(sender)),
                    target: echo(),
                    interface: ECHO,
                    function: "ping".to_owned(),
                },
                values: schema::encode(&NAME),
            };
            let peer = EndpointId::from(locket.child(&GUEST).id());
            let message = Message::from(schema::encode(&request));
            let answer = endpoint.call(peer, message).await.expect("an answer");
            schema::decode::<Answer>(&answer.value).expect("an answer's postcard")
        };
        let laptop = EndpointId::from(locket.child(&LAPTOP).id());
        assert_eq!(sent(laptop, "alice").await, Ok(schema::encode(&NAME)));
        let bob = sent(laptop, "bob").await;
        assert!(refused(&bob, "`laptop` has no user `bob`"), "{bob:?}");
        let cloud = EndpointId::from(locket.child(&CLOUD).id());
        let alice = sent(cloud, "alice").await;
        assert!(refused(&alice, "`cloud` has no user `alice`"), "{alice:?}");
        let operator = sent(EndpointId::from(locket.id()), "alice").await;
        assert!(
            refused(&operator, "the operator's site has no user `alice`"),
            "{operator:?}"
        );
        let handled = &guest.native::<Echo>(&echo()).expect("registered").handled;
        assert_eq!(handled.lock().len(), 1);
    }
}
