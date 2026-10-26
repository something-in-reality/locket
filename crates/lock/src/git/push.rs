//! Push: git's receive-pack, as the client half of gitprotocol-pack, on gix's transport, beside
//! gix's own fetch. It sends one reference update and the pack that carries it:
//! the advertisement read by gix's handshake, one command naming the old and new ids, a pack of
//! base entries from gix-pack, and report-status read back.

use std::io::Write as _;

use gix::ObjectId;
use gix::bstr::ByteSlice as _;
use gix::protocol::transport::client::blocking_io::{ReadlineBufRead, Transport};
use gix::protocol::transport::client::{MessageKind, WriteMode};
use gix::protocol::transport::{Protocol, Service, packetline::PacketLineRef};
use gix::refs::FullName;
use gix_pack::FindExt as _;
use gix_pack::data::output;
use gix_pack::data::output::count::objects::ObjectExpansion;

use crate::error::{RemoteError, Result};
use crate::git::{UNINTERRUPTED, commit};
use crate::remote::Remote;

/// The agent belmont names itself to a git server as.
const AGENT: &str = concat!("belmont/", env!("CARGO_PKG_VERSION"));

/// Updates `reference` on `remote` from its advertised tip to `new`, sending what `repo` holds
/// that the remote's tip lacks.
///
/// The update is a compare-and-swap: the command names the tip the remote advertised, and the
/// remote refuses it when the reference has moved since.
pub(crate) fn push<T: Transport>(
    mut transport: T,
    repo: &gix::Repository,
    reference: &FullName,
    new: ObjectId,
    remote: &Remote,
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
        return Err(RemoteError::Diverged {
            reference: reference.to_string(),
            remote: old,
            local: new,
        }
        .at(remote));
    }
    if !handshake.capabilities.contains("report-status") {
        return Err(RemoteError::Rejected {
            reference: reference.to_string(),
            reason: "the remote offers no report-status".to_owned(),
        }
        .at(remote));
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
    report(&mut *reply, reference, remote)
}

