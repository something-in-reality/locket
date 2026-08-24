//! The surface against real processes. `sh` appears as a program among
//! programs, and the crate itself never reaches a shell.

use std::time::Duration;

use proc::{Command, Error, Item, Stream};

/// What every run here that is meant to finish is given: long enough that a
/// loaded machine finishes inside it, short enough that a hang is a failing
/// test rather than a hanging one.
const DEADLINE: Duration = Duration::from_secs(30);

/// What a run meant to be killed is given.
const BRIEF: Duration = Duration::from_millis(200);

// The items of a run, in arrival order.
async fn collect(cmd: &mut Command) -> Vec<Item> {
    let mut run = cmd.stream().expect("spawn");
    let mut items = Vec::new();
    while let Some(item) = run.next().await {
        items.push(item.expect("read"));
    }
    items
}

#[tokio::test]
async fn successful_run_returns_its_stdout() {
    let out = Command::new("echo", DEADLINE)
        .arg("hello")
        .output()
        .await
        .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "hello\n");
}

#[tokio::test]
async fn arguments_reach_the_child_unexpanded() {
    let out = Command::new("echo", DEADLINE)
        .arg("$HOME *; echo surprise")
        .output()
        .await
        .expect("run");
    assert_eq!(
        String::from_utf8(out).expect("utf-8"),
        "$HOME *; echo surprise\n"
    );
}

#[tokio::test]
async fn failing_command_carries_its_stderr() {
    let err = Command::new("sh", DEADLINE)
        .args(["-c", "echo 'the tool objects' >&2; exit 3"])
        .output()
        .await
        .expect_err("nonzero exit");
    let Error::Exit {
        command,
        status,
        stderr,
        ..
    } = &err
    else {
        panic!("expected an exit refusal, got {err:?}");
    };
    assert!(command.starts_with("\"sh\" \"-c\" "), "{command}");
    assert_eq!(status.code(), Some(3));
    assert_eq!(stderr, b"the tool objects\n");
    assert!(err.to_string().contains("the tool objects"), "{err}");
}

#[tokio::test]
async fn missing_program_reports_that_it_did_not_start() {
    let err = Command::new("belmont-no-such-program", DEADLINE)
        .output()
        .await
        .expect_err("no such program");
    assert!(matches!(err, Error::Spawn { .. }), "{err:?}");
}

#[tokio::test]
async fn environment_and_working_directory_reach_the_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("marker"), "").expect("marker");
    let out = Command::new("sh", DEADLINE)
        .args(["-c", "printf '%s %s' \"$BELMONT_PROC\" \"$(ls)\""])
        .env("BELMONT_PROC", "seeded")
        .current_dir(dir.path())
        .output()
        .await
        .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "seeded marker");
}

