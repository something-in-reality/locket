//! Push: git's receive-pack, as the client half of gitprotocol-pack, on gix's transport. gix
//! implements fetch and no push, so this sends one reference update and the pack that carries it:
//! the advertisement read by gix's handshake, one command naming the old and new ids, a pack of
//! base entries from gix-pack, and report-status read back.

use std::io::Write as _;
use std::sync::atomic::AtomicBool;

use gix::ObjectId;
use gix::bstr::{BStr, ByteSlice as _};
use gix::protocol::transport::client::blocking_io::{ReadlineBufRead, Transport};
use gix::protocol::transport::client::{MessageKind, WriteMode};
use gix::protocol::transport::{Protocol, Service, packetline::PacketLineRef};
use gix::refs::FullName;
use gix_pack::FindExt as _;
use gix_pack::data::output;
use gix_pack::data::output::count::objects::ObjectExpansion;

use crate::error::{Error, Result};
use crate::git::commit;

/// The agent belmont names itself to a git server as.
const AGENT: &str = concat!("belmont/", env!("CARGO_PKG_VERSION"));

/// Updates `reference` on the remote at `url` from its advertised tip to `new`, sending what
/// `repo` holds that the remote's tip lacks.
///
/// The update is a compare-and-swap: the command names the tip the remote advertised, and the
/// remote refuses it when the reference has moved since.
pub(crate) fn push<T: Transport>(
    mut transport: T,
    repo: &gix::Repository,
    reference: &FullName,
    new: ObjectId,
    url: &str,
) -> Result<()> {
    let handshake = gix::protocol::handshake(
        &mut transport,
        Service::ReceivePack,
        |_| Ok(None),
        Vec::new(),
        &mut gix::progress::Discard,
    )?;
    let old = handshake
        .refs
        .unwrap_or_default()
        .iter()
        .find_map(|advertised| match advertised.unpack() {
            (name, Some(id), _) if name == reference.as_bstr() => Some(id.to_owned()),
            _ => None,
        })
        .unwrap_or_else(|| ObjectId::null(repo.object_hash()));
    if old == new {
        transport
            .request(WriteMode::Binary, MessageKind::Flush, false)
            .and_then(|request| request.into_read().map_err(Into::into))
            .map_err(gix::Error::from_error)?;
        return Ok(());
    }
    let forward = old.is_null() || (repo.has_object(old) && commit::descends(repo, new, old)?);
    if !forward {
        return Err(Error::Diverged {
            url: url.to_owned(),
            reference: reference.to_string(),
            remote: old,
            local: new,
        });
    }
    if !handshake.capabilities.contains("report-status") {
        return Err(Error::Rejected {
            url: url.to_owned(),
            reference: reference.to_string(),
            reason: "the remote offers no report-status".to_owned(),
        });
    }

    let mut request = transport
        .request(WriteMode::Binary, MessageKind::Flush, false)
        .map_err(gix::Error::from_error)?;
    let command = format!("{old} {new} {reference}\0report-status agent={AGENT}");
    request.write_all(command.as_bytes())?;
    request.write_message(MessageKind::Flush)?;
    let (mut out, mut reply) = request.into_parts();
    pack(repo, new, old, &mut out)?;
    out.flush()?;
    drop(out);
    reply.reset(Protocol::V1);
    report(&mut *reply, reference, url)
}

/// Writes the pack of every object `new` reaches that `old` does not: each commit between them,
/// and the trees and blobs each adds to its parents. Entries are whole objects, so the pack needs
/// no object the remote holds.
pub(crate) fn pack(
    repo: &gix::Repository,
    new: ObjectId,
    old: ObjectId,
    out: &mut dyn std::io::Write,
) -> Result<()> {
    let walk = repo.rev_walk([new]);
    let walk = if old.is_null() {
        walk
    } else {
        walk.with_hidden([old])
    };
    let commits = walk
        .all()?
        .map(|info| info.map(|info| info.id))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let db: &dyn gix_pack::Find = &*repo.objects;
    let (counts, _) = output::count::objects_unthreaded(
        db,
        &mut commits.into_iter().map(Ok),
        &gix::progress::Discard,
        &AtomicBool::new(false),
        ObjectExpansion::TreeAdditionsComparedToAncestor,
    )?;
    let mut buf = Vec::new();
    let entries = counts
        .iter()
        .map(|count| {
            let (data, _) = db.find(&count.id, &mut buf)?;
            output::Entry::from_data(count, &data, gix::zlib::Compression::default())
        })
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let len = u32::try_from(entries.len()).expect("a push carries fewer than 2^32 objects");
    for written in output::bytes::FromEntriesIter::new(
        std::iter::once(Ok::<_, gix::Exn>(entries)),
        out,
        len,
        gix_pack::data::Version::V2,
        repo.object_hash(),
    ) {
        written?;
    }
    Ok(())
}

/// Reads report-status: `unpack ok`, then `ok <reference>` or `ng <reference> <reason>`.
fn report(reply: &mut dyn ReadlineBufRead, reference: &FullName, url: &str) -> Result<()> {
    let rejected = |reason: String| Error::Rejected {
        url: url.to_owned(),
        reference: reference.to_string(),
        reason,
    };
    let mut lines = Vec::new();
    while let Some(line) = reply.readline() {
        match line?? {
            PacketLineRef::Data(data) => lines.push(data.trim_end().to_owned()),
            PacketLineRef::Flush => break,
            PacketLineRef::Delimiter | PacketLineRef::ResponseEnd => {}
        }
    }
    let mut lines = lines.iter().map(|line| line.as_bstr());
    match lines.next().map(|line| line.strip_prefix(b"unpack ")) {
        Some(Some(status)) if status == b"ok" => {}
        Some(Some(status)) => return Err(rejected(format!("unpack {}", status.as_bstr()))),
        _ => return Err(rejected("no report-status".to_owned())),
    }
    let ours = |line: &BStr, prefix: &str| {
        line.strip_prefix(prefix.as_bytes())
            .and_then(|rest| rest.strip_prefix(reference.as_bstr().as_bytes()))
            .map(|rest| rest.trim_start().as_bstr().to_string())
    };
    for line in lines {
        if ours(line, "ok ").is_some() {
            return Ok(());
        }
        if let Some(reason) = ours(line, "ng ") {
            return Err(rejected(reason));
        }
    }
    Err(rejected(format!("no status for {reference}")))
}
