//! Machines: one that the files configure is made from its platform's published image and joins the
//! locket, one that exists is kept, and one that they no longer configure is deleted.

use std::collections::BTreeMap;
use std::time::Duration;

use manifest::Locket;
use schema::test::{LAPTOP, LOCKET};
use serde_json::json;
use tests::{Guest, Sim, VM, configured, each_seed, guested};

/// Longer than a maker goes without a look at the machines that exist.
const LOOKED: Duration = Duration::from_secs(20 * 60);

/// Returns [`guested`], whose guest [`VM`] builds what the locket declares and keeps its events.
fn central() -> Locket {
    Locket {
        builder: Some(VM),
        database: Some(VM),
        ..guested()
    }
}

/// Returns the guest [`VM`] as the files configure it, with `labels`.
fn guest(labels: BTreeMap<String, String>) -> Guest {
    Guest {
        memory: Some(4 << 30),
        disk: Some(20 << 30),
        labels,
        running: true,
    }
}

/// Returns the label by which a guest of `sim` is the locket's.
fn label(sim: &Sim) -> BTreeMap<String, String> {
    let locket = schema::test::root(sim.seed()).child(&LOCKET);
    [("locket".to_owned(), locket.id().to_z32())].into()
}

#[test]
fn a_first_deploy_makes_the_guest_that_builds_and_keeps_every_event() {
    each_seed(async || {
        let sim = Sim::builder(central()).undeclared().start().await;
        sim.deploy().await;
        let guests = sim.host(&LAPTOP).hypervisor().guests();
        assert_eq!(guests, [(VM.to_string(), guest(label(&sim)))].into());
        let declared = sim.host(&VM).declaration();
        assert_eq!(declared.map(|declaration| declaration.serial), Some(1));
    });
}

// The guest that an older locket made has no label. The stand-in gives a guest it makes again another
// disk, so its host starts with no declaration.
#[test]
fn a_guest_that_exists_is_labelled_and_keeps_its_disk() {
    each_seed(async || {
        let sim = Sim::builder(central()).undeclared().start().await;
        let hypervisor = sim.host(&LAPTOP).hypervisor();
        hypervisor.define(VM.as_str(), guest(BTreeMap::new()));
        sim.host(&VM).start().await;
        let kept = sim.host(&VM).directories().root.join("persist/kept");
        std::fs::create_dir_all(kept.parent().expect("its directory")).expect("a directory");
        std::fs::write(&kept, "kept").expect("a file");
        sim.deploy().await;
        tokio::time::sleep(LOOKED).await;
        let guests = hypervisor.guests();
        assert_eq!(guests, [(VM.to_string(), guest(label(&sim)))].into());
        assert_eq!(std::fs::read(&kept).expect("the file"), b"kept");
    });
}

#[test]
fn a_guest_that_the_files_no_longer_configure_is_deleted() {
    each_seed(async || {
        let sim = Sim::builder(guested()).start().await;
        let hypervisor = sim.host(&LAPTOP).hypervisor();
        hypervisor.define("other", guest(BTreeMap::new()));
        sim.configure(|locket| {
            locket.hosts.remove(&VM);
        });
        sim.deploy().await;
        tokio::time::sleep(LOOKED).await;
        let guests: Vec<String> = hypervisor.guests().into_keys().collect();
        assert_eq!(guests, ["other"]);
    });
}

// A deletion that fails after it deletes a machine's instance leaves the machine's other resources: here
// the address of a host `old` that the files no longer configure.
#[test]
fn what_remains_of_a_machine_whose_instance_is_gone_is_deleted_without_a_deploy() {
    each_seed(async || {
        let sim = Sim::builder(configured("australia-southeast1-b"))
            .start()
            .await;
        let address = sim.google().resource("addresses", "test-cloud").cloned();
        let mut address = address.expect("the address of cloud's machine");
        address["name"] = json!("test-old");
        (sim.google().compute.entry("addresses".to_owned()))
            .or_default()
            .insert("test-old".to_owned(), address);
        tokio::time::sleep(LOOKED).await;
        assert_eq!(sim.google().resource("addresses", "test-old"), None);
        assert!(sim.google().resource("addresses", "test-cloud").is_some());
    });
}
