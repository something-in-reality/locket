//! `locket diff`: a deploy run in the simulation, from what was observed of a locket that is itself
//! a simulation here.

use std::assert_matches;
use std::path::PathBuf;

use schema::Name;
use schema::certificate::Certificate;
use schema::test::{CLOUD, GUEST, LAPTOP};
use tests::vendors::Vendor as _;
use tests::{
    Exit, HOSTS, Op, Refusal, Shown, Sim, Verb, deploy, diff, each_seed, installed, locket, newer,
};

/// A name of the zone that the canonical locket does not serve.
const NEW: &str = "new.example.org";

/// The app of the canonical locket.
const SITE: Name = Name::from_static("site");

/// Has the app `site` of `sim` also serve [`NEW`].
fn serve_new(sim: &Sim) {
    sim.configure(|locket| {
        let site = locket.apps.get_mut(&SITE).expect("the app");
        site.hostnames.push(NEW.parse().expect("a hostname"));
    });
}

/// Starts the canonical locket, and returns it once it runs and its app's name has a certificate, so
/// that a diff has everything to observe.
async fn running() -> Sim {
    let sim = Sim::new(locket()).await;
    sim.settled().await;
    sim.until(async || {
        let certificates = sim.table::<Certificate>().await;
        (!certificates.is_empty()).then_some(())
    })
    .await;
    sim
}

/// Runs `locket diff --expect` on `sim` with the expectations `text`.
async fn expecting(sim: &Sim, text: &str) -> Shown {
    sim.write("expected", text).await;
    sim.run(Verb::Diff {
        locket: None,
        expect: Some(PathBuf::from("locket/expected")),
        offline: false,
    })
    .await
}

/// Returns the systems that the hosts of `sim` activated or restarted into since they had done
/// `before` operations, each as a line of a diff.
fn switched(sim: &Sim, before: &[usize; 3]) -> Vec<String> {
    let each = HOSTS.into_iter().zip(before).flat_map(|(host, before)| {
        let ops = sim.host(&host).machine().ops().split_off(*before);
        let restarts = ops.contains(&Op::Rebooted);
        ops.into_iter().filter_map(move |op| match op {
            Op::Activated(system) => Some(format!("~ {host} switches to {system}, if")),
            Op::Installed(system) if restarts => {
                Some(format!("~ {host} restarts into {system}, if"))
            }
            _ => None,
        })
    });
    let mut each: Vec<String> = each.collect();
    each.sort();
    each
}

#[test]
fn the_hosts_do_what_the_diff_shows_and_the_plan_of_the_deploy_is_the_diffs() {
    each_seed(async || {
        let sim = running().await;
        serve_new(&sim);
        let restarted = sim.change(&GUEST);
        sim.nix().boot(&restarted.path, newer());
        sim.change(&LAPTOP);
        let before = HOSTS.map(|host| sim.host(&host).machine().ops().len());
        let diff = sim.run(diff()).await;
        assert_matches!(diff.exit, Ok(Exit::Converged), "{}", diff.text);
        assert!(!diff.text.contains("warning:"), "{}", diff.text);
        let deployed = sim.deploy().await;
        let marks = ['+', '-', '~', '±'];
        let changes = |text: &str| -> Vec<String> {
            let lines = text.lines().filter(|line| line.starts_with(marks));
            lines.map(str::to_owned).collect()
        };
        let (shown, planned) = (changes(&diff.text), changes(&deployed.text));
        assert_eq!(shown[..planned.len()], planned);
        let mut beyond: Vec<String> = (shown[planned.len()..].iter())
            .filter(|line| !line.contains("certificate"))
            .map(|line| {
                line.split_inclusive(", if")
                    .next()
                    .unwrap_or(line)
                    .to_owned()
            })
            .collect();
        beyond.sort();
        assert_eq!(beyond, switched(&sim, &before));
        assert!(beyond.contains(&format!("~ guest restarts into {}, if", restarted.path)));
        assert!(shown.contains(&format!("+ certificate for {NEW}, if the CA issues it")));
    });
}

