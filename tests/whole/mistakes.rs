//! [`Mistake`]: something wrong in the owner's files, and what the command says of it.

use serde_json::{Value, json};

use crate::nix::{guest_of, machine};

#[derive(Clone, Copy)]
pub(crate) struct Mistake {
    /// What the command says of it. It refuses the files, unless this is a warning.
    pub(crate) says: &'static str,
    pub(crate) nix: fn(&mut Value),
    /// Sealed files that are among the files.
    pub(crate) sealed: &'static [&'static str],
    /// The locket that they are sealed for, if that is another.
    pub(crate) other: Option<&'static str>,
    /// Whether it is one only where the locket's key is not: a deploy there says so.
    pub(crate) keyless: bool,
}

fn nix(says: &'static str, nix: fn(&mut Value)) -> Mistake {
    Mistake {
        says,
        nix,
        sealed: &[],
        other: None,
        keyless: false,
    }
}

fn forward() -> Value {
    json!({ "port": 8080, "tls": "terminate", "proxy": false })
}

pub(crate) fn mistakes() -> Vec<Mistake> {
    fn imports(it: &mut Value) -> &mut Vec<Value> {
        let imports = &mut it["components"]["notes"]["world"]["imports"];
        imports.as_array_mut().expect("interfaces")
    }
    vec![
        // Which hosts there are, and what is on them.
        nix("the locket has no `database`", |it| {
            it["locket"]["database"] = Value::Null;
        }),
        nix("the locket has a `database`, and no `storage`", |it| {
            it["locket"]["storage"] = Value::Null;
        }),
        nix(
            "app `notes` is on several hosts, and has a folder of state",
            |it| {
                it["components"]["notes"]["hosts"] = json!(["cloud", "vm"]);
                imports(it).push(json!("wasi:filesystem/preopens@0.3.2"));
            },
        ),
        nix("the locket has no `builder`", |it| {
            it["locket"]["builder"] = Value::Null;
        }),
        nix("`builder` is placed on unknown host `attic`", |it| {
            it["locket"]["builder"] = json!("attic");
        }),
        nix("`proxy` is placed on unknown host `attic`", |it| {
            it["locket"]["proxy"] = json!("attic");
        }),
        nix("`vm` lists `root` as a user", |it| {
            it["locket"]["hosts"]["vm"]["users"] = json!(["user", "root"]);
        }),
        // What would delete a disk.
        nix("the machine of `cloud` is in `google-cloud acme`", |it| {
            it["locket"]["hosts"]["cloud"]["machine"] = Value::Null;
        }),
        nix("the machine of `cloud` is in `google-cloud acme`", |it| {
            let machine = &mut it["locket"]["hosts"]["cloud"]["machine"];
            machine["place"] = json!("another");
            it["locket"]["accounts"]["google-cloud"]["another"] = json!({});
        }),
        // Who makes a machine or a bucket.
        nix("no image is published for the platform of `laptop`", |it| {
            it["locket"]["hosts"]["laptop"]["machine"] = guest_of("laptop");
        }),
        nix(
            "nothing makes the machine of `vm`: `hypervisor` has no `cloud`",
            |it| {
                it["locket"]["hosts"]["vm"]["machine"] = guest_of("cloud");
            },
        ),
        nix(
            "nothing makes the machine of `vm`: `google-cloud` has no `another`",
            |it| {
                let machine = machine("google-cloud", "another", json!({}));
                it["locket"]["hosts"]["vm"]["machine"] = machine;
            },
        ),
        Mistake {
            keyless: true,
            ..nix(
                "`cloud` is a new builder, which takes the locket's key",
                |it| {
                    it["locket"]["builder"] = json!("cloud");
                    it["components"]["builder"]["hosts"] = json!(["cloud"]);
                },
            )
        },
        Mistake {
            keyless: true,
            ..nix(
                "is to make the machine of `vm`, which takes the locket's key",
                |it| {
                    it["locket"]["hosts"]["vm"]["machine"] = guest_of("laptop");
                },
            )
        },
        // What is served.
        nix(
            "no zone of `accounts` has the name `www.example.net`",
            |it| {
                let record = json!([{ "type": "TXT", "value": "a text" }]);
                it["hosts"]["vm"]["records"]["www.example.net"] = record;
            },
        ),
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
        nix("app name `database` is reserved for locket", |it| {
            it["components"]["database"] = it["components"]["notes"].clone();
        }),
        nix("app name `locket` is reserved for locket", |it| {
            it["components"]["locket"] = it["components"]["notes"].clone();
        }),
        nix(
            "`builder` is a controller, and lacks the topic `locket.resource.v2`",
            |it| it["components"]["builder"]["topics"] = json!({}),
        ),
        nix("topic `notes.note.v1` is defined more than once", |it| {
            it["components"]["copy"] = it["components"]["notes"].clone();
        }),
        nix(
            "`notes` has the topic `locket.note.v1` kept `2592000s`, and locket has none that is",
            |it| {
                it["components"]["notes"]["topics"]["locket.note.v1"] = json!("30 days");
            },
        ),
        nix(
            "`notes` imports `locket:controller/look@4.0.0`, which no one component exports",
            |it| imports(it).push(json!(schema::interface::controller::LOOK)),
        ),
        nix(
            "imports `wasi:http/client@0.3.2`, which no one component exports",
            |it| {
                let exports = &mut it["components"]["notes"]["world"]["exports"];
                let exports = exports.as_array_mut().expect("interfaces");
                exports.push(json!(schema::interface::http::CLIENT));
            },
        ),
        // Secrets.
        nix(
            "nothing makes the machine of `cloud`: `google-cloud` has no `acme`",
            |it| {
                it["locket"]["accounts"] = json!({});
                it["hosts"]["vm"]["secrets"] = json!({});
            },
        ),
        nix("sealed file `accounts/work/token.secret` not found", |it| {
            it["hosts"]["vm"]["secrets"]["google-cloud"]["token"] =
                json!("accounts/work/token.secret");
        }),
        nix(
            "sealed file `accounts/work/storage.secret` not found",
            |it| {
                it["locket"]["storage"]["bucket"]["key"] = json!("accounts/work/storage.secret");
            },
        ),
        nix(
            "sealed file `modules/base/root/etc/key.secret` not found",
            |it| {
                it["hosts"]["vm"]["secrets"]["nixos"]["etc/key"] =
                    json!("modules/base/root/etc/key.secret");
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
                    it["hosts"]["vm"]["secrets"]["nixos"]["etc/key"] =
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
        nix("warning: vm: no service names it", |it| {
            it["hosts"]["vm"]["warnings"] = json!(["no service names it"]);
        }),
    ]
}
