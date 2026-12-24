//! One release of locket installs the next: the hosts run the one before, and the files lock this
//! one.
//!
//! The hosts begin with the components of the release before, whose directory `LOCKET_BEFORE` is,
//! and with a declaration of another format. Without it, two releases have the same components, and
//! differ in their format alone. What runs the components is this release's kernel in both, so the
//! gate sets it only where the two releases have the same `Declaration`. A declaration that nothing
//! here reads stands in for that of a release with another one.

use std::path::PathBuf;
use std::time::Duration;

use serde_json::Value;

use crate::days::{lived, with_each_seed};
use crate::files::{CLOUD, Files, Host, LAPTOP, SPARE, VM};
use crate::guarantees::{Broken, as_shown, but_a_loss, in_the_end, once_mended, the_first_two};
use crate::life::{LONG, Life};
use crate::nix::{NEXT, RELEASED};
use crate::stories::{deploys, must};
use crate::world::Over;

/// Lives `story` for each seed on hosts that run the release before.
fn before(story: impl AsyncFn(&Life) -> Result<(), Broken> + Sync) {
    before_with(&Files::default(), story);
}

/// Lives `story` for each seed on hosts that run the release before, which has deployed `files`.
fn before_with(files: &Files, story: impl AsyncFn(&Life) -> Result<(), Broken> + Sync) {
    let before = std::env::var_os("LOCKET_BEFORE").map(PathBuf::from);
    with_each_seed(|seed| {
        let story = async |life: &Life| {
            life.tell("the first files are deployed by the release before");
            life.world.deploy_first();
            the_first_two(life).await?;
            story(life).await
        };
        lived(seed, files.clone(), Over::Memory, before.as_deref(), story)
    });
}

/// Locks the next release of locket in `files`, which makes every host another system.
fn next(files: &mut Files) {
    for host in files.hosts.values_mut() {
        host.revision += NEXT * RELEASED;
    }
}

/// Checks what holds in the end on the release that the files lock.
async fn runs_the_next(life: &Life) -> Result<(), Broken> {
    once_mended(life).await?;
    as_shown(life).await?;
    in_the_end(life).await
}

#[test]
fn a_release_installs_the_next() {
    before(async |life| {
        let certificates = life.world.made().certificates;
        life.world.edit(next).await;
        deploys(life, 0).await?;
        let ordered = life.world.made().certificates - certificates;
        if ordered > 0 {
            return Err(Broken {
                guarantee: "a_certificate_is_kept",
                why: format!("{ordered} are ordered again"),
            });
        }
        runs_the_next(life).await
    });
}

#[test]
fn a_guest_that_the_release_before_made_stays_as_it_is_and_is_the_lockets() {
    let mut files = Files::default();
    files.hosts.insert(SPARE.to_owned(), Host::default());
    before_with(&files, async |life| {
        let guests = || life.world.hypervisor().guests();
        let made = guests();
        assert!(made.contains_key(SPARE), "the guest is made: {made:?}");
        life.world.edit(next).await;
        let diff = life.world.command.diff(LAPTOP).await;
        assert!(!diff.out.contains("machine spare"), "no change: {diff:?}");
        deploys(life, 0).await?;
        runs_the_next(life).await?;
        assert_eq!(guests(), made, "nothing is written");
        life.tell("the guest is not declared any more");
        life.world
            .edit(|files| drop(files.hosts.remove(SPARE)))
            .await;
        deploys(life, 0).await?;
        in_the_end(life).await
    });
}

#[test]
fn a_host_that_is_away_as_the_next_release_is_installed_follows() {
    for away in [VM, CLOUD] {
        before(async |life| {
            life.world.edit(next).await;
            life.world.stop(away).await;
            life.deploy(LAPTOP, Duration::from_secs(5 * 60)).await;
            life.pass(LONG).await;
            life.world.start(away).await;
            life.settle().await;
            if away == VM {
                // What it builds comes to it from the command.
                deploys(life, 0).await?;
            }
            runs_the_next(life).await
        });
    }
}

