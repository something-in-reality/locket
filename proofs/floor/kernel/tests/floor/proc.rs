//! `locket:proc/programs`: programs a grant names, over `tokio::process`.

use floor::bindings::locket::plug::types::Refusal;
use floor::{Instance, State};
use wasmtime_wasi::WasiCtx;

/// The guest's instance, granted `cat`, `sh` and `false`.
async fn proc() -> Instance<State> {
    let mut state = super::state(WasiCtx::builder().build());
    state.programs = ["cat", "sh", "false"].map(String::from).to_vec();
    super::start("proc", state).await
}

// A megabyte written to `cat`'s standard input comes back on its standard output.
#[tokio::test(flavor = "multi_thread")]
async fn a_megabyte_pipes_through_cat() {
    let instance = proc().await;
    let pipe = instance.func::<(u32,), (Result<u32, String>,)>("pipe").await.expect("`pipe`");
    let (piped,) = instance.call_func(pipe, (1 << 20,)).await.expect("the guest answers");
    assert_eq!(piped, Ok(1 << 20));
}

// A program's standard error and exit status reach the guest.
#[tokio::test(flavor = "multi_thread")]
async fn standard_error_and_the_exit_status_are_read() {
    let instance = proc().await;
    let stderr = instance.func::<(String,), (Result<(String, i32), Refusal>,)>("stderr").await;
    let stderr = stderr.expect("`stderr`");
    let script = "echo out; echo oops >&2; exit 3".to_owned();
    let (ran,) = instance.call_func(stderr, (script,)).await.expect("the guest answers");
    let Ok((error, status)) = ran else { panic!("`sh` runs") };
    assert_eq!((error.as_str(), status), ("oops\n", 3));

    let status = instance.func::<(String,), (Result<i32, Refusal>,)>("status").await;
    let status = status.expect("`status`");
    let (ran,) = instance.call_func(status, ("false".to_owned(),)).await.expect("the guest answers");
    assert!(matches!(ran, Ok(1)));
}

// A program the grant does not name is refused for good.
#[tokio::test(flavor = "multi_thread")]
async fn a_program_not_granted_is_rejected() {
    let instance = proc().await;
    let status = instance.func::<(String,), (Result<i32, Refusal>,)>("status").await;
    let status = status.expect("`status`");
    let (ran,) = instance.call_func(status, ("ls".to_owned(),)).await.expect("the guest answers");
    assert!(matches!(ran, Err(Refusal::Reject(_))));
}
