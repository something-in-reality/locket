//! The NAR, nix's archive of a file system object: [`Parser`] reads one as it streams.
//!
//! A NAR is `nix-archive-1`, then the object, each token a string of the worker protocol:
//!
//! - a regular file: `( type regular [executable ""] contents <bytes> )`;
//! - a symbolic link: `( type symlink target <target> )`;
//! - a directory: `( type directory`, each entry `entry ( name <name> node <object> )` in the
//!   order of the names, then `)`.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};

use futures::io::{AsyncRead, AsyncReadExt as _};
use sha2::{Digest as _, Sha256};

use crate::error::{Error, Result};
use crate::wire;

/// The string a NAR opens with.
pub(crate) const MAGIC: &str = "nix-archive-1";

/// The longest token of a NAR's structure.
const TOKEN: u64 = 16;

/// The longest name of a directory's entry.
const NAME: u64 = 255;

/// The longest target of a symbolic link.
const TARGET: u64 = 4096;

/// A file system object of a NAR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Node {
    /// A regular file, of `size` bytes, which [`Parser::contents`] reads.
    Regular {
        /// Whether the file is executable.
        executable: bool,
        /// The file's length in bytes.
        size: u64,
    },
    /// A symbolic link.
    Symlink {
        /// Where the link points.
        target: String,
    },
    /// A directory, whose entries follow.
    Directory,
}

/// Where a parser is in its NAR.
#[derive(Debug)]
enum State {
    /// Before the NAR's opening string.
    Start,
    /// Before the object at this path.
    Object(String),
    /// Within a regular file's contents.
    Contents,
    /// After an object.
    Closed,
    /// Before an entry of the innermost open directory, or its end.
    Entries,
    /// After the NAR.
    Done,
}

/// A reader of a NAR as it streams: each object in turn, with its path below the NAR's root.
///
/// The parser reads no byte past the NAR's end, so it reads a NAR a stream holds among other
/// content.
///
/// # Errors
///
/// Every read returns [`Error::Nar`] where the content is not a NAR, and [`Error::Source`] where
/// it fails to read.
///
/// # Examples
///
/// Find the file `component.wasm` at the top of a tree:
///
/// ```no_run
/// use futures::io::AsyncReadExt as _;
/// use nix_store::nar::{Node, Parser};
///
/// # async fn find(nar: &[u8]) -> nix_store::Result<()> {
/// let mut parser = Parser::new(nar);
/// while let Some((path, node)) = parser.next().await? {
///     if path == "component.wasm" && matches!(node, Node::Regular { .. }) {
///         let mut wasm = Vec::new();
///         parser.contents().read_to_end(&mut wasm).await.map_err(nix_store::Error::Source)?;
///     }
/// }
/// # Ok(())
/// # }
/// ```
#[derive(Debug)]
pub struct Parser<R> {
    reader: R,
    /// The paths of the open directories, the innermost last.
    directories: Vec<String>,
    state: State,
    /// The bytes of the current regular file not yet read.
    remaining: u64,
    /// The zeroes that pad the current regular file's contents.
    padding: u64,
}

impl<R: AsyncRead + Unpin> Parser<R> {
    /// Returns a parser of the NAR `reader` reads.
    pub fn new(reader: R) -> Parser<R> {
        Parser {
            reader,
            directories: Vec::new(),
            state: State::Start,
            remaining: 0,
            padding: 0,
        }
    }

    /// Returns the next object and its path below the root, `""` for the root and `bin/hello`
    /// below it; `None` after the NAR's end. The contents of a regular file not read through
    /// [`contents`](Parser::contents) are read past.
    ///
    /// # Errors
    ///
    /// See [`Parser`].
    pub async fn next(&mut self) -> Result<Option<(String, Node)>> {
        loop {
            match std::mem::replace(&mut self.state, State::Done) {
                State::Start => {
                    self.expect(MAGIC).await?;
                    self.state = State::Object(String::new());
                }
                State::Object(path) => {
                    self.expect("(").await?;
                    self.expect("type").await?;
                    let node = match self.token(TOKEN).await?.as_slice() {
                        b"regular" => self.regular().await?,
                        b"symlink" => {
                            self.expect("target").await?;
                            let target = self.token(TARGET).await?;
                            self.expect(")").await?;
                            self.state = State::Closed;
                            Node::Symlink {
                                target: String::from_utf8_lossy(&target).into_owned(),
                            }
                        }
                        b"directory" => {
                            self.directories.push(path.clone());
                            self.state = State::Entries;
                            Node::Directory
                        }
                        found => return Err(unexpected("a type", found)),
                    };
                    return Ok(Some((path, node)));
                }
                State::Contents => {
                    let skipped = self.remaining + self.padding;
                    let read = futures::io::copy(
                        (&mut self.reader).take(skipped),
                        &mut futures::io::sink(),
                    )
                    .await
                    .map_err(Error::Source)?;
                    if read != skipped {
                        return Err(Error::Source(io::ErrorKind::UnexpectedEof.into()));
                    }
                    self.remaining = 0;
                    self.expect(")").await?;
                    self.state = State::Closed;
                }
                State::Closed => {
                    if self.directories.is_empty() {
                        return Ok(None);
                    }
                    // The end of the entry the object was the node of.
                    self.expect(")").await?;
                    self.state = State::Entries;
                }
                State::Entries => match self.token(TOKEN).await?.as_slice() {
                    b"entry" => {
                        self.expect("(").await?;
                        self.expect("name").await?;
                        let name = self.token(NAME).await?;
                        if name.is_empty() || name == b"." || name == b".." || name.contains(&b'/')
                        {
                            return Err(unexpected("an entry's name", &name));
                        }
                        self.expect("node").await?;
                        let directory = self.directories.last().map_or("", String::as_str);
                        let name = String::from_utf8_lossy(&name);
                        self.state = State::Object(match directory {
                            "" => name.into_owned(),
                            directory => format!("{directory}/{name}"),
                        });
                    }
                    b")" => {
                        self.directories.pop();
                        self.state = State::Closed;
                    }
                    found => return Err(unexpected("an entry or `)`", found)),
                },
                State::Done => return Ok(None),
            }
        }
    }