/// Writes the pack of every object `new` reaches that `old` does not: each commit between them,
/// and the trees and blobs each adds to its parents. Entries are whole objects, so the pack is
/// self-contained.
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
        &UNINTERRUPTED,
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
fn report(reply: &mut dyn ReadlineBufRead, reference: &FullName, remote: &Remote) -> Result<()> {
    let rejected = |reason: String| {
        RemoteError::Rejected {
            reference: reference.to_string(),
            reason,
        }
        .at(remote)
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
    for line in lines {
        let (status, rest) = line.split_once_str(" ").unwrap_or((line, b""));
        let (name, reason) = rest.split_once_str(" ").unwrap_or((rest, b""));
        if name != reference.as_bstr() {
            continue;
        }
        match status {
            b"ok" => return Ok(()),
            b"ng" => return Err(rejected(reason.as_bstr().to_string())),
            _ => {}
        }
    }
    Err(rejected(format!("no status for {reference}")))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;
    use std::path::PathBuf;

    use gix::protocol::transport::client::git::{ConnectMode, blocking_io::Connection};
    use serde::Deserialize;

    use super::*;
    use crate::error::Error;

    /// The remote the tests push to.
    fn remote() -> Remote {
        Remote::new(
            "ssh://git@localhost/infra.git",
            "localhost ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl",
        )
        .expect("a remote")
    }

    /// What `git receive-pack` wrote to a client, recorded once in `tests/push/exchange.toml`.
    #[derive(Deserialize)]
    struct Exchange {
        empty: String,
        accepted: String,
        declined: String,
        ahead: String,
    }

    fn exchange() -> Exchange {
        let path: PathBuf = [env!("CARGO_MANIFEST_DIR"), "tests", "push", "exchange.toml"]
            .iter()
            .collect();
        toml::from_str(&fs_err::read_to_string(path).expect("the fixture")).expect("the fixture")
    }

    /// A transport whose server writes `server` and whose client's bytes are kept.
    fn transport(server: &str) -> Connection<Cursor<Vec<u8>>, Vec<u8>> {
        Connection::new(
            Cursor::new(server.as_bytes().to_vec()),
            Vec::new(),
            Protocol::V1,
            "/infra.git",
            None::<(String, Option<u16>)>,
            ConnectMode::Process,
            false,
        )
    }

    /// A repository with two commits on main, the second adding a nested tree.
    fn repository() -> (tempfile::TempDir, gix::Repository, ObjectId, ObjectId) {
        let dir = tempfile::tempdir().expect("a directory");
        gix::init_bare(dir.path()).expect("a repository");
        let repo = gix::open_opts(
            dir.path(),
            gix::open::Options::isolated()
                .config_overrides(["user.name=pusher", "user.email=pusher@belmont"]),
        )
        .expect("the repository");
        let blob = |text: &str| repo.write_blob(text).expect("a blob").detach();
        let mut tree = repo
            .edit_tree(ObjectId::empty_tree(repo.object_hash()))
            .expect("an editor");
        tree.upsert("README", gix::objs::tree::EntryKind::Blob, blob("one\n"))
            .expect("an entry");
        let first_tree = tree.write().expect("a tree").detach();
        let first = repo
            .commit("HEAD", "one", first_tree, None::<ObjectId>)
            .expect("the first commit")
            .detach();
        tree.upsert(
            "nested/deep/file",
            gix::objs::tree::EntryKind::Blob,
            blob("two\n"),
        )
        .expect("an entry");
        let second_tree = tree.write().expect("a tree").detach();
        let second = repo
            .commit("HEAD", "two", second_tree, [first])
            .expect("the second commit")
            .detach();
        (dir, repo, first, second)
    }

    /// Splits a request into its pkt-lines up to the first flush, and what follows it.
    fn request(written: &[u8]) -> (Vec<String>, Vec<u8>) {
        let mut lines = Vec::new();
        let mut at = 0;
        loop {
            let size = usize::from_str_radix(
                std::str::from_utf8(&written[at..at + 4]).expect("a pkt-line length"),
                16,
            )
            .expect("hex");
            if size == 0 {
                return (lines, written[at + 4..].to_vec());
            }
            lines.push(String::from_utf8_lossy(&written[at + 4..at + size]).into_owned());
            at += size;
        }
    }

    /// Indexes `pack` into the bare repository at `dir`.
    fn receive(dir: &std::path::Path, pack: &[u8]) {
        let objects = dir.join("objects/pack");
        gix_pack::Bundle::write_to_directory(
            &mut std::io::BufReader::new(pack),
            Some(&objects),
            &mut gix::progress::Discard,
            &UNINTERRUPTED,
            None::<gix::odb::Handle>,
            gix::hash::Kind::Sha1,
            gix_pack::bundle::write::Options::default(),
        )
        .expect("the pack indexes");
    }

    /// Returns every object `tip` reaches in `repo`.
    fn reachable(repo: &gix::Repository, tip: ObjectId) -> Vec<ObjectId> {
        let mut ids = Vec::new();
        for info in repo.rev_walk([tip]).all().expect("a walk") {
            let commit = repo
                .find_commit(info.expect("a commit").id)
                .expect("the commit");
            ids.push(commit.id);
            let tree = commit.tree().expect("its tree");
            ids.push(tree.id);
            let mut recorder = gix::traverse::tree::Recorder::default();
            tree.traverse()
                .breadthfirst(&mut recorder)
                .expect("a traversal");
            ids.extend(recorder.records.into_iter().map(|entry| entry.oid));
        }
        ids
    }

    // The request git receive-pack reads: one command naming the old and new ids with
    // report-status, a flush, and the pack; and git's report-status read back as success.
    #[test]
    fn push_creates_a_branch_as_git_receive_pack_reports_it() {
        let (_dir, repo, _, second) = repository();
        let exchange = exchange();
        let mut connection = transport(&(exchange.empty + &exchange.accepted));
        let main: FullName = "refs/heads/main".try_into().expect("a reference");
        push(&mut connection, &repo, &main, second, &remote()).expect("the push");
        let (_, written) = connection.into_inner();
        let (lines, pack) = request(&written);
        assert_eq!(
            lines,
            [format!(
                "{} {second} refs/heads/main\0report-status agent={AGENT}",
                ObjectId::null(gix::hash::Kind::Sha1)
            )]
        );
        let receiver = tempfile::tempdir().expect("a directory");
        gix::init_bare(receiver.path()).expect("a repository");
        receive(receiver.path(), &pack);
        let remote = gix::open(receiver.path()).expect("the receiver");
        for id in reachable(&repo, second) {
            assert!(remote.has_object(id), "{id} is missing from the pack");
        }
    }

    #[test]
    fn push_carries_the_remotes_refusal() {
        let (_dir, repo, _, second) = repository();
        let exchange = exchange();
        let mut connection = transport(&(exchange.empty + &exchange.declined));
        let main: FullName = "refs/heads/main".try_into().expect("a reference");
        let refusal = push(&mut connection, &repo, &main, second, &remote())
            .expect_err("a declined update");
        assert!(
            matches!(
                &refusal,
                Error::Remote { source: RemoteError::Rejected { reason, .. }, .. }
                    if reason == "pre-receive hook declined"
            ),
            "{refusal}"
        );
    }

    #[test]
    fn push_refuses_a_remote_branch_this_repository_lacks() {
        let (_dir, repo, _, second) = repository();
        let mut connection = transport(&exchange().ahead);
        let main: FullName = "refs/heads/main".try_into().expect("a reference");
        let refusal = push(&mut connection, &repo, &main, second, &remote())
            .expect_err("the remote is ahead");
        assert!(
            matches!(
                refusal,
                Error::Remote {
                    source: RemoteError::Diverged { .. },
                    ..
                }
            ),
            "{refusal}"
        );
        let (_, written) = connection.into_inner();
        assert!(written.is_empty(), "a diverged push sends nothing");
    }

    // A pack from a commit the remote holds carries everything the remote lacks: indexed after
    // the first commit's pack, the receiver holds every object the second reaches.
    #[test]
    fn pack_completes_a_remote_holding_the_old_tip() {
        let (_dir, repo, first, second) = repository();
        let receiver = tempfile::tempdir().expect("a directory");
        gix::init_bare(receiver.path()).expect("a repository");
        let mut whole = Vec::new();
        pack(
            &repo,
            first,
            ObjectId::null(gix::hash::Kind::Sha1),
            &mut whole,
        )
        .expect("a pack");
        receive(receiver.path(), &whole);
        let mut delta = Vec::new();
        pack(&repo, second, first, &mut delta).expect("a pack");
        receive(receiver.path(), &delta);
        let remote = gix::open(receiver.path()).expect("the receiver");
        for id in reachable(&repo, second) {
            assert!(remote.has_object(id), "{id} is missing");
        }

        // The change's pack alone holds no blob the first commit already carried.
        let alone = tempfile::tempdir().expect("a directory");
        gix::init_bare(alone.path()).expect("a repository");
        receive(alone.path(), &delta);
        let alone = gix::open(alone.path()).expect("the receiver");
        let unchanged = repo
            .find_commit(first)
            .expect("the first commit")
            .tree()
            .expect("its tree")
            .find_entry("README")
            .expect("the README")
            .object_id();
        assert!(
            !alone.has_object(unchanged),
            "the pack resends an unchanged blob"
        );
        assert!(alone.has_object(second));
    }
}