// Cloudflare refuses an address at a name that has an alias, which no plan shows.
#[test]
fn a_diff_fails_where_a_vendor_refuses_a_change_that_it_planned() {
    each_seed(async || {
        let sim = running().await;
        serve_new(&sim);
        sim.cloudflare()
            .add("CNAME", NEW, "elsewhere.example.net", None);
        let diff = sim.run(diff()).await;
        assert_matches!(diff.exit, Ok(Exit::Failed));
        let refused = |shown: &Shown| {
            let mut lines = shown.text.lines();
            lines.any(|line| line.starts_with("error:") && line.contains("81053"))
        };
        assert!(refused(&diff), "{}", diff.text);
        let deployed = sim.run(deploy()).await;
        assert_matches!(deployed.exit, Ok(Exit::Failed));
        assert!(refused(&deployed), "{}", deployed.text);
    });
}

#[test]
fn a_diff_is_a_test_that_fails_where_an_expected_line_is_not_met() {
    each_seed(async || {
        let sim = running().await;
        serve_new(&sim);
        let met = format!(
            "# the new name\ncloudflare example.org: record {NEW}\ncertificate for {NEW}\n\
             component site\ncomponent edge\nnever cloud restarts\nand nothing else\n"
        );
        let shown = expecting(&sim, &met).await;
        assert_matches!(shown.exit, Ok(Exit::Converged), "{}", shown.text);
        let shown = expecting(&sim, "cloud restarts\n").await;
        assert_matches!(shown.exit, Ok(Exit::Failed));
        assert!(shown.text.contains("error: expected `cloud restarts`"));
    });
}

#[test]
fn a_change_is_expected_to_answer_a_request_as_the_built_app_answers_it() {
    each_seed(async || {
        let sim = running().await;
        serve_new(&sim);
        let answers = format!("get https://{NEW}/ is 200\n");
        let unbuilt = expecting(&sim, &answers).await;
        assert_matches!(unbuilt.exit, Ok(Exit::Failed));
        let noted = "note: `site` is not built on this machine";
        assert!(unbuilt.text.contains(noted), "{}", unbuilt.text);
        sim.built(&SITE);
        let built = expecting(&sim, &answers).await;
        assert_matches!(built.exit, Ok(Exit::Converged), "{}", built.text);
        assert!(!built.text.contains(noted), "{}", built.text);
    });
}

#[test]
fn an_offline_diff_shows_what_the_last_diff_did_and_contacts_nothing() {
    each_seed(async || {
        let offline = || Verb::Diff {
            locket: None,
            expect: None,
            offline: true,
        };
        let sim = running().await;
        serve_new(&sim);
        let unobserved = sim.run(offline()).await;
        assert_matches!(unobserved.exit, Err(Refusal::Unobserved));
        let online = sim.run(diff()).await;
        let requests = sim.cloudflare().requests.len();
        for host in HOSTS {
            sim.host(&host).stop().await;
        }
        let offline = sim.run(offline()).await;
        assert_eq!(sim.cloudflare().requests.len(), requests);
        assert_matches!(offline.exit, Ok(Exit::Converged), "{}", offline.text);
        assert_eq!(offline.text, online.text);
    });
}

#[test]
fn a_diff_says_that_it_assumes_a_silent_host_runs() {
    each_seed(async || {
        let sim = running().await;
        sim.host(&LAPTOP).stop().await;
        let diff = sim.run(diff()).await;
        assert_matches!(diff.exit, Ok(Exit::Converged), "{}", diff.text);
        let warned: Vec<&str> = (diff.text.lines())
            .filter(|line| line.starts_with("warning:"))
            .collect();
        let assumed = "warning: laptop did not respond: the diff assumes that it runs";
        assert_eq!(warned, [assumed]);
    });
}

// `cloud`, which a person installs here, does not run, so no deploy converges without it.
#[test]
fn a_first_deploy_that_waits_for_a_host_fails_in_the_diff() {
    each_seed(async || {
        let sim = Sim::builder(installed()).undeclared().start().await;
        sim.host(&CLOUD).stop().await;
        let diff = sim.run(diff()).await;
        assert_matches!(diff.exit, Ok(Exit::Failed), "{}", diff.text);
        assert_eq!(sim.cloudflare().writes(), []);
    });
}
