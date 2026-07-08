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

/// The one payload encoding on the log (event-log's law): the content type names the
/// protobuf message.
pub fn content_type(full_name: &str) -> String {
    format!("application/x-protobuf; type={full_name}")
}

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
    let full_name = content_type.split("type=").nth(1)?;
    let descriptor = pool?.get_message_by_name(full_name)?;
    match DynamicMessage::decode(descriptor, payload) {
        Ok(message) => Some(format!("{full_name}{{{}}}", message.to_text_format())),
        Err(_) => None,
    }
}

/// Refuse a produce of a type the annex doesn't declare — produced messages are the app's
/// public interface, and an undeclared one has no contract.
pub fn check_declared(pool: Option<&DescriptorPool>, content_type: &str) -> Result<()> {
    let Some(full_name) = content_type.split("type=").nth(1) else {
        return Ok(());
    };
    let declared = pool.is_some_and(|p| p.get_message_by_name(full_name).is_some());
    if !declared {
        bail!("produced message `{full_name}` is not declared in interface/messages");
    }
    Ok(())
}
