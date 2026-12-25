//! Calls: how one by a user, a component or another host gets to the component that answers it, on this host or
//! another, and what ends it.
//!
//! A kernel vouches for its host's own users and components alone, by the host's key.

use std::sync::Arc;

use backon::BackoffBuilder as _;
use bytes::Bytes;
use futures::stream::{self, FuturesUnordered};
use futures::{Stream, StreamExt as _};
use identity::EndpointId;
use net::Body;
use net::local::Incoming;
use schema::controller::Look;
use schema::interface::http::{CLIENT as HTTP_CLIENT, HANDLER as HTTP_HANDLER};
use schema::kernel::Ping;
use schema::wire::Call;
use schema::{Caller, Error, Interface, Name, Placement, Request as _, Result, UserName, native};

use crate::inner::Inner;
use crate::native::{Called, Native};
use crate::own::CALLS;
use crate::refused::Refused;
use crate::routes::{self, Routes, Target};
use crate::wire::{self, Head, Sender};
use crate::{Message, web};

type Raw = Message<Vec<u8>>;

pub(crate) fn sender_on(host: &Name, sender: &Sender) -> Caller {
    let host = host.clone();
    match sender {
        Sender::Component(component) => Caller::Component(Placement {
            component: component.clone(),
            host,
        }),
        Sender::User(user) => Caller::User {
            user: user.clone(),
            host,
        },
    }
}

impl Inner {
    pub(crate) async fn answer(&self, user: UserName, incoming: Incoming) -> net::Result<()> {
        net::local::answer(incoming, |call| self.call(user, call)).await
    }

    /// Makes the call in `message` as `user`. This kernel and that of the component's host both
    /// check that the declaration gives the host the user.
    async fn call(&self, user: UserName, message: Message<Call>) -> Result<Message> {
        let Message { value: call, body } = message;
        let sender = Sender::User(user);
        let caller = sender_on(self.host(), &sender);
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
        let message = Message {
            value: call.values,
            body,
        };
        let target = (target, host);
        self.send(sender, target, &call.interface, &call.function, message)
            .await
    }

    fn host_of(&self, peer: EndpointId) -> Option<Name> {
        let declaration = self.declaration()?;
        let mut hosts = declaration.hosts.iter();
        let (host, _) = hosts.find(|(_, host)| EndpointId::from(host.id) == peer)?;
        Some(host.clone())
    }

    fn holder(&self, peer: EndpointId) -> bool {
        peer == EndpointId::from(self.common.identity.locket())
    }

    /// Returns whether the endpoint `peer` may connect. Any may to a kernel that has no
    /// declaration, to hand it one: a declaration proves itself.
    pub(crate) fn member(&self, peer: EndpointId) -> bool {
        self.declaration().is_none() || self.host_of(peer).is_some() || self.holder(peer)
    }

    /// Handles `request` from the endpoint `peer`. Its caller is its sender on the host that the
    /// declaration lists with the peer's key, so a host vouches for its own components and users
    /// alone.
    pub(crate) async fn inbound(
        &self,
        peer: EndpointId,
        request: Head,
        message: Raw,
    ) -> Result<Raw> {
        if self.declaration().is_none() && request.target == native::KERNEL {
            return crate::own::declare(self, request, &message);
        }
        let caller = self.caller(peer, &request.sender)?;
        self.deliver(caller, request, message).await
    }

    fn caller(&self, peer: EndpointId, sender: &Sender) -> Result<Caller, Refused> {
        match self.host_of(peer) {
            Some(host) => Ok(sender_on(&host, sender)),
            None if self.holder(peer) => Ok(Caller::Holder),
            None => Err(Refused::Stranger(peer)),
        }
    }

