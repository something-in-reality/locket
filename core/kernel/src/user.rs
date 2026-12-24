//! The calls that the programs of the host's users make: the kernel makes each as the user, for
//! whom it vouches by its host's key as it does for a component.

use net::Message;
use net::local::Incoming;
use schema::wire::Call;
use schema::{Result, UserName};

use crate::inner::{Inner, sender_on};
use crate::refused::Refused;
use crate::routes;
use crate::wire::Sender;

impl Inner {
    pub(crate) async fn answer(&self, user: UserName, incoming: Incoming) -> net::Result<()> {
        net::local::answer(incoming, |call| self.call(user, call)).await
    }

    /// Makes the call in `message` as `user`. This kernel and that of the component's host both
    /// check that the declaration gives the host the user.
    async fn call(&self, user: UserName, message: Message<Call>) -> Result<Message> {
        let Message { value: call, body } = message;
        let sender = Sender::User(user);
        let caller = sender_on(self.identity.host(), &sender);
        let routes = self.routes()?;
        let (target, host) = match &call.component {
            Some(target) => {
                let host = call.host.as_ref().or(routes.host(target));
                let host = host.ok_or_else(|| Refused::Unplaced(target.clone()))?;
                routes::admit(Some(&routes), &caller, (target, host), &call.interface)?;
                (target, host)
            }
            None => {
                let (target, host) = Inner::answering(&routes, &caller, &call.interface)?;
                (target, call.host.as_ref().unwrap_or(host))
            }
        };
        let head = self.head(sender, target.clone(), call.interface, &call.function);
        let message = Message {
            value: call.values,
            body,
        };
        self.send(head, host, message).await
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
    use schema::wire::Request;
    use schema::{Error, Request as _, native};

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
        let declared = (kernel.inner).declare(vec![Envelope::seal(&declaration, &locket)]);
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
            endpoint.call(peer, Message::from(request)).await.map(drop)
        };
        let stranger = EndpointId::from(root(1).child(&LOCKET).child(&LAPTOP).id());
        assert_matches!(sent(stranger, "user").await, Err(net::Error::Refused));
        let of = |host| EndpointId::from(locket.child(&host).id());
        let [laptop, cloud] = [LAPTOP, CLOUD].map(of);
        assert_matches!(sent(laptop, "user").await, Ok(()));
        for (id, user, refused) in [
            (laptop, "other-user", "`laptop` has no user `other-user`"),
            (cloud, "user", "`cloud` has no user `user`"),
        ] {
            let answer = sent(id, user).await;
            let Err(net::Error::Answered(Error::Reject(why))) = answer else {
                panic!("a refusal, not {answer:?}");
            };
            assert!(why.contains(refused), "{why}");
        }
    }
}
