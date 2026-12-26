//! Who answers whom, as the kernel of one host judges it: each component of its own host by what the host has, which is
//! its file or this program, and each of another host by the declaration.

use std::collections::BTreeSet;
use std::sync::Arc;

use schema::declaration::{self, Declaration, World, held};
use schema::{Caller, Interface, Name, Placement, native};
use tokio::sync::watch;

use crate::component::Components;
use crate::refused::Refused;

pub(crate) struct Routes {
    pub(crate) declaration: Arc<Declaration>,
    pub(crate) installed: Arc<Components>,
    /// The kernel's own.
    pub(crate) host: Name,
}

/// The [`Routes`] of a kernel as they change.
pub(crate) struct Watch {
    pub(crate) declaration: watch::Receiver<Option<Arc<Declaration>>>,
    pub(crate) installed: watch::Receiver<Arc<Components>>,
    pub(crate) host: Name,
}

impl Watch {
    /// Returns the routes of now, or `None` for want of a declaration.
    pub(crate) fn now(&mut self) -> Option<Routes> {
        let declaration = self.declaration.borrow_and_update().clone()?;
        Some(Routes {
            declaration,
            installed: self.installed.borrow_and_update().clone(),
            host: self.host.clone(),
        })
    }

    /// Returns once they are others than those of the last [`Watch::now`], or an error once the kernel is gone.
    pub(crate) async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        tokio::select! {
            changed = self.declaration.changed() => changed,
            changed = self.installed.changed() => changed,
        }
    }
}

/// A component and the host on which it answers.
pub(crate) type Target<'a> = (&'a Name, &'a Name);

impl Routes {
    /// Returns what the kernel runs: the components of its system, less any that the declaration places on other
    /// hosts alone, and none on a host that it does not list.
    pub(crate) fn running(&self) -> Components {
        let listed = self.declaration.hosts.contains_key(&self.host);
        let running = self.installed.iter();
        let running = running.filter(|(name, _)| listed && !self.elsewhere(name));
        running
            .map(|(name, it)| (name.clone(), it.clone()))
            .collect()
    }

    fn elsewhere(&self, component: &Name) -> bool {
        let declared = self.declaration.components.get(component);
        declared.is_some_and(|declared| !declared.runs_on(&self.host))
    }

    /// Returns the world of `component` on `host`, or `None` where it does not run.
    fn world(&self, component: &Name, host: &Name) -> Option<&World> {
        let declared = self.declaration.components.get(component);
        let declared = declared.filter(|declared| declared.runs_on(host));
        if *host != self.host {
            return declared.map(|declared| &declared.world);
        }
        if let Some(native) = native::world(component) {
            return declared.map(|_| native);
        }
        let installed = self.installed.get(component);
        let installed = installed.filter(|_| !self.elsewhere(component));
        installed.map(|installed| &installed.component.world)
    }

    /// Returns the host on which `component` answers the kernel: its own, if it runs there.
    pub(crate) fn host(&self, component: &Name) -> Option<&Name> {
        if self.runs(component, &self.host) {
            return Some(&self.host);
        }
        let hosts = &self.declaration.components.get(component)?.hosts;
        let another = hosts.iter().find(|host| **host != self.host);
        another.or(hosts.first())
    }

    /// Returns the one component that exports `interface`, and the host on which it answers the kernel.
    pub(crate) fn answering(&self, interface: &Interface) -> Option<Target<'_>> {
        let declared = &self.declaration.components;
        let components: BTreeSet<&Name> = declared.keys().chain(self.installed.keys()).collect();
        let mut exporters = components.into_iter().filter_map(|component| {
            let host = self.host(component)?;
            let world = self.world(component, host);
            // A component that the declaration places on the kernel's host before its system has it.
            let world = world.or_else(|| Some(&declared.get(component)?.world))?;
            world.exports(interface).then_some((component, host))
        });
        exporters.next().filter(|_| exporters.next().is_none())
    }

    /// Checks a call by `caller` of `interface` of the component `target`, on `host`.
    fn admits(
        &self,
        caller: &Caller,
        (target, host): Target<'_>,
        interface: &Interface,
    ) -> Result<(), Refused> {
        let denied = |refused| Refused::Denied {
            caller: caller.clone(),
            refused,
        };
        match caller {
            Caller::Holder => {
                return Err(denied(declaration::Refused::Unheld(interface.clone())));
            }
            Caller::Component(Placement { component, host }) => {
                let world = self.world(component, host);
                let world = world.ok_or_else(|| denied(declaration::Refused::Unplaced))?;
                if !world.imports(interface) {
                    return Err(denied(declaration::Refused::Unimported(interface.clone())));
                }
            }
            Caller::User { user, host } => {
                self.declaration.has(host, user).map_err(denied)?;
            }
        }
        (self.declaration.lets(caller, host, interface)).map_err(denied)?;
        match self.world(target, host) {
            Some(world) if world.exports(interface) => Ok(()),
            Some(_) => Err(denied(declaration::Refused::Unexported {
                target: target.clone(),
                interface: interface.clone(),
            })),
            None if self.declares(target, host) => Err(Refused::Uninstalled(target.clone())),
            None => Err(Refused::Elsewhere {
                component: target.clone(),
                host: host.clone(),
            }),
        }
    }

    pub(crate) fn runs(&self, component: &Name, host: &Name) -> bool {
        self.world(component, host).is_some()
    }

    fn declares(&self, component: &Name, host: &Name) -> bool {
        let declared = self.declaration.components.get(component);
        declared.is_some_and(|declared| declared.runs_on(host))
    }
}