    /// Returns a reader of what remains of the contents of the regular file [`next`] last
    /// returned; an empty one after any other object.
    ///
    /// [`next`]: Parser::next
    pub fn contents(&mut self) -> Contents<'_, R> {
        Contents { parser: self }
    }

    /// Returns the reader, after what the parser has read.
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// Reads a regular file's tokens up to its contents.
    async fn regular(&mut self) -> Result<Node> {
        let mut token = self.token(TOKEN).await?;
        let executable = token == b"executable";
        if executable {
            self.expect("").await?;
            token = self.token(TOKEN).await?;
        }
        if token != b"contents" {
            return Err(unexpected("`contents`", &token));
        }
        let size = wire::number(&mut self.reader)
            .await
            .map_err(Error::Source)?;
        self.remaining = size;
        self.padding = wire::padding(size);
        self.state = State::Contents;
        Ok(Node::Regular { executable, size })
    }

    /// Reads a token of at most `max` bytes.
    async fn token(&mut self, max: u64) -> Result<Vec<u8>> {
        let len = wire::number(&mut self.reader)
            .await
            .map_err(Error::Source)?;
        if len > max {
            return Err(Error::Nar(format!(
                "string of {len} bytes, longer than {max}"
            )));
        }
        let mut bytes = vec![0; (len + wire::padding(len)) as usize];
        self.reader
            .read_exact(&mut bytes)
            .await
            .map_err(Error::Source)?;
        bytes.truncate(len as usize);
        Ok(bytes)
    }

    /// Reads the token `expected`.
    async fn expect(&mut self, expected: &str) -> Result<()> {
        let found = self.token(TOKEN).await?;
        if found != expected.as_bytes() {
            return Err(unexpected(&format!("`{expected}`"), &found));
        }
        Ok(())
    }
}

/// Returns the error of a NAR that holds `found` where it should hold `expected`.
fn unexpected(expected: &str, found: &[u8]) -> Error {
    Error::Nar(format!(
        "expected {expected}, found `{}`",
        String::from_utf8_lossy(found)
    ))
}

/// The contents of a NAR's regular file.
///
/// Created by [`Parser::contents`].
#[derive(Debug)]
pub struct Contents<'a, R> {
    parser: &'a mut Parser<R>,
}

impl<R: AsyncRead + Unpin> AsyncRead for Contents<'_, R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let parser = &mut *self.get_mut().parser;
        if !matches!(parser.state, State::Contents) || parser.remaining == 0 {
            return Poll::Ready(Ok(0));
        }
        let len = buf
            .len()
            .min(usize::try_from(parser.remaining).unwrap_or(usize::MAX));
        let polled = Pin::new(&mut parser.reader).poll_read(cx, &mut buf[..len]);
        let Poll::Ready(Ok(read)) = polled else {
            return polled;
        };
        if read == 0 {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        parser.remaining -= read as u64;
        Poll::Ready(Ok(read))
    }
}

/// A reader that hashes what it reads with SHA-256, and counts it.
#[derive(Debug)]
pub(crate) struct Hashed<R> {
    inner: R,
    hasher: Sha256,
    len: u64,
}

impl<R> Hashed<R> {
    /// Returns a reader of `inner` that hashes what it reads.
    pub(crate) fn new(inner: R) -> Hashed<R> {
        Hashed {
            inner,
            hasher: Sha256::new(),
            len: 0,
        }
    }