#[tokio::test]
async fn streamed_run_delivers_lines_then_status() {
    let items = collect(
        Command::new("sh", DEADLINE).args(["-c", "echo one; echo two >&2; echo three; exit 7"]),
    )
    .await;
    let (last, lines) = items.split_last().expect("at least the status");
    let Item::Exit(status) = last else {
        panic!("expected the status last, got {last:?}");
    };
    assert_eq!(status.code(), Some(7));
    let text = |want: Stream| {
        lines
            .iter()
            .filter_map(|item| match item {
                Item::Line { stream, text } if *stream == want => Some(text.as_str()),
                Item::Line { .. } => None,
                Item::Exit(_) => panic!("a status before the lines ended"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(text(Stream::Stdout), ["one", "three"]);
    assert_eq!(text(Stream::Stderr), ["two"]);
}

// A line is never lost, and an `Err` from a stream is a genuine I/O failure and
// nothing else.
#[tokio::test]
async fn non_utf8_line_arrives_with_replacement_characters() {
    let mut run = Command::new("sh", DEADLINE)
        .args(["-c", r"printf 'before\n\377\nafter\n'"])
        .stream()
        .expect("spawn");
    let mut lines = Vec::new();
    let mut exits = 0;
    while let Some(item) = run.next().await {
        match item.expect("a line is decoded, never refused") {
            Item::Line { text, .. } => lines.push(text),
            Item::Exit(_) => exits += 1,
        }
    }
    assert_eq!(lines, ["before", "\u{fffd}", "after"]);
    assert_eq!(exits, 1);
}

#[tokio::test]
async fn final_line_without_a_newline_arrives_before_the_status() {
    let items = collect(Command::new("sh", DEADLINE).args(["-c", "printf 'no terminator'"])).await;
    let (last, lines) = items.split_last().expect("at least the status");
    assert!(matches!(last, Item::Exit(_)), "{last:?}");
    assert_eq!(
        lines,
        [Item::Line {
            stream: Stream::Stdout,
            text: "no terminator".to_owned(),
        }]
    );
}

#[tokio::test]
async fn closed_stdout_leaves_stderr_flowing() {
    let items = collect(
        Command::new("sh", DEADLINE)
            .args(["-c", "exec 1>&-; echo early >&2; sleep 0.1; echo late >&2"]),
    )
    .await;
    let (last, lines) = items.split_last().expect("at least the status");
    assert!(matches!(last, Item::Exit(_)), "{last:?}");
    assert_eq!(
        lines
            .iter()
            .map(|item| match item {
                Item::Line { stream, text } => (*stream, text.as_str()),
                Item::Exit(_) => panic!("a status before the lines ended"),
            })
            .collect::<Vec<_>>(),
        [(Stream::Stderr, "early"), (Stream::Stderr, "late")]
    );
}

#[tokio::test]
async fn stream_ends_after_one_status() {
    let mut run = Command::new("echo", DEADLINE)
        .arg("done")
        .stream()
        .expect("spawn");
    let mut statuses = 0;
    while let Some(item) = run.next().await {
        if let Item::Exit(_) = item.expect("read") {
            statuses += 1;
        }
    }
    assert_eq!(statuses, 1);
    assert!(run.next().await.is_none());
}

#[tokio::test]
async fn dropped_run_kills_its_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    drop(
        Command::new("sh", DEADLINE)
            .args(["-c", "sleep 0.2; touch marker"])
            .current_dir(dir.path())
            .stream()
            .expect("spawn"),
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !dir.path().join("marker").exists(),
        "the child outlived its handle"
    );
}

#[tokio::test]
async fn stream_names_itself() {
    assert_eq!(Stream::Stdout.to_string(), "stdout");
    assert_eq!(Stream::Stderr.to_string(), "stderr");
}

#[test]
fn error_is_send_and_sync() {
    fn assert<E: std::error::Error + Send + Sync + 'static>() {}
    assert::<Error>();
}

// The bytes of a pipe, and the refusal it ends on.
async fn drain(cmd: &mut Command) -> (Vec<u8>, Option<Error>) {
    let mut pipe = cmd.pipe().expect("spawn");
    let mut bytes = Vec::new();
    while let Some(chunk) = pipe.next().await {
        match chunk {
            Ok(chunk) => bytes.extend_from_slice(&chunk),
            Err(err) => return (bytes, Some(err)),
        }
    }
    (bytes, None)
}

#[tokio::test]
async fn piped_run_delivers_its_stdout_as_bytes() {
    let (bytes, err) = drain(Command::new("sh", DEADLINE).args(["-c", r"printf 'a\377b'"])).await;
    assert_eq!(bytes, b"a\xffb");
    assert!(err.is_none(), "{err:?}");
}

// The whole point of the shape: a run that died part way ends on a refusal
// rather than on the end of its bytes, so a consumer never reads a truncated
// run as a whole one.
#[tokio::test]
async fn piped_run_that_exits_nonzero_ends_on_its_refusal() {
    let (bytes, err) = drain(Command::new("sh", DEADLINE).args([
        "-c",
        "printf 'partial'; echo 'the tool objects' >&2; exit 4",
    ]))
    .await;
    assert_eq!(bytes, b"partial");
    let Some(Error::Exit {
        command,
        status,
        stderr,
        ..
    }) = &err
    else {
        panic!("expected an exit refusal, got {err:?}");
    };
    assert!(command.starts_with("\"sh\" \"-c\" "), "{command}");
    assert_eq!(status.code(), Some(4));
    assert_eq!(stderr, b"the tool objects\n");
}

// A child writing more stderr than a pipe buffer holds still finishes, because
// both streams are drained together.
#[tokio::test]
async fn piped_run_drains_stderr_beside_stdout() {
    let (bytes, err) = drain(Command::new("sh", DEADLINE).args([
        "-c",
        "for i in $(seq 1 4000); do echo 'padding padding padding padding' >&2; done; \
         printf 'done'",
    ]))
    .await;
    assert_eq!(bytes, b"done");
    assert!(err.is_none(), "{err:?}");
}

#[tokio::test]
async fn pipe_ends_after_its_child() {
    let mut pipe = Command::new("echo", DEADLINE)
        .arg("done")
        .pipe()
        .expect("spawn");
    let mut bytes = Vec::new();
    while let Some(chunk) = pipe.next().await {
        bytes.extend_from_slice(&chunk.expect("read"));
    }
    assert_eq!(bytes, b"done\n");
    assert!(pipe.next().await.is_none());
}

#[tokio::test]
async fn dropped_pipe_kills_its_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    drop(
        Command::new("sh", DEADLINE)
            .args(["-c", "sleep 0.2; touch marker"])
            .current_dir(dir.path())
            .pipe()
            .expect("spawn"),
    );
    tokio::time::sleep(Duration::from_millis(800)).await;
    assert!(
        !dir.path().join("marker").exists(),
        "the child outlived its handle"
    );
}

#[tokio::test]
async fn a_file_on_stdin_reaches_the_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("document");
    std::fs::write(&path, "the document\n").expect("write");
    let out = Command::new("cat", DEADLINE)
        .stdin(std::fs::File::open(&path).expect("open"))
        .output()
        .await
        .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "the document\n");
}