/// Admits a call by `routes`. What the holder of the locket's key may call needs none.
pub(crate) fn admit(
    routes: Option<&Routes>,
    caller: &Caller,
    target: Target<'_>,
    interface: &Interface,
) -> Result<(), Refused> {
    if *caller == Caller::Holder && held(interface) {
        return Ok(());
    }
    let routes = routes.ok_or(Refused::Undeclared)?;
    routes.admits(caller, target, interface)
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use schema::declaration::Refused as Denied;
    use schema::interface::http::HANDLER;
    use schema::interface::{self, programs};
    use schema::native::{DATABASE, KERNEL, UNSAFE};
    use schema::test::names::{OTHER_USER, USER};
    use schema::test::{CLOUD, LAPTOP, SITE, VM, later_version};

    use super::*;
    use crate::fixture;

    /// Returns the routes of `host`, whose system has what `declaration` places on it.
    fn routes(declaration: Declaration, host: Name) -> Routes {
        let installed = declaration.runs(&host);
        let installed = installed.filter(|(name, _)| !native::is(name));
        let installed = installed.map(|(name, component)| {
            let installed = fixture::installed(name, component.world.clone());
            (name.clone(), installed)
        });
        Routes {
            installed: Arc::new(installed.collect()),
            declaration: Arc::new(declaration),
            host,
        }
    }

    fn component(component: Name, host: Name) -> Caller {
        Caller::Component(Placement { component, host })
    }

    #[test]
    fn a_component_calls_from_its_host_what_its_world_imports_of_what_exports_it() {
        let read = &interface::database::READ;
        let mut declaration = Declaration::default();
        let lacking = declaration.clone();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.world.imports.push(read.clone());
        for judge in [CLOUD, VM] {
            let calls = |declaration: &Declaration, caller: Caller, target: &Name| {
                let routes = routes(declaration.clone(), judge.clone());
                match admit(Some(&routes), &caller, (target, &CLOUD), read) {
                    Err(Refused::Denied { refused, .. }) => Err(refused),
                    other => {
                        assert_matches!(other, Ok(()));
                        Ok(())
                    }
                }
            };
            let caller = component(SITE, CLOUD);
            let lacks = Err(Denied::Unimported(read.clone()));
            assert_eq!(calls(&lacking, caller.clone(), &DATABASE), lacks);
            assert_eq!(calls(&declaration, caller.clone(), &DATABASE), Ok(()));
            let refused = calls(&declaration, caller, &KERNEL);
            assert_matches!(refused, Err(Denied::Unexported { target, .. }) if target == KERNEL);
            let absent = Name::from_static("absent");
            for (name, host) in [(SITE, LAPTOP), (absent, CLOUD)] {
                let refused = calls(&declaration, component(name, host), &DATABASE);
                assert_eq!(refused, Err(Denied::Unplaced));
            }
        }
    }

    #[test]
    fn a_kernel_judges_its_own_components_by_its_system_and_others_by_the_declaration() {
        let mut declaration = Declaration::default();
        let hosts = vec![CLOUD, VM];
        declaration
            .components
            .get_mut(&SITE)
            .expect("the app")
            .hosts = hosts;
        let user = schema::test::user();
        let calls =
            |routes: &Routes, host: &Name| admit(Some(routes), &user, (&SITE, host), &HANDLER);
        let mut routes = routes(declaration, CLOUD);
        assert_matches!(calls(&routes, &CLOUD), Ok(()));
        routes.installed = Arc::default();
        let refused = calls(&routes, &CLOUD).expect_err("the system has no `site`");
        assert_matches!(refused, Refused::Uninstalled(_));
        assert!(schema::Transient::is_transient(&refused));
        assert_matches!(calls(&routes, &VM), Ok(()));
        assert_matches!(calls(&routes, &LAPTOP), Err(Refused::Elsewhere { .. }));
        assert_eq!(routes.host(&SITE), Some(&VM));
    }

    #[test]
    fn a_kernel_judges_its_native_components_by_what_it_is_and_not_by_a_later_release() {
        let interfaces = [
            (UNSAFE, programs::UNSAFE),
            (KERNEL, interface::kernel::HOST),
            (DATABASE, interface::database::READ),
        ];
        let mut declaration = Declaration::default();
        for (native, _) in &interfaces {
            let native = declaration.components.get_mut(native);
            let exports = &mut native.expect("a native component").world.exports;
            *exports = exports.iter().map(later_version).collect();
        }
        let lacking = routes(declaration.clone(), CLOUD);
        let site = declaration.components.get_mut(&SITE).expect("the app");
        let imports = interfaces.iter().map(|(_, interface)| interface.clone());
        site.world.imports.extend(imports);
        let own = routes(declaration.clone(), CLOUD);
        let another = routes(declaration, VM);
        let caller = component(SITE, CLOUD);
        for (native, interface) in &interfaces {
            let calls =
                |routes, interface| admit(Some(routes), &caller, (native, &CLOUD), interface);
            assert_eq!(own.answering(interface), Some((native, &CLOUD)));
            assert_matches!(calls(&own, interface), Ok(()));
            for (routes, interface) in [
                (&lacking, interface),
                (&own, &later_version(interface)),
                (&another, interface),
            ] {
                assert_matches!(calls(routes, interface), Err(Refused::Denied { .. }));
            }
        }
        assert!(!another.runs(&DATABASE, &VM));
    }

    #[test]
    fn a_kernel_runs_what_its_system_has_but_what_the_declaration_places_on_other_hosts() {
        let names = |routes: &Routes| routes.running().into_keys().collect::<Vec<_>>();
        let mut routes = routes(Declaration::default(), CLOUD);
        assert!(names(&routes).contains(&SITE));
        let mut runs = |edit: fn(&mut Declaration)| {
            let mut declaration = Declaration::default();
            edit(&mut declaration);
            routes.declaration = Arc::new(declaration);
            names(&routes).contains(&SITE)
        };
        assert!(runs(|it| drop(it.components.remove(&SITE))));
        assert!(!runs(|it| it
            .components
            .get_mut(&SITE)
            .expect("the app")
            .hosts = vec![VM]));
        assert!(!runs(|it| drop(it.hosts.remove(&CLOUD))));
    }

    #[test]
    fn a_user_calls_what_is_exported_from_a_host_that_has_them() {
        let routes = routes(Declaration::default(), CLOUD);
        let calls = |name: &str, host: Name, target: &Name| {
            let caller = Caller::User {
                user: name.parse().expect("a user"),
                host,
            };
            let read = &interface::database::READ;
            admit(Some(&routes), &caller, (target, &CLOUD), read)
        };
        assert_matches!(calls(USER, LAPTOP, &DATABASE), Ok(()));
        for (name, host, target) in [
            (USER, LAPTOP, KERNEL),
            (OTHER_USER, LAPTOP, DATABASE),
            ("root", LAPTOP, DATABASE),
            (USER, CLOUD, DATABASE),
        ] {
            let refused = calls(name, host.clone(), &target);
            assert_matches!(refused, Err(Refused::Denied { .. }), "{name}@{host}");
        }
    }

    #[test]
    fn whoever_holds_the_lockets_key_logs_in_and_declares_and_calls_nothing_else() {
        let routes = routes(Declaration::default(), CLOUD);
        for routes in [Some(&routes), None] {
            let admits = |target: Name, interface: Interface| {
                admit(routes, &Caller::Holder, (&target, &CLOUD), &interface).is_ok()
            };
            assert!(admits(UNSAFE, programs::LOGIN));
            assert!(admits(KERNEL, interface::kernel::HOST));
            for (target, interface) in [
                (DATABASE, interface::database::READ),
                (DATABASE, interface::database::WRITE),
                (KERNEL, interface::kernel::DEPLOY),
                (UNSAFE, programs::UNSAFE),
                (KERNEL, interface::key::OPEN),
                (SITE, HANDLER),
            ] {
                assert!(!admits(target, interface.clone()), "{interface}");
            }
        }
    }

    #[test]
    fn a_request_is_served_on_the_senders_host_first() {
        let mut declaration = Declaration::default();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.hosts = vec![LAPTOP, CLOUD];
        for (from, serves) in [(LAPTOP, LAPTOP), (CLOUD, CLOUD), (VM, LAPTOP)] {
            let routes = routes(declaration.clone(), from);
            assert_eq!(routes.host(&SITE), Some(&serves));
            assert_eq!(routes.host(&Name::from_static("unplaced")), None);
        }
    }

    #[test]
    fn an_interface_that_two_components_export_is_answered_by_neither() {
        let greeter: Interface = "test:greeter/greeter@1.0.0".parse().expect("an interface");
        let mut declaration = Declaration::default();
        let site = declaration.components.get_mut(&SITE).expect("the app");
        site.world.exports.push(greeter.clone());
        let blog = site.clone();
        let one = routes(declaration.clone(), VM);
        assert_eq!(one.answering(&greeter), Some((&SITE, &CLOUD)));
        declaration
            .components
            .insert(Name::from_static("blog"), blog);
        assert_eq!(routes(declaration, VM).answering(&greeter), None);
    }
}
