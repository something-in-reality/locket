use identity::{Root, Seed};

use super::*;

/// Runs no program.
struct Spawned;

impl Spawn for Spawned {
    fn spawn(&self, _: &Path, _: &[String]) -> io::Result<Child> {
        Err(io::Error::from(io::ErrorKind::NotFound))
    }
}

// The configuration names the server's own files, root, publickey alone, and the client's
// `COLORTERM`.
#[test]
fn config_names_its_files() {
    let config = sshd_config(Path::new("/var/lib/locket/ssh"), true);
    for expected in [
        "HostKey \"/var/lib/locket/ssh/ssh_host_ed25519_key\"\n",
        "AuthorizedKeysFile \"/var/lib/locket/ssh/authorized_keys\"\n",
        "AuthenticationMethods publickey\n",
        "PermitRootLogin prohibit-password\n",
        "Subsystem sftp internal-sftp\n",
        "AcceptEnv COLORTERM\n",
        "UsePAM yes\n",
    ] {
        assert!(config.contains(expected), "{expected}: {config}");
    }
    assert!(!config.contains(" /etc/ssh"), "{config}");
}

// Run as a user, as on a Mac, sshd admits no root, without PAM, and quotes paths that hold a
// space.
#[test]
fn config_of_a_user_admits_no_root() {
    let directory = Path::new("/Users/dyl/Library/Application Support/locket/dev/ssh");
    let config = sshd_config(directory, false);
    for expected in [
        "HostKey \"/Users/dyl/Library/Application Support/locket/dev/ssh/ssh_host_ed25519_key\"\n",
        "PermitRootLogin no\n",
        "AuthenticationMethods publickey\n",
    ] {
        assert!(config.contains(expected), "{expected}: {config}");
    }
    assert!(!config.contains("UsePAM"), "{config}");
}

fn keys() -> Keys {
    let seed = Seed::<Root>::generate()
        .child(&"dev".parse().expect("a name"))
        .child(&"dev-3".parse().expect("a name"));
    Keys::from(&seed)
}

// The server writes the host key for root alone, and the authorized key and the configuration
// for every user to read.
#[test]
fn new_writes_the_files_sshd_reads() {
    let keys = keys();
    let state = tempfile::tempdir().expect("a directory");
    let directory = state.path().join("ssh");
    Server::new(&directory, &keys, Spawned).expect("a server");
    let mode = |name: &str| {
        let metadata = std::fs::metadata(directory.join(name)).expect("a file");
        metadata.permissions().mode() & 0o777
    };
    assert_eq!(
        (mode(HOST_KEY), mode(AUTHORIZED_KEYS), mode(CONFIG)),
        (0o600, 0o644, 0o644)
    );
    let authorized = std::fs::read_to_string(directory.join(AUTHORIZED_KEYS)).expect("a file");
    assert_eq!(
        authorized,
        format!("{}\n", keys.user_public().expect("a line"))
    );
    Server::new(&directory, &keys, Spawned).expect("the same files again");
}

// A server runs locket's sshd by its path in inetd mode on the directory's `sshd_config`.
#[test]
fn sshd_reads_the_directorys_config() {
    let state = tempfile::tempdir().expect("a directory");
    let directory = state.path().join("ssh");
    let server = Server::new(&directory, &keys(), Spawned).expect("a server");
    assert_eq!(crate::sshd(), program("sshd"));
    let config = directory.join(CONFIG).display().to_string();
    assert_eq!(server.arguments(), ["-i", "-e", "-f", config.as_str()]);
}