    /// Returns the component that answers `interface` for `caller`, and the host on which it does.
    pub(crate) fn answering<'a>(
        routes: &'a Routes,
        caller: &Caller,
        interface: &Interface,
    ) -> Result<Target<'a>, Refused> {
        let target = routes.answering(interface);
        let target = target.ok_or_else(|| Refused::Unanswered(interface.clone()))?;
        routes::admit(Some(routes), caller, target, interface)?;
        Ok(target)
    }

    /// Makes the call of `function` of `interface` of `component`, on `host`, by `sender` of this one.
    pub(crate) async fn send(
        &self,
        sender: Sender,
        (component, host): Target<'_>,
        interface: &Interface,
        function: &str,
        message: Raw,
    ) -> Result<Raw> {
        let request = self.head(sender, component.clone(), interface.clone(), function);
        if self.host() == host {
            let caller = sender_on(host, &request.sender);
            return self.deliver(caller, request, message).await;
        }
        let declaration = self.declared()?;
        let listed = declaration.hosts.get(host);
        let peer = listed.ok_or_else(|| Refused::Unknown(host.clone()))?.id;
        wire::call(&self.endpoint, (host, peer.into()), request, message).await
    }

    /// Returns once another host has answered the kernel, or at once if the declaration lists no
    /// other. It asks all of them at once, and again while none answers.
    pub(crate) async fn answered(&self) -> Result<()> {
        let mut waits = CALLS.build();
        loop {
            if self.is_stopped() {
                return Err(Refused::Stopped.into());
            }
            let declaration = self.declared()?;
            let hosts = declaration.hosts.iter();
            let others = hosts.filter(|(name, _)| self.host() != *name);
            let mut asked: FuturesUnordered<_> = others
                .map(|(_, host)| self.reaches(host.id.into()))
                .collect();
            if asked.is_empty() {
                return Ok(());
            }
            while let Some(answered) = asked.next().await {
                if answered {
                    return Ok(());
                }
            }
            tokio::time::sleep(waits.next().expect("the waits are without end")).await;
        }
    }

    /// Returns whether the kernel `peer` answers this one.
    async fn reaches(&self, peer: EndpointId) -> bool {
        let kernel = Sender::Component(native::KERNEL);
        let head = self.head(kernel, native::KERNEL, Ping::INTERFACE, Ping::FUNCTION);
        wire::answers(&self.endpoint, peer, head).await
    }

    /// Has the target of `request` handle it for as long as the declaration, and the target if it is
    /// native, admit it: the call, and the body of its answer, end once a new one does not.
    async fn deliver(&self, caller: Caller, request: Head, message: Raw) -> Result<Raw> {
        if self.is_stopped() {
            return Err(Refused::Stopped.into());
        }
        let (target, interface) = (request.target.clone(), request.interface.clone());
        let mut refused = Box::pin(refusal(
            self.watch_routes(),
            self.natives.get(&target).cloned(),
            caller.clone(),
            target,
            interface,
        ));
        let answer = tokio::select! {
            biased;
            refused = &mut refused => return Err(refused),
            answered = self.handle(caller, request, message) => answered?,
        };
        let refused = stream::once(refused).map(Err);
        Ok(Message {
            value: answer.value,
            body: until(answer.body, refused.boxed()).boxed(),
        })
    }

    async fn handle(&self, caller: Caller, request: Head, message: Raw) -> Result<Raw> {
        if let Some(native) = self.natives.get(&request.target) {
            let called = Called {
                caller,
                message,
                request,
            };
            return native.handle(called).await;
        }
        let jobs = self.jobs(&request.target, &request.interface)?;
        if request.interface == HTTP_HANDLER {
            return web::serve(&jobs, message).await;
        }
        let looks =
            request.function == Look::FUNCTION && request.interface.serves(&Look::INTERFACE);
        let answered = jobs.export(request.interface, request.function, message);
        let answered = answered.await;
        if !looks {
            return answered;
        }
        // What a controller would do is shown to whoever may deploy.
        let answer = match &answered {
            Ok(answer) => &answer.value[..],
            Err(Error::Retry(why) | Error::Reject(why)) => why.as_bytes(),
        };
        match self.common.opened.within(&request.target, answer) {
            Some(secret) => Err(Refused::holds("answer", &request.target, secret).into()),
            None => answered,
        }
    }

    fn head(&self, sender: Sender, target: Name, interface: Interface, function: &str) -> Head {
        Head {
            serial: self.serial(),
            sender,
            target,
            interface,
            function: function.to_owned(),
        }
    }

    /// Sends `request` of `caller`, a component, to the component that answers `wasi:http/client`, `proxy`, on
    /// this kernel.
    pub(crate) async fn fetch(
        &self,
        caller: &Caller,
        request: web::HttpRequest,
    ) -> Result<web::HttpResponse, wasmtime_wasi_http::Error> {
        use wasmtime_wasi_http::Error as HttpError;

        let routes = self.routes();
        let routes = routes.map_err(|_| HttpError::DestinationUnavailable)?;
        let target = Inner::answering(&routes, caller, &HTTP_CLIENT);
        let (target, _) = target.map_err(|_| HttpError::HttpRequestDenied)?;
        let jobs = (self.jobs(target, &HTTP_CLIENT))
            .map_err(|refused| HttpError::from(web::unreachable(&refused.into())))?;
        jobs.client(request).await
    }

    /// Returns the host to which a request for `app` goes: this kernel's, if it runs there, or the first
    /// that answers of those where it does.
    async fn serves(&self, routes: &Routes, app: &Name) -> Result<Name, Refused> {
        let chosen = routes.host(app);
        let chosen = chosen.ok_or_else(|| Refused::Unplaced(app.clone()))?;
        let declaration = &routes.declaration;
        let hosts = &declaration.components[app].hosts;
        if self.host() == chosen || hosts.len() == 1 {
            return Ok(chosen.clone());
        }
        let hosts = hosts.iter();
        let hosts = hosts.filter_map(|name| Some((name, declaration.hosts.get(name)?.id)));
        let mut asked: FuturesUnordered<_> = hosts
            .map(async |(name, id)| self.reaches(id.into()).await.then_some(name))
            .collect();
        while let Some(answered) = asked.next().await {
            if let Some(name) = answered {
                return Ok(name.clone());
            }
        }
        Ok(chosen.clone())
    }

    /// Sends `request` to the `wasi:http/handler` of the app that has its hostname as the kernel itself,
    /// on the host that [serves](Inner::serves) it.
    pub(crate) async fn app(&self, request: web::HttpRequest) -> Result<web::HttpResponse> {
        let routes = self.routes()?;
        let hostname = request.uri().host().unwrap_or_default();
        let app = routes.declaration.app(hostname);
        let app = app.ok_or_else(|| Refused::Unserved(hostname.to_owned()))?;
        let host = self.serves(&routes, app).await?;
        let kernel = Sender::Component(native::KERNEL);
        let request = web::message_of(request);
        let response = self
            .send(kernel, (app, &host), &HTTP_HANDLER, "handle", request)
            .await?;
        web::response_of(response)
    }
}

/// Returns why `caller` may not call `interface` of `target`, which is `native` if that is one, once the
/// routes of `watch` or the native component do not admit it.
async fn refusal(
    mut watch: routes::Watch,
    native: Option<Arc<dyn Native>>,
    caller: Caller,
    target: Name,
    interface: Interface,
) -> Error {
    loop {
        let routes = watch.now();
        let to = (&target, &watch.host);
        if let Err(refused) = routes::admit(routes.as_ref(), &caller, to, &interface) {
            return refused.into();
        }
        if let Some(Err(refused)) = native.as_ref().map(|it| it.admits(&caller, &interface)) {
            return refused;
        }
        if watch.changed().await.is_err() {
            return Refused::Stopped.into();
        }
    }
}

/// Returns `body` until `refused` has an item, which is then the last.
fn until(body: Body, refused: Body) -> impl Stream<Item = Result<Bytes>> {
    stream::unfold(Some((body, refused)), async |streams| {
        let (mut body, mut refused) = streams?;
        tokio::select! {
            biased;
            Some(refused) = refused.next() => Some((refused, None)),
            chunk = body.next() => Some((chunk?, Some((body, refused)))),
        }
    })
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
    use schema::{Error, native};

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
