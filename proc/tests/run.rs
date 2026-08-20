//! The surface against real processes. `sh` appears as a program among
//! programs — the crate itself never reaches a shell.

use std::time::Duration;

use proc::{Command, Error, Item, Stream};

/// The items of a run, in arrival order.
async fn collect(cmd: &mut Command) -> Vec<Item> {
    let mut run = cmd.stream().expect("spawn");
    let mut items = Vec::new();
    while let Some(item) = run.next().await {
        items.push(item.expect("read"));
    }
    items
}

#[tokio::test]
async fn a_successful_run_returns_its_stdout() {
    let out = Command::new("echo")
        .arg("hello")
        .output()
        .await
        .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "hello\n");
}

#[tokio::test]
async fn arguments_reach_the_child_unexpanded() {
    let out = Command::new("echo")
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
async fn a_failing_command_carries_its_stderr() {
    let err = Command::new("sh")
        .args(["-c", "echo 'the tool objects' >&2; exit 3"])
        .output()
        .await
        .expect_err("nonzero exit");
    let Error::Exit {
        command,
        status,
        stderr,
    } = &err
    else {
        panic!("expected an exit refusal, got {err:?}");
    };
    assert!(command.starts_with("\"sh\" \"-c\" "), "{command}");
    assert_eq!(status.code(), Some(3));
    assert_eq!(stderr, b"the tool objects\n");
    assert!(err.to_string().contains("the tool objects"), "{err}");
}

#[test]
fn a_blocking_run_returns_its_stdout() {
    let out = Command::new("echo")
        .arg("hello")
        .output_blocking(Duration::from_secs(30))
        .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "hello\n");
}

/// The bound is the point: a program that started and stopped answering is
/// killed at the deadline rather than held forever.
#[test]
fn a_blocking_run_past_its_deadline_is_killed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let err = Command::new("sh")
        .args(["-c", "sleep 5; touch marker"])
        .current_dir(dir.path())
        .output_blocking(Duration::from_millis(200))
        .expect_err("the deadline");
    let Error::Timeout { command, within } = &err else {
        panic!("expected a deadline refusal, got {err:?}");
    };
    assert!(command.starts_with("\"sh\" \"-c\" "), "{command}");
    assert_eq!(*within, Duration::from_millis(200));
    assert!(err.to_string().contains("200ms"), "{err}");
    std::thread::sleep(Duration::from_secs(1));
    assert!(
        !dir.path().join("marker").exists(),
        "the child outlived its deadline"
    );
}

/// A blocking run from inside a runtime — how `lock` fetches, from a builder
/// pass that announced the block to the runtime.
#[tokio::test(flavor = "multi_thread")]
async fn a_blocking_run_is_safe_inside_a_runtime() {
    let out = tokio::task::block_in_place(|| {
        Command::new("echo")
            .arg("hello")
            .output_blocking(Duration::from_secs(30))
    })
    .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "hello\n");
}

#[tokio::test]
async fn a_missing_program_reports_that_it_did_not_start() {
    let err = Command::new("belmont-no-such-program")
        .output()
        .await
        .expect_err("no such program");
    assert!(matches!(err, Error::Spawn { .. }), "{err:?}");
}

#[tokio::test]
async fn the_environment_and_working_directory_reach_the_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("marker"), "").expect("marker");
    let out = Command::new("sh")
        .args(["-c", "printf '%s %s' \"$BELMONT_PROC\" \"$(ls)\""])
        .env("BELMONT_PROC", "seeded")
        .current_dir(dir.path())
        .output()
        .await
        .expect("run");
    assert_eq!(String::from_utf8(out).expect("utf-8"), "seeded marker");
}

#[tokio::test]
async fn a_streamed_run_delivers_lines_then_status() {
    let items =
        collect(Command::new("sh").args(["-c", "echo one; echo two >&2; echo three; exit 7"]))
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

/// Bytes that are not UTF-8 arrive as text with replacement characters, and
/// the run still reaches its status: a line is never lost, and an `Err` from a
/// stream is a genuine I/O failure and nothing else.
#[tokio::test]
async fn a_non_utf8_line_arrives_with_replacement_characters() {
    let mut run = Command::new("sh")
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
async fn a_final_line_without_a_newline_arrives_before_the_status() {
    let items = collect(Command::new("sh").args(["-c", "printf 'no terminator'"])).await;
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
async fn a_closed_stdout_leaves_stderr_flowing() {
    let items = collect(
        Command::new("sh").args(["-c", "exec 1>&-; echo early >&2; sleep 0.1; echo late >&2"]),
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
async fn a_stream_ends_after_one_status() {
    let mut run = Command::new("echo").arg("done").stream().expect("spawn");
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
async fn a_dropped_run_kills_its_child() {
    let dir = tempfile::tempdir().expect("tempdir");
    drop(
        Command::new("sh")
            .args(["-c", "sleep 0.2; touch marker"])
            .current_dir(dir.path())
            .stream()
            .expect("spawn"),
    );
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    assert!(
        !dir.path().join("marker").exists(),
        "the child outlived its handle"
    );
}

#[tokio::test]
async fn a_stream_names_itself() {
    assert_eq!(Stream::Stdout.to_string(), "stdout");
    assert_eq!(Stream::Stderr.to_string(), "stderr");
}

#[test]
fn the_error_is_send_and_sync() {
    fn assert<E: std::error::Error + Send + Sync + 'static>() {}
    assert::<Error>();
}
