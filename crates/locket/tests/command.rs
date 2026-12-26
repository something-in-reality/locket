//! The command, without a network.

#![expect(clippy::unwrap_used, reason = "a test panics if it fails")]

use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
};

fn locket(directory: &Path, arguments: &[&str], input: &str) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_locket"));
    command
        .args(arguments)
        .current_dir(directory)
        .env("XDG_CONFIG_HOME", directory)
        .env("USER", "bob");
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut process = command.spawn().unwrap();
    // The process can end without reading its input.
    drop(process.stdin.take().unwrap().write_all(input.as_bytes()));
    process.wait_with_output().unwrap()
}

fn text(bytes: &[u8]) -> &str {
    str::from_utf8(bytes).unwrap()
}

#[test]
fn the_root_key_is_restored_from_its_words() {
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let missing = locket(first.path(), &["secret", "seal", "a.secret"], "token");
    let file = first.path().join("locket/root.key");
    let expected = format!(
        "error: there is no root key: write your 24 words to `{}`, or make one with `locket key`\n",
        file.display()
    );
    assert_eq!((text(&missing.stderr), missing.status.code()), (expected.as_str(), Some(1)));

    let made = locket(first.path(), &["key"], "");
    assert!(text(&made.stderr).starts_with("made the root key "));
    assert_eq!(text(&made.stdout).split_whitespace().count(), 24);
    assert_eq!(fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
    let again = locket(first.path(), &["key"], "");
    assert_eq!((again.stdout, text(&again.stderr)), (made.stdout.clone(), ""));

    assert!(locket(first.path(), &["secret", "seal", "a.secret"], "token").status.success());
    fs::create_dir(second.path().join("locket")).unwrap();
    fs::write(second.path().join("locket/root.key"), &made.stdout).unwrap();
    let sealed = first.path().join("a.secret");
    let read = locket(second.path(), &["secret", "read", sealed.to_str().unwrap()], "");
    assert_eq!(text(&read.stdout), "token");
}

#[test]
fn the_help_names_every_command() {
    let directory = tempfile::tempdir().unwrap();
    let help = locket(directory.path(), &["--help"], "").stdout;
    let lines = text(&help).lines().filter(|line| line.starts_with("  ") && !line.contains("--"));
    let commands: Vec<_> = lines
        .map(|line| {
            let words = line.split_whitespace();
            words.take_while(|word| word.chars().all(char::is_lowercase)).collect::<Vec<_>>()
        })
        .collect();
    let expected = "new deploy diff update log run app-new secret-seal secret-read key";
    assert_eq!(
        commands.iter().map(|words| words.join("-")).collect::<Vec<_>>().join(" "),
        expected
    );
    for mut command in commands {
        command.push("--help");
        assert!(locket(directory.path(), &command, "").status.success(), "{command:?}");
    }
    assert_eq!(locket(directory.path(), &["help"], "").status.code(), Some(2));
}

#[test]
fn a_new_app_has_its_name() {
    let directory = tempfile::tempdir().unwrap();
    assert!(locket(directory.path(), &["app", "new", "blog"], "").status.success());
    for file in ["Cargo.toml", "Cargo.lock"] {
        let text = fs::read_to_string(directory.path().join("blog").join(file)).unwrap();
        assert!(text.contains("name = \"blog\"") && !text.contains("comments"), "{file}");
    }
    let wit = fs::read_to_string(directory.path().join("blog/wit/blog.wit")).unwrap();
    assert!(wit.contains("world blog {"));
    let again = locket(directory.path(), &["app", "new", "blog"], "");
    assert_eq!(text(&again.stderr), "error: `blog`: File exists (os error 17)\n");
}

#[test]
fn a_new_locket_has_this_machine_and_this_user() {
    let directory = tempfile::tempdir().unwrap();
    let new = locket(directory.path(), &["new", "home"], "");
    assert!(new.status.success(), "{}", text(&new.stderr));
    assert!(text(&new.stderr).starts_with("made the root key "));
    let read = |file: &str| fs::read_to_string(directory.path().join("home").join(file)).unwrap();
    assert!(read("users/bob.nix").contains("users.users.bob = {"));
    let flake = read("flake.nix");
    let host = flake.split_once("hosts.").unwrap().1.split_once(' ').unwrap().0;
    // Each host has its own disks.
    assert!(!read("modules/base.nix").contains("hardware"));
    assert!(read(&format!("modules/{host}/hardware.nix")).contains('{'));
    assert!(read(&format!("modules/{host}/default.nix")).contains("system.stateVersion = "));
    assert!(flake.contains("users = [ \"bob\" ];") && !flake.contains("laptop"));
    assert!(flake.contains(&format!("platform = \"{}-", std::env::consts::ARCH)));
    let version = env!("CARGO_PKG_VERSION").rsplit_once('.').unwrap().0;
    assert!(flake.contains(&format!("github:something-in-reality/locket/{version}\"")));
    assert!(directory.path().join("home/.git/index").exists());
}
