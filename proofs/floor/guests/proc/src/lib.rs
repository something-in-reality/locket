//! Programs run through the kernel's `locket:proc/programs`: standard input written while
//! standard output is read, standard error read, and the exit status awaited.

use futures::join;
use wit_bindgen::StreamResult;

use locket::proc::programs::{self, Command};
use wire::{CHUNK, pattern};

wit_bindgen::generate!({ path: "wit", world: "floor:proc/guest", generate_all });

struct Proc;

export!(Proc);

/// Returns the command that runs `program` with `arguments`.
fn command(program: &str, arguments: &[&str]) -> Command {
    Command {
        program: program.to_owned(),
        arguments: arguments.iter().map(|&argument| argument.to_owned()).collect(),
        environment: Vec::new(),
        directory: None,
    }
}

/// Reads `stream` to its end.
async fn read_all(mut stream: wit_bindgen::StreamReader<u8>) -> Vec<u8> {
    let mut all = Vec::new();
    loop {
        let (result, chunk) = stream.read(Vec::with_capacity(CHUNK)).await;
        all.extend_from_slice(&chunk);
        if let StreamResult::Dropped = result {
            return all;
        }
    }
}

impl Guest for Proc {
    async fn pipe(size: u32) -> Result<u32, String> {
        let (mut input, stdin) = wit_stream::new();
        let (mut stdout, stderr, status) = programs::run(command("cat", &[]), stdin)
            .await
            .map_err(|refused| format!("{refused:?}"))?;
        drop(stderr);
        let size = u64::from(size);
        let write = async move {
            let mut sent = 0;
            while sent < size {
                let length = CHUNK.min((size - sent) as usize);
                if !input.write_all(pattern(sent, length)).await.is_empty() {
                    break;
                }
                sent += length as u64;
            }
        };
        let read = async move {
            let mut equal = 0u64;
            loop {
                let (result, chunk) = stdout.read(Vec::with_capacity(CHUNK)).await;
                if chunk != pattern(equal, chunk.len()) {
                    return Err(format!("the bytes at {equal} differ"));
                }
                equal += chunk.len() as u64;
                if let StreamResult::Dropped = result {
                    return Ok(equal);
                }
            }
        };
        let ((), equal) = join!(write, read);
        let code = status.await;
        if code != 0 {
            return Err(format!("`cat` exited {code}"));
        }
        Ok(equal? as u32)
    }

    async fn stderr(script: String) -> Result<(String, i32), Refusal> {
        let (input, stdin) = wit_stream::new();
        drop(input);
        let (stdout, stderr, status) =
            programs::run(command("sh", &["-c", &script]), stdin).await?;
        let (_, error) = join!(read_all(stdout), read_all(stderr));
        Ok((String::from_utf8_lossy(&error).into_owned(), status.await))
    }

    async fn status(program: String) -> Result<i32, Refusal> {
        let (input, stdin) = wit_stream::new();
        drop(input);
        let (stdout, stderr, status) = programs::run(command(&program, &[]), stdin).await?;
        drop((stdout, stderr));
        Ok(status.await)
    }
}
