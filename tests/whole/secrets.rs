//! A sealed file: as the hosts that read it change, and one that is not sealed as this release seals.

use std::collections::BTreeSet;

use seal::Sealed;

use crate::days::live;
use crate::files::{CLOUD, Files, LAPTOP, OTHER_USER, USER, VM};
use crate::guarantees::{Broken, changes_nothing};
use crate::life::Life;
use crate::nix::{PLACED, SECRET};
use crate::stories::{deploys, must};
use crate::world::Answer;

fn readers(life: &Life) -> Vec<String> {
    let sealed = Sealed::try_from(life.world.command.file(SECRET)).expect("a sealed file");
    sealed.readers().iter().map(ToString::to_string).collect()
}

/// Returns the files of a locket whose servers have no user.
fn servers() -> Files {
    let mut files = Files {
        secret: Some("the secret".to_owned()),
        ..Files::default()
    };
    for server in [VM, CLOUD] {
        files.host(server).users.clear();
    }
    files
}

#[test]
fn a_secret_is_sealed_again_for_its_new_readers_without_the_lockets_key() {
    live(servers(), async |life| {
        let guarantee = "a_secret_is_sealed_again_for_its_new_readers";
        let laptops = ["laptop", "laptop/nix-darwin"];
        let keyless = life.world.command.keyless();
        deploys(life, 0).await?;
        must(readers(life) == laptops, guarantee, readers(life))?;

        let lists = |files: &mut Files| {
            files.host(VM).users.insert(OTHER_USER.to_owned());
        };
        life.world.edit(lists).await;
        let diff = keyless.diff(LAPTOP).await;
        let named = diff.out.contains(&format!("{SECRET}: +reader vm/nixos"));
        must(named, guarantee, &diff)?;
        must(readers(life) == laptops, guarantee, "a diff writes a file")?;
        let sealed = keyless.seal_again(LAPTOP).await;
        must(sealed.err.contains(SECRET), guarantee, &sealed)?;
        let both = ["laptop", "laptop/nix-darwin", "vm", "vm/nixos"];
        must(readers(life) == both, guarantee, readers(life))?;
        let sealed = keyless.seal_again(LAPTOP).await;
        must(sealed.err.is_empty(), guarantee, &sealed)?;
        deploys(life, 0).await?;
        let placed = life.world.file(VM, &format!("/run/secrets/{PLACED}"));
        must(placed.as_deref() == Some("the secret"), guarantee, placed)?;

        let leaves = |files: &mut Files| files.host(VM).users.clear();
        life.world.edit(leaves).await;
        let diff = keyless.diff(LAPTOP).await;
        let told = diff
            .out
            .contains(&format!("vm may know what `{SECRET}` holds"));
        must(told, guarantee, &diff)?;
        deploys(life, 0).await?;
        must(readers(life) == laptops, guarantee, readers(life))
    });
}

#[test]
fn an_app_opens_the_secrets_that_the_files_give_it() {
    live(servers(), async |life| {
        let guarantee = "an_app_opens_the_secrets_that_the_files_give_it";
        deploys(life, 0).await?;
        let opened = async || life.world.get("notes", "/secret").await;
        let none = Answer::Ok(String::new());
        must(opened().await == none, guarantee, opened().await)?;
        let opens = |opens| {
            move |files: &mut Files| {
                files.apps.get_mut("notes").expect("the app").opens = opens;
            }
        };
        life.world.edit(opens(true)).await;
        deploys(life, 0).await?;
        let secret = Answer::Ok("the secret".to_owned());
        must(opened().await == secret, guarantee, opened().await)?;
        let with = ["cloud/notes", "laptop", "laptop/nix-darwin"];
        must(readers(life) == with, guarantee, readers(life))?;
        life.world.edit(opens(false)).await;
        deploys(life, 0).await?;
        must(opened().await == none, guarantee, opened().await)
    });
}

/// The file of a release up to 5.0, and an empty one.
const UNSEALED: [&[u8]; 2] = [
    b"\x00\x17\xe0\xce\x69\x75\xd0\xd4\x53\xf7\x68\x77\xed\xd7\xa6\x12\xe3\x75\x26\xa2\x4b\x40\xbc\xac\xa8",
    b"",
];

#[test]
fn a_file_that_was_not_sealed_again_is_refused_by_its_name_and_changes_nothing() {
    live(servers(), async |life| {
        let guarantee = "a_file_that_was_not_sealed_again_is_refused";
        let command = &life.world.command;
        deploys(life, 0).await?;
        let path = command.files.join(SECRET);
        let directory = tempfile::tempdir().expect("a directory");
        let first = directory.path().join("first");
        for unsealed in UNSEALED {
            std::fs::write(&path, unsealed).expect("it is written");
            let refused = async {
                let deployed = command.deploy(LAPTOP).await;
                let again = command.seal_again(LAPTOP).await;
                let written = command.credential(VM, &first).await;
                for ran in [&deployed, &again, &written] {
                    let named = ran
                        .err
                        .contains(&format!("`{SECRET}` is not a sealed file"));
                    let helps = ran.err.contains(&format!("locket seal {SECRET}"));
                    assert!(ran.code == 1 && named && helps, "{ran:?}");
                }
                deployed
            };
            let ran = changes_nothing(life, refused).await;
            ran.map_err(|why| Broken { guarantee, why })?;
            must(!first.exists(), guarantee, "first files are written")?;
            must(command.file(SECRET) == unsealed, guarantee, "it is written")?;
        }
        let sealed_again = command.seal(LAPTOP, SECRET, "the secret").await;
        must(sealed_again.code == 0, guarantee, &sealed_again)?;
        deploys(life, 0).await?;
        let read = command.read(USER, LAPTOP, SECRET).await;
        must(read.out == "the secret", guarantee, read)
    });
}

#[test]
fn the_first_files_of_every_host_have_the_same_declaration() {
    live(servers(), async |life| {
        let guarantee = "every_host_begins_with_the_same_declaration";
        let lists = |files: &mut Files| {
            files.host(VM).users.insert(OTHER_USER.to_owned());
        };
        life.world.edit(lists).await;
        let mut declared = BTreeSet::new();
        let mut sealed = Vec::new();
        for host in [VM, CLOUD, LAPTOP] {
            let (first, written) = life.world.first_files(host).await;
            let bytes = std::fs::read(first.join("declarations")).expect("a declaration");
            declared.insert(bytes);
            sealed.push(written.err.contains(&format!("Sealed {SECRET}")));
        }
        must(declared.len() == 1, guarantee, "they differ")?;
        must(sealed == [true, false, false], guarantee, sealed)
    });
}
