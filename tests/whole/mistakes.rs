//! [`Mistake`]: something wrong in the owner's files, and what the command says of it.

use std::path::Path;

use serde_json::{Value, json};

use crate::nix::workspace;

#[derive(Clone, Copy)]
pub(crate) struct Mistake {
    /// What the command says of it. It refuses the files, unless this is a warning.
    pub(crate) says: &'static str,
    pub(crate) nix: fn(&mut Value),
    /// Makes it in a file of the source of `notes`: what is replaced there, and by what.
    source: Option<[&'static str; 3]>,
    /// Sealed files that are among the files.
    pub(crate) sealed: &'static [&'static str],
    /// The locket that they are sealed for, if that is another.
    pub(crate) other: Option<&'static str>,
    /// Whether it is one only where the locket's key is not: a deploy there says so.
    pub(crate) keyless: bool,
}

impl Mistake {
    /// Makes the mistake in the source of an app in `directory`. A file that the source lacks begins as
    /// that of locket's own WIT.
    pub(crate) fn make(&self, directory: &Path) {
        let Some([file, from, to]) = self.source else {
            return;
        };
        let path = directory.join(file);
        let text = std::fs::read_to_string(&path);
        let text =
            text.or_else(|_| std::fs::read_to_string(workspace("core/locket/wit").join(file)));
        let text = text.expect("a file of the source, or of locket's WIT");
        assert!(text.contains(from), "`{file}` has `{from}`");
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("its directory");
        std::fs::write(path, text.replacen(from, to, 1)).expect("the mistake is written");
    }
}

fn nix(says: &'static str, nix: fn(&mut Value)) -> Mistake {
    Mistake {
        says,
        nix,
        source: None,
        sealed: &[],
        other: None,
        keyless: false,
    }
}

fn source(says: &'static str, file: &'static str, from: &'static str, to: &'static str) -> Mistake {
    Mistake {
        source: Some([file, from, to]),
        ..nix(says, |_| {})
    }
}

fn forward() -> Value {
    json!({ "port": 8080, "tls": "terminate", "proxy": false })
}

fn app() -> Value {
    json!({ "hosts": ["vm"], "hostnames": [] })
}