#[test]
fn the_power_goes_as_the_next_release_is_installed() {
    for host in [LAPTOP, VM, CLOUD] {
        before(async |life| {
            life.world.edit(next).await;
            let moment = Duration::from_secs(1 << (2 * (life.world.seed % 4)));
            life.deploy(VM, moment).await;
            life.world.cut_power(host, 40).await;
            life.pass(Duration::from_secs(5 * 60)).await;
            life.world.start(host).await;
            life.settle().await;
            life.pass(LONG).await;
            // What it was switching to may be what brought it down.
            let given_up = format!("nixos {host}: system: host restarted while it switched");
            if life.world.command.log(LAPTOP).await.out.contains(&given_up) {
                deploys(life, 0).await?;
            }
            runs_the_next(life).await
        });
    }
}

#[test]
fn a_host_that_fails_to_switch_to_the_next_release_goes_on_with_the_one_before() {
    for host in [LAPTOP, VM, CLOUD] {
        before(async |life| {
            life.world.edit(next).await;
            life.world.break_activation(host, true);
            deploys(life, 1).await?;
            life.pass(LONG).await;
            let seen = life.world.seen(host).and_then(|seen| seen.runs);
            if seen != Some(1) {
                return Err(Broken {
                    guarantee: "a_bad_deploy_is_undone",
                    why: format!("`{host}` runs {seen:?}"),
                });
            }
            life.world.break_activation(host, false);
            life.world
                .edit(|files| files.host(host).revision += 1)
                .await;
            deploys(life, 0).await?;
            runs_the_next(life).await
        });
    }
}

#[test]
fn another_release_of_locket_is_deployed_by_itself() {
    before(async |life| {
        let files = life.world.files();
        life.world.edit(next).await;
        life.world
            .edit(|files| drop(files.apps.remove("notes")))
            .await;
        let refused = life.world.command.deploy(LAPTOP).await;
        if refused.code != 1 || !refused.err.contains("and the apps differ too") {
            return Err(Broken {
                guarantee: "another_release_of_locket_is_deployed_by_itself",
                why: format!("{refused:?}"),
            });
        }
        life.world.edit(|it| *it = files).await;
        life.world.edit(next).await;
        deploys(life, 0).await?;
        runs_the_next(life).await
    });
}

#[test]
fn a_release_that_cannot_read_the_declaration_takes_the_lockets_key() {
    before(async |life| {
        life.world.deploy_unreadable();
        life.pass(Duration::from_secs(60)).await;
        life.world.edit(next).await;
        let refused = life.world.command.deploy(VM).await;
        let why = "another release of locket made deploy 3, so this one makes the hosts' keys again, \
                   which takes the locket's key";
        let says = refused.code == 1 && refused.err.contains(why);
        must(says, "a_deploy_without_the_lockets_key_says_why", refused)?;
        deploys(life, 0).await?;
        runs_the_next(life).await
    });
}

/// What 4.0.1 made in its own simulation, by the key of seed 0, from the files that [`after`] writes: the
/// machine `cloud` with a bucket for its backups, the guest `spare`, and the records. The bucket of `vm` is a
/// copy of that of `cloud`.
const MADE: &str = include_str!("made-by-4.0.1.json");

/// The buckets in it.
const OLD: [&str; 2] = ["acme-home-cloud-backups", "acme-home-vm-backups"];

/// Lives `story` in the world of `seed`, whose accounts hold `made`, which is also given to it.
fn after(seed: u64, made: &str, story: impl AsyncFn(&Life, &Value) -> Result<(), Broken>) {
    let mut files = Files::default();
    let text = "v=spf1 mx -all".to_owned();
    files.records.insert("mail.example.org".to_owned(), text);
    files.hosts.insert(SPARE.to_owned(), Host::default());
    let made: Value = serde_json::from_str(made).expect("JSON");
    let story = async |life: &Life| {
        life.tell("the accounts hold what 4.0.1 made");
        life.world.begin_with(&made).await;
        let held = life.world.held();
        life.deployed.borrow_mut().push(life.world.files());
        story(life, &held).await
    };
    if let Err(failure) = lived(seed, files, Over::Memory, None, story) {
        panic!("{failure}");
    }
}

