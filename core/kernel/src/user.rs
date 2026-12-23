//! The calls that the programs of the host's users make: the kernel makes each as the user, for
//! whom it vouches by its host's key as it does for a component.

use std::sync::Arc;

use net::Message;
use schema::wire::Call;
use schema::{Error, Result, UserName, declaration};
use tokio::io::{AsyncRead, AsyncWrite};

use crate::inner::{Inner, sender_on, undeclared};
use crate::refused::{self, Refused};
use crate::wire::{Sender, encoded};

impl Inner {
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

    /// Makes the call in `message` as `user`. This kernel and that of the component's host both
    /// check that the declaration gives the host the user.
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
    use schema::declaration::Declaration;
    use schema::declaration::Envelope;
    use schema::kernel::Declared;
    use schema::test::{CLOUD, LAPTOP, LOCKET, VM, root};
    use schema::wire::{Answer, Request};
    use schema::{Request as _, native};

    use super::*;
    use crate::wire::Head;

    #[tokio::test(start_paused = true)]
    async fn a_host_vouches_for_no_user_but_those_the_declaration_gives_it() {
        let mut declaration = Declaration::default();
        let laptop = declaration.hosts.get_mut(&LAPTOP).expect("the laptop");
        laptop.users.insert("user".parse().expect("a user"));
        let network = net::Network::new(0);
        let directory = tempfile::tempdir().expect("a directory");
        let kernel = crate::fixture::host(&network, directory.path(), VM).start();
        let kernel = kernel.await.expect("the kernel starts");
        let locket = root(0).child(&LOCKET);
        let declared = kernel.declare(Envelope::seal(&declaration, &locket));
        declared.expect("the declaration applies");
        let sent = async |id: EndpointId, user: &str| {
            let request = Request {
                head: Head {
                    serial: Some(declaration.serial),
                    sender: Sender::User(user.parse().expect("a user")),
                    target: native::KERNEL,
                    interface: Declared::INTERFACE,
                    function: Declared::FUNCTION.to_owned(),
                },
                values: schema::encode(&Declared { after: None }),
            };
            let endpoint = network.endpoint(id, BTreeSet::new());
            let peer = EndpointId::from(locket.child(&VM).id());
            let answer = endpoint.call(peer, Message::from(schema::encode(&request)));
            let answer = answer
                .await
                .map(|answer| schema::decode::<Answer>(&answer.value));
            answer.map(|answer| answer.expect("an answer's postcard").map(drop))
        };
        let stranger = EndpointId::from(root(1).child(&LOCKET).child(&LAPTOP).id());
        assert_matches!(
            sent(stranger, "user").await,
            Err(net::Error::Refused { .. })
        );
        let of = |host| EndpointId::from(locket.child(&host).id());
        let [laptop, cloud] = [LAPTOP, CLOUD].map(of);
        assert_matches!(sent(laptop, "user").await, Ok(Ok(())));
        for (id, user, refused) in [
            (laptop, "other-user", "`laptop` has no user `other-user`"),
            (cloud, "user", "`cloud` has no user `user`"),
        ] {
            let answer = sent(id, user).await;
            assert_matches!(answer, Ok(Err(Error::Reject(why))) if why.contains(refused));
        }
    }
}
