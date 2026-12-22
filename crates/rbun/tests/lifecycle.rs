//! Calls that end a program, or that use up the runtime. Each needs a process of
//! its own: a test here starts this executable again, for one of the ignored tests.

mod common;

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use common::js_thread;
use rbun::promise::Promised;
use rbun::{Ctx, Function, IntoJs, Result, Runtime, RuntimeOptions};

fn run_child(name: &str) -> Output {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args([name, "--exact", "--ignored", "--nocapture"]).env("NO_COLOR", "1").output().unwrap()
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

/// A promise for `text` that another thread settles soon.
fn later<'js>(ctx: Ctx<'js>, text: String) -> Result<rbun::Value<'js>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        tx.send(text).unwrap();
    });
    Promised(async move { rx.await.unwrap() }).into_js(&ctx)
}

fn program() -> Runtime {
    let cwd = std::env::current_dir().unwrap();
    Runtime::new_with(RuntimeOptions { entrypoint: Some(cwd.join("[eval]")), cwd, ..Default::default() }).unwrap()
}

fn define_later(rt: &Runtime) {
    rt.with(|ctx| ctx.globals().set("later", Function::new(ctx, later).unwrap()).unwrap());
}

/// Rust futures are part of the program, at its top level, after that, and in what
/// `beforeExit` starts.
#[test]
fn a_program_waits_for_rust_futures() {
    let output = run_child("child_program");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let printed: Vec<&str> = stdout.lines().filter_map(|line| line.split_once("program: ")).map(|(_, text)| text).collect();
    assert_eq!(printed, ["top level", "deferred", "event loop", "beforeExit", "exit"], "{output:?}");
    assert_eq!(output.status.code(), Some(7), "{output:?}");
}

#[test]
#[ignore = "the child of a_program_waits_for_rust_futures"]
fn child_program() {
    js_thread(|| {
        let rt = program();
        define_later(&rt);
        rt.with(|ctx| {
            let defer = Function::new(ctx, |function: Function<'_>| function.defer(())).unwrap();
            ctx.globals().set("defer", defer).unwrap();
        });
        rt.run_eval_source(
            r#"
            const print = (text) => console.log("program: " + text);
            process.once("beforeExit", () => { later("beforeExit").then(print) });
            process.on("exit", () => { print("exit"); process.exitCode = 7 });
            print(await later("top level"));
            await new Promise((resolve) => defer(() => { print("deferred"); resolve() }));
            later("event loop").then(print);
            "#,
        )
        .unwrap();
        rt.finish_process()
    })
}

/// An error that nothing handles ends the program, but not before the host says so. What
/// the host waits for until then still happens.
#[test]
fn a_host_future_goes_on_after_the_error_that_ends_the_program() {
    let output = run_child("child_program_with_an_error");
    assert!(String::from_utf8_lossy(&output.stdout).contains("program: the host went on"), "{output:?}");
    // Although the interval still runs.
    assert!(String::from_utf8_lossy(&output.stdout).contains("program: idle"), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stderr).contains("not handled"), "{output:?}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
}

#[test]
#[ignore = "the child of a_host_future_goes_on_after_the_error_that_ends_the_program"]
fn child_program_with_an_error() {
    js_thread(|| {
        let rt = program();
        let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let waited = tokio.block_on(async {
            let ctx = rbun::AsyncContext::full(&rbun::AsyncRuntime::new().unwrap()).await.unwrap();
            let waited = rbun::async_with!(ctx => |ctx| {
                assert!(!ctx.is_program_over());
                ctx.eval::<(), _>("setInterval(() => {}, 1000); setTimeout(() => { throw new Error('not handled') }, 1)").unwrap();
                let timer: rbun::Promise = ctx.eval("new Promise((resolve) => setTimeout(resolve, 50, 'the host went on'))").unwrap();
                timer.into_future::<String>().await.unwrap()
            });
            tokio::time::timeout(Duration::from_secs(10), waited).await
        });
        println!("program: {}", waited.unwrap_or("the host waited forever".into()));
        rt.with(|ctx| {
            ctx.run_until_idle();
            assert!(ctx.is_program_over());
        });
        tokio.block_on(async { rbun::AsyncRuntime::new().unwrap().idle().await });
        assert!(!rt.is_job_pending());
        println!("program: idle");
        rt.finish_process()
    })
}

/// Nothing is left that could go on with the panic, but the process must not succeed.
#[test]
fn a_program_fails_if_a_late_rust_future_panics() {
    let output = run_child("child_program_with_a_late_panic");
    assert!(String::from_utf8_lossy(&output.stderr).contains("a Rust function panicked"), "{output:?}");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
}

#[test]
#[ignore = "the child of a_program_fails_if_a_late_rust_future_panics"]
fn child_program_with_a_late_panic() {
    fn explode(ctx: Ctx<'_>) {
        ctx.spawn(async { panic!("from a late future") });
    }
    js_thread(|| {
        let rt = program();
        rt.with(|ctx| {
            ctx.globals().set("explode", Function::new(ctx, explode).unwrap()).unwrap();
            ctx.eval::<(), _>("process.once('beforeExit', explode)").unwrap();
        });
        rt.finish_process()
    })
}

/// Without a timer or socket of Bun's, only the Rust future keeps a test going.
#[test]
fn a_test_file_waits_for_rust_futures() {
    let output = run_child("child_test_file");
    assert!(output.status.success(), "{output:?}");
}

#[test]
#[ignore = "the child of a_test_file_waits_for_rust_futures"]
fn child_test_file() {
    js_thread(|| {
        let rt = Runtime::new_test_with(RuntimeOptions::default()).unwrap();
        define_later(&rt);
        let result = rt.run_test_file(fixture("bun_test/host.test.ts")).unwrap();
        assert!(result.passed(), "{result:?}");
        assert_eq!(result.pass, 2);
    })
}

/// As for every other call that runs script.
#[test]
fn a_panic_goes_on_after_the_test_file() {
    let output = run_child("child_test_file_with_a_panic");
    assert!(output.status.success(), "{output:?}");
}

#[test]
#[ignore = "the child of a_panic_goes_on_after_the_test_file"]
fn child_test_file_with_a_panic() {
    js_thread(|| {
        let rt = Runtime::new_test_with(RuntimeOptions::default()).unwrap();
        fn later(_text: String) {
            panic!("from a host function");
        }
        rt.with(|ctx| ctx.globals().set("later", Function::new(ctx, later).unwrap()).unwrap());
        let run = catch_unwind(AssertUnwindSafe(|| rt.run_test_file(fixture("bun_test/host.test.ts"))));
        assert_eq!(run.unwrap_err().downcast_ref::<&str>(), Some(&"from a host function"));
    })
}
