//! Compiles `proto/` into the `belmont.v1` types. protox is the pure-Rust
//! compiler, so the build is hermetic — no protoc on any machine.

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto");
    let descriptors = protox::compile(
        ["belmont/v1/log.proto", "belmont/v1/credential.proto"],
        ["proto"],
    )?;
    prost_build::Config::new()
        // `prost::Name` on every message: the content type on the log names
        // the message by its full `belmont.v1.…` name.
        .enable_type_names()
        .compile_fds(descriptors)?;
    Ok(())
}