    /// Returns the SHA-256 and the length of what was read.
    pub(crate) fn finish(self) -> ([u8; 32], u64) {
        (self.hasher.finalize().into(), self.len)
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for Hashed<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        let polled = Pin::new(&mut this.inner).poll_read(cx, buf);
        if let Poll::Ready(Ok(read)) = polled {
            this.hasher.update(&buf[..read]);
            this.len += read as u64;
        }
        polled
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::BTreeMap;

    use futures::executor::block_on;

    use super::*;

    /// A file system object, to write as a NAR.
    pub(crate) enum Object {
        Regular { executable: bool, contents: Vec<u8> },
        Symlink(&'static str),
        Directory(BTreeMap<&'static str, Object>),
    }

    /// Returns `object`'s NAR.
    pub(crate) fn nar(object: &Object) -> Vec<u8> {
        let mut nar = Vec::new();
        wire::put_string(&mut nar, MAGIC);
        write(object, &mut nar);
        nar
    }

    fn write(object: &Object, nar: &mut Vec<u8>) {
        let put = |nar: &mut Vec<u8>, tokens: &[&[u8]]| {
            tokens.iter().for_each(|token| wire::put_string(nar, token));
        };
        put(nar, &[b"(", b"type"]);
        match object {
            Object::Regular {
                executable,
                contents,
            } => {
                put(nar, &[b"regular"]);
                if *executable {
                    put(nar, &[b"executable", b""]);
                }
                put(nar, &[b"contents", contents]);
            }
            Object::Symlink(target) => put(nar, &[b"symlink", b"target", target.as_bytes()]),
            Object::Directory(entries) => {
                put(nar, &[b"directory"]);
                for (name, entry) in entries {
                    put(nar, &[b"entry", b"(", b"name", name.as_bytes(), b"node"]);
                    write(entry, nar);
                    put(nar, &[b")"]);
                }
            }
        }
        put(nar, &[b")"]);
    }

    /// Returns a regular file holding `contents`.
    pub(crate) fn file(contents: &str) -> Object {
        Object::Regular {
            executable: false,
            contents: contents.as_bytes().to_vec(),
        }
    }

    /// Returns a tree: `bin/hello` executable, `component.wasm`, and `lib` a link to `bin`.
    pub(crate) fn tree() -> Object {
        let bin = Object::Directory(BTreeMap::from([(
            "hello",
            Object::Regular {
                executable: true,
                contents: b"#!/bin/sh\n".to_vec(),
            },
        )]));
        Object::Directory(BTreeMap::from([
            ("bin", bin),
            ("component.wasm", file("\0asm")),
            ("lib", Object::Symlink("bin")),
        ]))
    }

    // The NAR of a file hashes as `nix hash path` hashes a file holding `hello\n`.
    #[test]
    fn file_hashes_as_nix_hashes_it() {
        let nar = nar(&file("hello\n"));
        let mut hashed = Hashed::new(&nar[..]);
        let mut parser = Parser::new(&mut hashed);
        block_on(async { while parser.next().await.expect("an object").is_some() {} });
        let (hash, len) = hashed.finish();
        // sha256-HDfQGvQL4ugGkd48w99EN3ppmvuxfGjwgJZLL9Bx/BM=
        assert_eq!(
            hex::encode(hash),
            "1c37d01af40be2e80691de3cc3df44377a699afbb17c68f080964b2fd071fc13"
        );
        assert_eq!(len, nar.len() as u64);
    }

    // A tree reads as each object with its path, a file's contents through `contents` or read
    // past, and the parser reads nothing after the NAR.
    #[test]
    fn tree_reads_each_object_in_order() {
        let mut bytes = nar(&tree());
        bytes.extend_from_slice(b"after");
        let mut reader = &bytes[..];
        let mut parser = Parser::new(&mut reader);
        let mut read = Vec::new();
        let mut wasm = Vec::new();
        block_on(async {
            while let Some((path, node)) = parser.next().await.expect("an object") {
                if path == "component.wasm" {
                    parser
                        .contents()
                        .read_to_end(&mut wasm)
                        .await
                        .expect("the contents");
                }
                read.push((path, node));
            }
        });
        assert_eq!(
            read,
            [
                (String::new(), Node::Directory),
                ("bin".to_owned(), Node::Directory),
                (
                    "bin/hello".to_owned(),
                    Node::Regular {
                        executable: true,
                        size: 10
                    }
                ),
                (
                    "component.wasm".to_owned(),
                    Node::Regular {
                        executable: false,
                        size: 4
                    }
                ),
                (
                    "lib".to_owned(),
                    Node::Symlink {
                        target: "bin".to_owned()
                    }
                ),
            ]
        );
        assert_eq!(wasm, b"\0asm");
        assert_eq!(reader, b"after");
    }

    // Content that is not a NAR is refused, and one cut short fails to read.
    #[test]
    fn other_content_is_refused() {
        let mut other = Vec::new();
        wire::put_string(&mut other, "nix-archive-2");
        let refused = block_on(Parser::new(&other[..]).next());
        assert!(matches!(refused, Err(Error::Nar(_))), "{refused:?}");

        let whole = nar(&tree());
        let cut = &whole[..whole.len() - 8];
        let mut parser = Parser::new(cut);
        let read = block_on(async {
            loop {
                match parser.next().await {
                    Ok(Some(_)) => {}
                    other => return other,
                }
            }
        });
        assert!(matches!(read, Err(Error::Source(_))), "{read:?}");
    }
}