#[tokio::test]
async fn a_command_reads_nothing_on_stdin_by_default() {
    let out = Command::new("cat", DEADLINE).output().await.expect("run");
    assert!(out.is_empty(), "{out:?}");
}

// The bound is the whole run's, and a child still going at it is killed: the
// one property every verb in the workspace rests its own deadline on.
#[tokio::test]
async fn run_past_its_deadline_is_refused_and_its_child_killed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let err = Command::new("sh", BRIEF)
        .args(["-c", "sleep 5; touch marker"])
        .current_dir(dir.path())
        .output()
        .await
        .expect_err("the deadline fires");
    let Error::Deadline { command, deadline } = &err else {
        panic!("expected a deadline refusal, got {err:?}");
    };
    assert!(command.starts_with("\"sh\" \"-c\" "), "{command}");
    assert_eq!(*deadline, BRIEF);

    tokio::time::sleep(Duration::from_secs(6)).await;
    assert!(
        !dir.path().join("marker").exists(),
        "the child outlived its deadline"
    );
}

// A streamed run holds the same bound: the lines already delivered stand, the
// deadline is the last item, and nothing arrives after it.
#[tokio::test]
async fn streamed_run_past_its_deadline_ends_on_the_refusal() {
    let mut run = Command::new("sh", BRIEF)
        .args(["-c", "echo first; sleep 5"])
        .stream()
        .expect("spawn");
    let mut lines = Vec::new();
    let mut refusal = None;
    while let Some(item) = run.next().await {
        match item {
            Ok(Item::Line { text, .. }) => lines.push(text),
            Ok(Item::Exit(status)) => panic!("expected no status, got {status}"),
            Err(err) => {
                refusal = Some(err);
                break;
            }
        }
    }
    assert_eq!(lines, ["first"]);
    assert!(
        matches!(refusal, Some(Error::Deadline { .. })),
        "{refusal:?}"
    );
    assert!(run.next().await.is_none());
}

// A pipe holds it too, so a consumer of a NAR never reads a stalled dump as a
// whole one.
#[tokio::test]
async fn piped_run_past_its_deadline_ends_on_the_refusal() {
    let (bytes, err) =
        drain(Command::new("sh", BRIEF).args(["-c", "printf 'partial'; sleep 5"])).await;
    assert_eq!(bytes, b"partial");
    assert!(matches!(err, Some(Error::Deadline { .. })), "{err:?}");
}

// The shape for a run whose streams are the caller's own: nothing is captured,
// and the exit is still the one refusal every subprocess fails under.
#[tokio::test]
async fn unread_run_reports_its_exit() {
    Command::new("sh", DEADLINE)
        .args(["-c", "echo the journal reads this"])
        .run()
        .await
        .expect("run");

    let err = Command::new("sh", DEADLINE)
        .args(["-c", "exit 5"])
        .run()
        .await
        .expect_err("nonzero exit");
    let Error::Exit { status, stderr, .. } = &err else {
        panic!("expected an exit refusal, got {err:?}");
    };
    assert_eq!(status.code(), Some(5));
    assert!(stderr.is_empty(), "{stderr:?}");
}

#[tokio::test]
async fn unread_run_past_its_deadline_is_refused() {
    let err = Command::new("sh", BRIEF)
        .args(["-c", "sleep 5"])
        .run()
        .await
        .expect_err("the deadline fires");
    assert!(matches!(err, Error::Deadline { .. }), "{err:?}");
}