/// The first deploy cannot show what would be lost, so it makes everything and lets no bucket go. The next one
/// makes nothing until each is named, which then stays as it is, without the locket's label.
#[test]
fn a_locket_of_the_same_name_and_key_has_what_4_0_1_made() {
    after(0, MADE, async |life, before| {
        let guarantee = "what_the_release_before_made_is_the_lockets";
        let command = &life.world.command;
        let loses_labels_of = |buckets: &[&str]| {
            let label = |bucket: &&str| {
                let at = format!("/google-cloud/buckets/{bucket}/labels/locket");
                let label = before.pointer(&at).expect("the label of 4.0.1");
                format!("{at}: {label} is null")
            };
            let lost: Vec<String> = buckets.iter().map(label).collect();
            let found = missing("", before, &life.world.held());
            must(found == lost, guarantee, found)?;
            let made = life.world.made();
            must(made.instances() == [CLOUD], guarantee, made)
        };

        life.world.deploy_unreadable();
        let first = command.deploy_losing(LAPTOP, &[]).await;
        // It ends with one of the refusals, and the log has each.
        must(
            first.code == 1 && first.out.contains(OLD[0]),
            guarantee,
            &first,
        )?;
        but_a_loss(life).await?;
        let log = command.log(LAPTOP).await.out;
        let refused =
            |old: &&str| log.contains(&format!("error: google-cloud acme: bucket {old}: "));
        must(OLD.iter().all(refused), guarantee, &log)?;
        loses_labels_of(&[])?;

        let held = life.world.held();
        let lost = OLD.map(|old| format!("bucket {old}"));
        let unnamed = command.deploy_losing(LAPTOP, &[]).await;
        let options = lost.each_ref().map(|lost| format!("--losing \"{lost}\""));
        let says = unnamed
            .err
            .contains(&format!("pass `{}` to lose them", options.join(" ")));
        must(unnamed.code == 1 && says, guarantee, unnamed)?;
        must(life.world.held() == held, guarantee, life.world.held())?;

        let lost = lost.each_ref().map(String::as_str);
        let named = command.deploy_losing(LAPTOP, &lost).await;
        must(named.code == 0, guarantee, named)?;
        loses_labels_of(&OLD)?;
        in_the_end(life).await
    });
}

/// It makes one machine of its own. The hostnames are the other's until somebody deletes its records.
#[test]
fn a_locket_of_another_name_leaves_what_4_0_1_made() {
    let made = MADE.replace("home", "before");
    after(1, &made, async |life, before| {
        let guarantee = "what_another_locket_made_stays";
        let first = life.world.command.deploy_losing(LAPTOP, &[]).await;
        let left = |held: Value| {
            let lost = missing("", before, &held);
            must(lost.is_empty(), guarantee, lost)
        };
        left(life.world.held())?;
        let names = ["notes", "relay"].map(|name| format!("{name}.example.org"));
        let refused = first.code == 1 && names.iter().all(|name| first.out.contains(name));
        must(refused, guarantee, &first)?;
        must(
            life.world.made().instances() == [CLOUD],
            guarantee,
            life.world.made(),
        )?;
        life.tell("the owner deletes the other locket's records");
        let cloudflare = &life.world.stand_ins().cloudflare;
        let theirs = before["cloudflare"].as_array().expect("the records");
        let handed: Vec<&Value> = theirs
            .iter()
            .filter(|it| names.iter().any(|name| it["name"] == **name))
            .collect();
        cloudflare.lock().records.retain(|it| !handed.contains(&it));
        deploys(life, 0).await?;
        let mut held = life.world.held();
        held["cloudflare"]
            .as_array_mut()
            .expect("the records")
            .extend(handed.into_iter().cloned());
        left(held)?;
        in_the_end(life).await
    });
}

/// Returns where `after` lacks a value of `before`, or has another.
fn missing(at: &str, before: &Value, after: &Value) -> Vec<String> {
    match (before, after) {
        (Value::Object(before), Value::Object(after)) => {
            let each = before.iter().flat_map(|(key, value)| {
                let at = format!("{at}/{key}");
                missing(&at, value, after.get(key).unwrap_or(&Value::Null))
            });
            each.collect()
        }
        (Value::Array(before), Value::Array(after)) => {
            let lost = before.iter().filter(|value| !after.contains(value));
            lost.map(|value| format!("{at}: {value}")).collect()
        }
        _ if before == after => Vec::new(),
        _ => vec![format!("{at}: {before} is {after}")],
    }
}
