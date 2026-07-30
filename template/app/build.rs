//! Derives what the annexes own, so nothing is authored twice: topic constants from app.toml
//! (code cannot name a topic except through the manifest) and prost types from
//! interface/messages. Everything lands in OUT_DIR — machine-owned, never committed.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=app.toml");
    println!("cargo::rerun-if-changed=interface/messages");
    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
    manifest(&out);
    messages(&out);
}

fn manifest(out: &Path) {
    let manifest: toml::Value =
        toml::from_str(&std::fs::read_to_string("app.toml").expect("reading app.toml"))
            .expect("parsing app.toml");
    let name = manifest
        .get("name")
        .and_then(|v| v.as_str())
        .expect("app.toml: name");
    assert_eq!(
        name,
        std::env::var("CARGO_PKG_NAME").unwrap(),
        "app.toml name and Cargo package name must agree"
    );

    let mut code = String::from("// generated from app.toml by build.rs — edit the manifest\n");
    for verb in ["consume", "produce"] {
        writeln!(code, "pub mod {verb} {{").unwrap();
        if let Some(topics) = manifest.get(verb).and_then(|v| v.as_array()) {
            for topic in topics {
                let topic = topic.as_str().expect("topic is a string");
                let ident = topic.replace('-', "_").to_uppercase();
                writeln!(code, "    pub const {ident}: &str = \"{topic}\";").unwrap();
            }
        }
        writeln!(code, "}}").unwrap();
    }
    // The log's media type, which belmont's `protocol` crate owns. A scaffolded
    // app is its own repo and links nothing of belmont's, so the literal is
    // copied here — and held to protocol's by a gate in the belmont tree
    // (`runtime/src/harness/messages.rs`), which reads this file and compares
    // the two. Host and guest that disagree reject every payload the other
    // sends.
    code.push_str(
        "\n/// The one payload encoding on the log: the content type names the message.\n\
         pub fn content_type<M: prost::Name>() -> String {\n\
         \x20   format!(\"application/x-protobuf; type={}\", M::full_name())\n\
         }\n",
    );
    std::fs::write(out.join("manifest.rs"), code).unwrap();
}

fn messages(out: &Path) {
    let dir = Path::new("interface/messages");
    let mut protos: Vec<PathBuf> = std::fs::read_dir(dir)
        .expect("reading interface/messages")
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "proto"))
        .collect();
    protos.sort();

    let set = protox::compile(&protos, [dir]).expect("compiling interface/messages");
    let packages: std::collections::BTreeSet<String> =
        set.file.iter().filter_map(|f| f.package.clone()).collect();
    let mut config = prost_build::Config::new();
    config.out_dir(out);
    // prost::Name impls, so content_type::<M>() derives from the proto text.
    config.enable_type_names();
    config.compile_fds(set).expect("generating message types");

    // One stable include for lib.rs, whatever the proto packages are named.
    let mut combined = String::from("// generated from interface/messages by build.rs\n");
    for package in packages {
        combined.push_str(&std::fs::read_to_string(out.join(format!("{package}.rs"))).unwrap());
    }
    std::fs::write(out.join("messages.rs"), combined).unwrap();
}
