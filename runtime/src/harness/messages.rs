//! The messages annex, compiled: `interface/messages/*.proto` become a descriptor pool, so
//! fixtures are authored as prototext and transcripts decode produced payloads — bytes are
//! derived, never hand-written.

use std::path::Path;

use anyhow::{Context, Result, bail};
use prost_reflect::prost::Message as _;
use prost_reflect::{DescriptorPool, DynamicMessage, MessageDescriptor};

/// Compile every `.proto` in the annex. `None` when the annex doesn't exist — an app that
/// produces nothing needs no message texts.
pub fn compile(dir: &Path) -> Result<Option<DescriptorPool>> {
    if !dir.exists() {
        return Ok(None);
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == "proto") {
            files.push(path);
        }
    }
    files.sort();
    if files.is_empty() {
        return Ok(None);
    }
    let set = protox::compile(&files, [dir]).context("compiling interface/messages")?;
    let pool = DescriptorPool::from_file_descriptor_set(set)?;
    Ok(Some(pool))
}

pub use protocol::{content_type_for as content_type, message_name};

pub fn descriptor(pool: &DescriptorPool, full_name: &str) -> Result<MessageDescriptor> {
    pool.get_message_by_name(full_name)
        .with_context(|| format!("message `{full_name}` is not declared in interface/messages"))
}

/// Prototext in, wire bytes out — the fixture's derivation step.
pub fn encode(descriptor: MessageDescriptor, text: &str) -> Result<Vec<u8>> {
    let message = DynamicMessage::parse_text_format(descriptor, text)?;
    Ok(message.encode_to_vec())
}

/// Wire bytes back to single-line prototext for the transcript; `None` when the content type
/// names no known message.
pub fn decode(pool: Option<&DescriptorPool>, content_type: &str, payload: &[u8]) -> Option<String> {
    let full_name = message_name(content_type)?;
    let descriptor = pool?.get_message_by_name(full_name)?;
    match DynamicMessage::decode(descriptor, payload) {
        Ok(message) => Some(format!("{full_name}{{{}}}", message.to_text_format())),
        Err(_) => None,
    }
}

/// Refuse a produce of a type the annex doesn't declare — produced messages are the app's
/// public interface, and an undeclared one has no contract.
pub fn check_declared(pool: Option<&DescriptorPool>, content_type: &str) -> Result<()> {
    let Some(full_name) = message_name(content_type) else {
        return Ok(());
    };
    let declared = pool.is_some_and(|p| p.get_message_by_name(full_name).is_some());
    if !declared {
        bail!("produced message `{full_name}` is not declared in interface/messages");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The drift gate on the one media type two programs must agree on. A
    /// scaffolded app is its own repo and cannot depend on `protocol`, so
    /// `template/app/build.rs` generates the literal into the guest; this is
    /// where the copy is held to protocol's own. Host and guest that disagree
    /// reject every payload the other sends, and the template's replay check
    /// records through the same guest, so nothing else would notice.
    #[test]
    fn the_template_generates_the_media_type_protocol_owns() {
        let build_rs = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("the runtime crate sits at the workspace root")
            .join("template/app/build.rs");
        let source = std::fs::read_to_string(&build_rs)
            .unwrap_or_else(|e| panic!("reading {}: {e}", build_rs.display()));
        // `content_type_for` with the format hole where the message name goes:
        // exactly the format string the guest's generated function carries.
        let derived = protocol::content_type_for("{}");
        assert!(
            source.contains(&derived),
            "{} generates no `{derived}` — the guest's media type has drifted from protocol's",
            build_rs.display()
        );
    }
}
