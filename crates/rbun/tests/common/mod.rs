//! Shared harness for the ported rquickjs tests.
//!
//! Bun runs one VM per thread and never tears it down, so every test runs
//! its JavaScript on a single dedicated thread: `test_with` / `js_thread`
//! ship a closure there and block for the result (panics are propagated so
//! `#[should_panic]` keeps working). Tests therefore share one global scope —
//! use distinct global names.

#![allow(dead_code)]

use std::path::PathBuf;
use std::process::Command;

/// Workspace repository root (`rbun/`), two levels above this crate.
pub fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

/// Run git in the submodule with Bun's source.
pub fn bun_source_git(arguments: &[&str]) -> String {
    let source = repo_root().join("packages/com/github/oven-sh/bun/src");
    let output = Command::new("git").arg("-C").arg(source).args(arguments).output().expect("run git");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

/// The Bun executable to compare with, which has to be the release that the
/// submodule is pinned to: `RBUN_REFERENCE_BUN`, or else the `bun` on `PATH`.
pub fn reference_bun() -> PathBuf {
    let bun = std::env::var_os("RBUN_REFERENCE_BUN").map_or_else(|| PathBuf::from("bun"), PathBuf::from);
    let pinned = bun_source_git(&["rev-parse", "HEAD"]);
    // Such as `1.5.0+9749a871a`.
    let reported = match Command::new(&bun).arg("--revision").output() {
        Ok(output) => String::from_utf8_lossy(&output.stdout).trim().to_string(),
        Err(error) => error.to_string(),
    };
    let matches = reported.rsplit_once('+').is_some_and(|(_, sha)| sha.len() >= 7 && pinned.starts_with(sha));
    assert!(
        matches,
        "the tests compare with the Bun release of commit {}, but {} --revision gives {reported:?}: \
         install that release, or set RBUN_REFERENCE_BUN to it",
        pinned.trim(),
        bun.display()
    );
    bun
}

use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::thread;

use rbun::{Context, Ctx, Runtime};

type Job = Box<dyn FnOnce() + Send + 'static>;

const JS_THREAD: &str = "rbun-test-js";
/// The last panic on the JS thread.
static PANIC: Mutex<String> = Mutex::new(String::new());

fn sender() -> &'static Mutex<mpsc::Sender<Job>> {
    static SENDER: OnceLock<Mutex<mpsc::Sender<Job>>> = OnceLock::new();
    SENDER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        // The thread belongs to no test, so libtest cannot show what it prints.
        // `js_thread` prints the message where it can.
        let default_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| match thread::current().name() {
            Some(JS_THREAD) => *PANIC.lock().unwrap() = info.to_string(),
            _ => default_hook(info),
        }));
        thread::Builder::new()
            .name(JS_THREAD.into())
            .stack_size(16 * 1024 * 1024)
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    job();
                }
            })
            .expect("spawn JS thread");
        Mutex::new(tx)
    })
}

/// Run `f` on the JS thread and return its result (re-panicking here if it
/// panicked there).
pub fn js_thread<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    sender()
        .lock()
        .unwrap()
        .send(Box::new(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
            let _ = tx.send(result.map_err(|payload| (payload, PANIC.lock().unwrap().clone())));
        }))
        .expect("JS thread alive");
    match rx.recv().expect("JS thread result") {
        Ok(value) => value,
        Err((payload, message)) => {
            eprintln!("{message}");
            std::panic::resume_unwind(payload)
        }
    }
}

/// rquickjs' `test_with`: a runtime + full context, on the JS thread.
pub fn test_with<F, R>(f: F) -> R
where
    F: for<'js> FnOnce(Ctx<'js>) -> R + Send + 'static,
    R: Send + 'static,
{
    js_thread(move || {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        ctx.with(f)
    })
}

/// Run an async block on the JS thread inside a current-thread tokio
/// runtime (rquickjs' `async_test_case!` shape).
#[macro_export]
macro_rules! async_test_case {
    ($name:ident => ($rt:ident, $ctx:ident) { $($t:tt)* }) => {
        #[test]
        fn $name() {
            $crate::common::js_thread(|| {
                let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                let set = tokio::task::LocalSet::new();
                set.block_on(&tokio, async {
                    let $rt = rbun::AsyncRuntime::new().unwrap();
                    let $ctx = rbun::AsyncContext::full(&$rt).await.unwrap();
                    $($t)*
                })
            })
        }
    };
}

/// Run an async block on the JS thread (for `#[tokio::test]`-style tests).
pub fn block_on<F, Fut, R>(f: F) -> R
where
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = R>,
    R: Send + 'static,
{
    js_thread(move || {
        let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let set = tokio::task::LocalSet::new();
        set.block_on(&tokio, f())
    })
}
