use identity::{Root, Seed};

use super::*;

// The configuration names the server's own files, root, publickey alone, and the client's
// `COLORTERM`.
#[test]
fn config_names_its_files() {
    let config = sshd_config(Path::new("/var/lib/locket/ssh"), true);
    let expected = [
        "HostKey \"/var/lib/locket/ssh/ssh_host_ed25519_key\"".to_owned(),
        "AuthorizedKeysFile \"/var/lib/locket/ssh/authorized_keys\"".to_owned(),
        "AuthenticationMethods publickey".to_owned(),
        "PasswordAuthentication no".to_owned(),
        "KbdInteractiveAuthentication no".to_owned(),
        "PermitRootLogin prohibit-password".to_owned(),
        format!("ModuliFile {OPENSSH}/etc/ssh/moduli"),
        "Subsystem sftp internal-sftp".to_owned(),
        "AcceptEnv COLORTERM".to_owned(),
        "PrintMotd no".to_owned(),
        "PrintLastLog no".to_owned(),
        "UsePAM yes".to_owned(),
    ];
    assert_eq!(config.lines().collect::<Vec<_>>(), expected);
}

// Run as a user, as on a Mac, sshd admits no root, without PAM, and quotes paths that hold a
// space.
#[test]
fn config_of_a_user_admits_no_root() {
    let directory = Path::new("/Users/dyl/Library/Application Support/locket/dev/ssh");
    let config = sshd_config(directory, false);
    let expected = [
        "HostKey \"/Users/dyl/Library/Application Support/locket/dev/ssh/ssh_host_ed25519_key\"".to_owned(),
        "AuthorizedKeysFile \"/Users/dyl/Library/Application Support/locket/dev/ssh/authorized_keys\"".to_owned(),
        "AuthenticationMethods publickey".to_owned(),
        "PasswordAuthentication no".to_owned(),
        "KbdInteractiveAuthentication no".to_owned(),
        "PermitRootLogin no".to_owned(),
        format!("ModuliFile {OPENSSH}/etc/ssh/moduli"),
        "Subsystem sftp internal-sftp".to_owned(),
        "AcceptEnv COLORTERM".to_owned(),
        "PrintMotd no".to_owned(),
        "PrintLastLog no".to_owned(),
    ];
    assert_eq!(config.lines().collect::<Vec<_>>(), expected);
}

fn keys() -> ServerKeys {
    let locket = Seed::<Root>::generate().child(&"dev".parse().expect("a name"));
    ServerKeys::new(
        &locket.child(&"dev-3".parse().expect("a name")),
        locket.id(),
    )
}

// The server writes the host key for root alone, and the authorized key and the configuration
// for every user to read.
#[test]
fn new_writes_the_files_sshd_reads() {
    let keys = keys();
    let state = tempfile::tempdir().expect("a directory");
    let directory = state.path().join("ssh");
    Server::new(&directory, &keys).expect("a server");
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
        format!("{}\n", keys.operator_public().expect("a line"))
    );
    Server::new(&directory, &keys).expect("the same files again");
}

// A server runs locket's sshd by its path in inetd mode on the directory's `sshd_config`.
#[test]
fn sshd_reads_the_directorys_config() {
    let state = tempfile::tempdir().expect("a directory");
    let directory = state.path().join("ssh");
    let server = Server::new(&directory, &keys()).expect("a server");
    assert_eq!(crate::sshd(), crate::program("sshd"));
    let config = directory.join(CONFIG).display().to_string();
    assert_eq!(server.arguments(), ["-i", "-e", "-f", config.as_str()]);
}