pub(crate) fn mistakes() -> Vec<Mistake> {
    const FILE: &str = "component.toml";
    const WORLD: &str = "world.wit";
    const IMPORT: &str = "    import locket:database/read";
    vec![
        // Which hosts there are, and what is on them.
        nix("the locket has no `database`", |it| {
            it["locket"]["database"] = Value::Null;
        }),
        nix("the locket has a `database`, and no `storage`", |it| {
            it["locket"]["storage"] = Value::Null;
        }),
        nix("app `notes` is on 2 hosts, and an app runs on one", |it| {
            it["locket"]["apps"]["notes"]["hosts"] = json!(["vm", "cloud"]);
        }),
        nix("the locket has no `builder`", |it| {
            it["locket"]["builder"] = Value::Null;
        }),
        nix("`builder` is placed on unknown host `attic`", |it| {
            it["locket"]["builder"] = json!("attic");
        }),
        nix("`proxy` is placed on unknown host `attic`", |it| {
            it["locket"]["proxy"] = json!("attic");
        }),
        nix("`notes` is placed on unknown host `attic`", |it| {
            it["locket"]["apps"]["notes"]["hosts"] = json!(["attic"]);
        }),
        nix("`vm` lists `root` as a user", |it| {
            it["locket"]["hosts"]["vm"]["users"] = json!(["user", "root"]);
        }),
        // What would delete a disk.
        nix("the locket's events are on `cloud`, not on `vm`", |it| {
            it["locket"]["database"] = json!("vm");
        }),
        nix("the machine of `cloud` is in `google-cloud acme`", |it| {
            it["locket"]["hosts"]["cloud"]["machine"] = Value::Null;
        }),
        nix("the machine of `cloud` is in `google-cloud acme`", |it| {
            let machine = &mut it["locket"]["hosts"]["cloud"]["machine"];
            machine["google-cloud"]["account"] = json!("another");
            it["locket"]["accounts"]["google-cloud"]["another"] = json!({});
        }),
        // Who makes a machine or a bucket.
        nix("no image is published for the platform of `laptop`", |it| {
            let machine = json!({ "hypervisor": { "host": "laptop" } });
            it["locket"]["hosts"]["laptop"]["machine"] = machine;
        }),
        nix(
            "`vm` cannot run on `cloud`, which has no `hypervisor`",
            |it| {
                let machine = json!({ "hypervisor": { "host": "cloud" } });
                it["locket"]["hosts"]["vm"]["machine"] = machine;
            },
        ),
        nix("`vm` needs an account for `hetzner`", |it| {
            let machine = json!({ "hetzner": { "account": "acme" } });
            it["locket"]["hosts"]["vm"]["machine"] = machine;
        }),
        nix("unknown account `google-cloud another` for `vm`", |it| {
            let machine = json!({ "google-cloud": { "account": "another" } });
            it["locket"]["hosts"]["vm"]["machine"] = machine;
        }),
        nix("unknown account `google-cloud another` for `cloud`", |it| {
            let bucket = json!({ "vendor": "google-cloud", "account": "another" });
            it["hosts"]["cloud"]["buckets"]["copies"] = bucket;
        }),
        nix("the locket has no `relay` to issue its tokens", |it| {
            it["locket"]["relay"] = Value::Null;
            let bucket = json!({ "vendor": "google-cloud", "account": "acme" });
            it["hosts"]["cloud"]["buckets"]["copies"] = bucket;
        }),
        Mistake {
            keyless: true,
            ..nix(
                "`cloud` is a new builder, which takes the locket's key",
                |it| {
                    it["locket"]["builder"] = json!("cloud");
                },
            )
        },
        Mistake {
            keyless: true,
            ..nix(
                "is to make the machine of `vm`, which takes the locket's key",
                |it| {
                    let guest = json!({ "host": "laptop", "memory": "4GiB", "disk": "20GiB" });
                    it["locket"]["hosts"]["vm"]["machine"] = json!({ "hypervisor": guest });
                },
            )
        },
        // What is served.
        nix("`notes.example.org` is served twice", |it| {
            it["hosts"]["vm"]["serve"]["notes.example.org"]["443"] = forward();
        }),
        nix("`shop.example.org` is served on port 80", |it| {
            it["hosts"]["vm"]["serve"]["shop.example.org"]["80"] = forward();
        }),
        // Someone else's alias is there.
        nix(
            "`record blog.example.org CNAME` is not this locket's",
            |it| {
                it["hosts"]["vm"]["serve"]["blog.example.org"]["443"] = forward();
            },
        ),
        nix(
            "is served at the proxy, but the locket has no `proxy`",
            |it| {
                it["locket"]["proxy"] = Value::Null;
                it["locket"]["relay"] = Value::Null;
            },
        ),
        nix(
            "relay `other.example.org` is served by the proxy, and",
            |it| {
                it["locket"]["relay"] = json!("other.example.org");
            },
        ),
        nix("cannot have its own address records", |it| {
            let address = json!([{ "type": "A", "value": "203.0.113.7" }]);
            it["hosts"]["cloud"]["records"]["notes.example.org"] = address;
        }),
        // What an app may call itself, and say.
        nix("app name `nixos` is reserved for locket", |it| {
            it["locket"]["apps"]["nixos"] = app();
        }),
        nix("app name `database` is reserved for locket", |it| {
            it["locket"]["apps"]["database"] = app();
        }),
        nix("app name `locket` is reserved for locket", |it| {
            it["locket"]["apps"]["locket"] = app();
        }),
        nix("topic `notes.note.v1` is defined more than once", |it| {
            it["locket"]["apps"]["copy"] = app();
            it["apps"]["copy"] = it["apps"]["notes"].clone();
        }),
        source(
            "`notes` defines `locket.note.v1`, and every topic of `locket` is",
            FILE,
            "[topics.\"notes.",
            "[topics.\"locket.",
        ),
        source(
            "topic: exactly one of `retention` and `compact = true`",
            FILE,
            "retention = ",
            "compact = true\nretention = ",
        ),
        source(
            "`notes` sets `host`, which is reserved for locket",
            FILE,
            "[settings]",
            "[settings]\nhost = \"vm\"",
        ),
        source(
            "unexpected key `runs` in `component.toml` of app `notes`",
            FILE,
            "memory",
            "runs = [\"nixos\"]\nmemory",
        ),
        source(
            "invalid `colour` in `component.toml`",
            FILE,
            "memory",
            "colour = 1\nmemory",
        ),
        source(
            "invalid TOML in `component.toml` at line 3",
            FILE,
            "[settings]",
            "[settings",
        ),
        source(
            "`notes` imports `locket:controller/look@3.0.0`, which no one component exports",
            WORLD,
            IMPORT,
            "    import locket:controller/look@3.0.0;\n    import locket:database/read",
        ),
        source(
            "invalid interface",
            WORLD,
            IMPORT,
            "    import mine: interface { call: func(); }\n    import locket:database/read",
        ),
        source(
            "differs from locket's",
            "deps/clocks.wit",
            "now: func() -> mark;",
            "now: func() -> u32;",
        ),
        // Secrets.
        nix("unknown account `google-cloud acme` for `cloud`", |it| {
            it["locket"]["accounts"] = json!({});
            it["tokens"] = json!({});
        }),
        nix("sealed file `accounts/work/token.secret` not found", |it| {
            it["tokens"]["google-cloud"] = json!("accounts/work/token.secret");
        }),
        nix(
            "sealed file `modules/base/root/etc/key.secret` not found",
            |it| {
                it["hosts"]["vm"]["secrets"]["etc/key"] = json!("modules/base/root/etc/key.secret");
            },
        ),
        nix(
            "this machine is a host of the locket `home`, not of `lab`",
            |it| {
                it["locket"]["name"] = json!("lab");
            },
        ),
        Mistake {
            sealed: &["modules/base/root/etc/key.secret"],
            other: Some("lab"),
            ..nix(
                "failed to open `modules/base/root/etc/key.secret` for the locket `home`",
                |it| {
                    it["hosts"]["vm"]["secrets"]["etc/key"] =
                        json!("modules/base/root/etc/key.secret");
                },
            )
        },
        Mistake {
            sealed: &["modules/base/key.secret"],
            ..nix(
                "warning: no host reads the sealed file `modules/base/key.secret`",
                |_| {},
            )
        },
    ]
}
