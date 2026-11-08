//! The records are known answers: each one's bytes are the version, then postcard's encoding of
//! its fields, framed by hand below.

use identity::Format;
use nix::{StorePath, System};
use object::Closure;
use protocol::{Deploy, Status};

/// The toplevel of lock's fixture host `dev-3`, as this cycle's evaluation gave it.
const SYSTEM: &str = "/nix/store/zcc3z2y8968rngbmsmwl6lbcpbwhplmg-nixos-system-dev-3-26.11pre-git";

fn system() -> System {
    System::from(SYSTEM.parse::<StorePath>().expect("a store path"))
}

/// The store path as postcard writes a string: its length, then its bytes.
fn path() -> String {
    format!("{:02x}{}", SYSTEM.len(), hex::encode(SYSTEM))
}

/// Holds `record` to `known`, both ways.
fn known<T: Format + PartialEq + std::fmt::Debug>(record: &T, known: &str) {
    assert_eq!(hex::encode(record.encode()), known);
    let bytes = hex::decode(known).expect("the vector is hex");
    assert_eq!(&T::decode(&bytes).expect("the vector decodes"), record);
}

// The version, the host's id, the commit as gix's SHA-1 variant and its 20 bytes, the system, then
// the closure's 32 bytes.
#[test]
fn deploy_is_the_known_answer() {
    let deploy = Deploy {
        host: "fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb"
            .parse()
            .expect("an id"),
        commit: "0cbbf42c64934532efd949d25231ab72efe3013a"
            .parse()
            .expect("an object id"),
        system: system(),
        closure: Closure::from(iroh_blobs::Hash::from_bytes([0x0c; 32])),
    };
    known(
        &deploy,
        &format!(
            "00\
             fade3997b67c26dd261cd77d56be7d1dd9e3482dcf9cd8bcf968b3a51bd3c7eb\
             00\
             0cbbf42c64934532efd949d25231ab72efe3013a\
             {}\
             {}",
            path(),
            "0c".repeat(32)
        ),
    );
}

// The version, the system, then the result as `Ok` or as `Err` and its reason.
#[test]
fn status_is_the_known_answer() {
    let switched = Status {
        system: system(),
        result: Ok(()),
    };
    known(&switched, &format!("00{}00", path()));
    let failed = Status {
        system: system(),
        result: Err("activation failed".into()),
    };
    known(
        &failed,
        &format!("00{}0111{}", path(), hex::encode("activation failed")),
    );
}
