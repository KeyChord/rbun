//! Ported from rquickjs-core `src/value/promise.rs`, `src/persistent.rs` and
//! `src/runtime/async.rs` / `src/context/async.rs`.

mod common;

use common::{block_on, js_thread, test_with};
use rbun::context::EvalOptions;
use rbun::prelude::*;
use rbun::promise::Promised;
use rbun::{AsyncContext, AsyncRuntime, CatchResultExt, CaughtError, Context, Exception, Function, Object, Persistent, Promise, PromiseState, Runtime, Value, async_with};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

async fn set_timeout<'js>(cb: Function<'js>, number: f64) -> rbun::Result<()> {
    tokio::time::sleep(Duration::from_secs_f64(number / 1000.0)).await;
    cb.call::<_, ()>(())
}

#[test]
fn promise() {
    block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();

        async_with!(ctx => |ctx| {
            ctx.globals().set("setTimeoutRust", Func::from(Async(set_timeout))).unwrap();

            let func = ctx
                .eval::<Function, _>(
                    r"
                    (function(){
                        return new Promise((resolve) => {
                            setTimeoutRust(x => {
                                resolve(42)
                            },100)
                        })
                    })
                    ",
                )
                .catch(&ctx)
                .unwrap();
            let promise: Promise = func.call(()).unwrap();
            assert_eq!(promise.into_future::<i32>().await.catch(&ctx).unwrap(), 42);

            let func = ctx
                .eval::<Function, _>(
                    r"
                    (function(){
                        return new Promise((_,reject) => {
                            setTimeoutRust(x => {
                                reject(42)
                            },100)
                        })
                    })
                    ",
                )
                .catch(&ctx)
                .unwrap();
            let promise: Promise = func.call(()).unwrap();
            let err = promise.into_future::<()>().await.catch(&ctx);
            match err {
                Err(CaughtError::Value(v)) => {
                    assert_eq!(v.as_int().unwrap(), 42)
                }
                _ => panic!(),
            }
        })
        .await
    })
}

#[test]
fn promised() {
    block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();

        async_with!(ctx => |ctx| {
            let promised = Promised::from(async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                42
            });

            let function = ctx.eval::<Function,_>(r"
                (async function(v){
                    let val = await v;
                    if(val !== 42){
                        throw new Error('not correct value')
                    }
                })
            ").catch(&ctx).unwrap();

            function.call::<_,Promise>((promised,)).unwrap().into_future::<()>().await.unwrap();

            let ctx_clone = ctx;
            let promised = Promised::from(async move {
                tokio::time::sleep(Duration::from_millis(100)).await;
                rbun::Result::<()>::Err(Exception::throw_message(&ctx_clone, "some_message"))
            });

            let function = ctx.eval::<Function,_>(r"
                (async function(v){
                    try{
                        await v;
                    }catch(e) {
                        if (e.message !== 'some_message'){
                            throw new Error('wrong error')
                        }
                        return
                    }
                    throw new Error('no error thrown')
                })
            ")
                .catch(&ctx)
                .unwrap();

            function.call::<_,Promise>((promised,)).unwrap().into_future::<()>().await.unwrap()
        })
        .await
    })
}

#[test]
fn promise_then() {
    static DID_EXECUTE: AtomicBool = AtomicBool::new(false);

    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        ctx.with(|ctx| {
            let (promise, resolve, _) = Promise::new(&ctx).unwrap();

            let cb = Func::new(|s: String| {
                assert_eq!(s, "FOO");
                DID_EXECUTE.store(true, Ordering::SeqCst);
            });

            assert_eq!(promise.state(), PromiseState::Pending);

            promise
                .get::<_, Function>("then")
                .catch(&ctx)
                .unwrap()
                .call::<_, ()>((This(promise.clone()), cb))
                .catch(&ctx)
                .unwrap();

            resolve.call::<_, ()>(("FOO",)).unwrap();
            assert_eq!(promise.state(), PromiseState::Resolved);

            while ctx.execute_pending_job() {}
            ctx.drain_microtasks();

            assert!(DID_EXECUTE.load(Ordering::SeqCst));
        })
    })
}

// ─── persistent.rs ───

/// Every runtime on a thread is the same Bun VM, so a persistent can always
/// be restored there; rquickjs' `UnrelatedRuntime` error cannot occur.
#[test]
#[ignore = "one VM per thread: there is no unrelated runtime to restore into"]
#[should_panic(expected = "UnrelatedRuntime")]
fn different_runtime() {
    js_thread(|| {
        let rt1 = Runtime::new().unwrap();
        let ctx = Context::full(&rt1).unwrap();

        let persistent_v = ctx.with(|ctx| {
            let v: Value = ctx.eval("1").unwrap();
            Persistent::save(&ctx, v)
        });

        let rt2 = Runtime::new().unwrap();
        let ctx = Context::full(&rt2).unwrap();
        ctx.with(|ctx| {
            let _ = persistent_v.clone().restore(&ctx).unwrap();
        });
    })
}

#[test]
fn different_context() {
    js_thread(|| {
        let rt1 = Runtime::new().unwrap();
        let ctx1 = Context::full(&rt1).unwrap();
        let ctx2 = Context::full(&rt1).unwrap();

        let persistent_v = ctx1.with(|ctx| {
            let v: Object = ctx.eval("({ a: 1 })").unwrap();
            Persistent::save(&ctx, v)
        });

        ctx2.with(|ctx| {
            let obj: Object = persistent_v.clone().restore(&ctx).unwrap();
            assert_eq!(obj.get::<_, i32>("a").unwrap(), 1);
        });
    })
}

#[test]
fn persistent_function() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let func = ctx.with(|ctx| {
            let func: Function = ctx.eval("a => a + 1").unwrap();
            Persistent::save(&ctx, func)
        });

        let res: i32 = ctx.with(|ctx| {
            let func = func.clone().restore(&ctx).unwrap();
            func.call((2,)).unwrap()
        });
        assert_eq!(res, 3);

        let ctx2 = Context::full(&rt).unwrap();
        let res: i32 = ctx2.with(|ctx| {
            let func = func.restore(&ctx).unwrap();
            func.call((0,)).unwrap()
        });
        assert_eq!(res, 1);
    })
}

#[test]
fn persistent_value() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let persistent_v = ctx.with(|ctx| {
            let v: Value = ctx.eval("1").unwrap();
            Persistent::save(&ctx, v)
        });

        ctx.with(|ctx| {
            let v = persistent_v.clone().restore(&ctx).unwrap();
            ctx.globals().set("v", v).unwrap();
            let eq: Value = ctx.eval("v == 1").unwrap();
            assert!(eq.as_bool().unwrap());
        });
    })
}

// ─── runtime/async.rs ───

async_test_case!(basic => (_rt, ctx) {
    async_with!(&ctx => |ctx|{
        let res: i32 = ctx.eval("1 + 1").unwrap();
        assert_eq!(res,2i32);
    }).await;
});

async_test_case!(sleep_closure => (_rt, ctx) {
    let mut a = 1;
    let a_ref = &mut a;

    async_with!(&ctx => |ctx|{
        tokio::time::sleep(Duration::from_secs_f64(0.01)).await;
        ctx.globals().set("foo","bar").unwrap();
        *a_ref += 1;
    }).await;
    assert_eq!(a,2);
});

async_test_case!(drive => (rt, ctx) {
    tokio::task::spawn_local(rt.drive());

    // Give drive time to start.
    tokio::time::sleep(Duration::from_secs_f64(0.01)).await;

    let number = Arc::new(AtomicUsize::new(0));
    let number_clone = number.clone();

    async_with!(&ctx => |ctx|{
        ctx.spawn(async move {
            tokio::task::yield_now().await;
            number_clone.store(1,Ordering::SeqCst);
        });
    }).await;
    assert_eq!(number.load(Ordering::SeqCst),0);
    // Give drive time to finish the task.
    tokio::time::sleep(Duration::from_secs_f64(0.01)).await;
    assert_eq!(number.load(Ordering::SeqCst),1);
});

async_test_case!(no_drive => (_rt, ctx) {
    let number = Arc::new(AtomicUsize::new(0));
    let number_clone = number.clone();

    async_with!(&ctx => |ctx|{
        ctx.spawn(async move {
            tokio::task::yield_now().await;
            number_clone.store(1,Ordering::SeqCst);
        });
    }).await;
    assert_eq!(number.load(Ordering::SeqCst),0);
    tokio::time::sleep(Duration::from_secs_f64(0.01)).await;
    assert_eq!(number.load(Ordering::SeqCst),0);
});

async_test_case!(idle => (rt, ctx) {
    let number = Arc::new(AtomicUsize::new(0));
    let number_clone = number.clone();

    async_with!(&ctx => |ctx|{
        ctx.spawn(async move {
            tokio::task::yield_now().await;
            number_clone.store(1,Ordering::SeqCst);
        });
    }).await;
    assert_eq!(number.load(Ordering::SeqCst),0);
    rt.idle().await;
    assert_eq!(number.load(Ordering::SeqCst),1);
});

async_test_case!(recursive_spawn => (_rt, ctx) {
    use tokio::sync::oneshot;

    async_with!(&ctx => |ctx|{
        let ctx_clone = ctx;
        let (tx,rx) = oneshot::channel::<()>();
        let (tx2,rx2) = oneshot::channel::<()>();
        ctx.spawn(async move {
            tokio::task::yield_now().await;

            let ctx = ctx_clone;

            ctx_clone.spawn(async move {
                tokio::task::yield_now().await;
                ctx.spawn(async move {
                    tokio::task::yield_now().await;
                    tx2.send(()).unwrap();
                    tokio::task::yield_now().await;
                });
                tokio::task::yield_now().await;
                tx.send(()).unwrap();
            });

            for _ in 0..32{
                ctx_clone.spawn(async move {})
            }
        });
        tokio::time::timeout(Duration::from_millis(500), rx).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_millis(500), rx2).await.unwrap().unwrap();
    }).await;
});

async_test_case!(recursive_spawn_from_script => (rt, ctx) {
    static COUNT: AtomicUsize = AtomicUsize::new(0);
    static SCRIPT: &str = r#"
    async function main() {
      setTimeoutSpawn(() => {
        inc_count()
        setTimeoutSpawn(async () => {
            inc_count()
        }, 100);
      }, 100);
    }

    main().catch(print);
    "#;

    fn inc_count(){
        COUNT.fetch_add(1,Ordering::Relaxed);
    }

    fn set_timeout_spawn<'js>(ctx: rbun::Ctx<'js>, callback: Function<'js>, millis: usize) -> rbun::Result<()> {
        ctx.spawn(async move {
            tokio::time::sleep(Duration::from_millis(millis as u64)).await;
            callback.call::<_, ()>(()).unwrap();
        });

        Ok(())
    }

    async_with!(ctx => |ctx|{
        let res: rbun::Result<Promise> = (|| {
            let globals = ctx.globals();

            globals.set("inc_count", Func::from(inc_count))?;
            globals.set("setTimeoutSpawn", Func::from(set_timeout_spawn))?;
            let options = EvalOptions{
                promise: true,
                strict: false,
            };

            ctx.eval_with_options(SCRIPT, options)?
        })();

        match res.catch(&ctx){
            Ok(promise) => {
                if let Err(err) = promise.into_future::<Value>().await.catch(&ctx){
                    eprintln!("{}", err)
                }
            },
            Err(err) => {
                eprintln!("{}", err)
            },
        };
    })
    .await;

    rt.idle().await;

    assert_eq!(COUNT.load(Ordering::Relaxed),2);
});

// ─── context/async.rs ───

#[test]
fn base_async_context() {
    block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        async_with!(&ctx => |ctx|{
            ctx.globals();
        })
        .await;
    })
}

#[test]
fn async_clone_ctx() {
    block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();

        let ctx_clone = ctx;

        ctx.with(|ctx| {
            let val: i32 = ctx.eval(r#"1+1"#).unwrap();
            assert_eq!(val, 2);
        })
        .await;

        ctx_clone
            .with(|ctx| {
                let val: i32 = ctx.eval(r#"1+1"#).unwrap();
                assert_eq!(val, 2);
            })
            .await;
    })
}

#[test]
fn test_with_helper() {
    let n: i32 = test_with(|ctx| ctx.eval("40 + 2").unwrap());
    assert_eq!(n, 42);
}

// ─── rbun's own ───

/// A promise that nothing can settle any more is an error, not a hang.
#[test]
fn finish_a_promise_that_never_settles() {
    test_with(|ctx| {
        let promise: Promise = ctx.eval("new Promise(() => {})").unwrap();
        assert!(matches!(promise.finish::<()>(), Err(rbun::Error::WouldBlock)));
    })
}

/// Nor does a future help that itself waits for such a promise.
#[test]
fn finish_when_only_futures_wait_for_promises() {
    test_with(|ctx| {
        let (inner, resolve, _) = Promise::new(&ctx).unwrap();
        let outer = Promised(async move { inner.into_future::<i32>().await.unwrap() });
        let outer: Promise = ctx.eval::<Function, _>("(promise) => promise").unwrap().call((outer,)).unwrap();
        assert!(matches!(outer.finish::<i32>(), Err(rbun::Error::WouldBlock)));
        ctx.run_until_idle();
        resolve.call::<_, ()>((42,)).unwrap();
        assert_eq!(outer.finish::<i32>().unwrap(), 42);
    })
}

/// Script settles the promise while nothing drives the loop.
#[test]
fn a_settled_promise_wakes_an_executor_of_its_own() {
    struct Flag(AtomicBool);
    impl std::task::Wake for Flag {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    test_with(|ctx| {
        let (promise, resolve, _) = Promise::new(&ctx).unwrap();
        let mut future = std::pin::pin!(promise.into_future::<i32>());
        let woken = Arc::new(Flag(AtomicBool::new(true)));
        let waker = woken.clone().into();
        let mut cx = std::task::Context::from_waker(&waker);
        while woken.0.swap(false, Ordering::SeqCst) {
            assert!(future.as_mut().poll(&mut cx).is_pending());
        }
        resolve.call::<_, ()>((5,)).unwrap();
        assert!(woken.0.load(Ordering::SeqCst));
        assert!(matches!(future.poll(&mut cx), std::task::Poll::Ready(Ok(5))));
    })
}

/// `finish` also runs the futures that the promise waits for.
#[test]
fn finish_waits_for_host_futures() {
    test_with(|ctx| {
        let (tx, rx) = tokio::sync::oneshot::channel::<i32>();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(30));
            tx.send(42).unwrap();
        });
        let promised = Promised(async move { rx.await.unwrap() });
        let double: Function = ctx.eval("async (value) => (await value) * 2").unwrap();
        let promise: Promise = double.call((promised,)).unwrap();
        assert_eq!(promise.finish::<i32>().unwrap(), 84);
    })
}

/// An executor that knows nothing of Bun can wait for a promise too.
#[test]
fn a_promise_drives_the_loop_without_async_with() {
    test_with(|ctx| {
        let promise: Promise = ctx.eval("new Promise((resolve) => setTimeout(resolve, 20, 'done'))").unwrap();
        let tokio = tokio::runtime::Builder::new_current_thread().build().unwrap();
        assert_eq!(tokio.block_on(promise.into_future::<String>()).unwrap(), "done");
    })
}

/// A future that panics is gone afterwards. The others go on.
#[test]
fn a_panic_in_a_spawned_future_leaves_the_others() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let finished = Arc::new(AtomicBool::new(false));
        rt.with(|ctx| {
            let (tx, rx) = tokio::sync::oneshot::channel::<()>();
            ctx.spawn(async { panic!("from a spawned future") });
            let finished = finished.clone();
            ctx.spawn(async move {
                rx.await.unwrap();
                finished.store(true, Ordering::SeqCst);
            });
            let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.run_until_idle())).unwrap_err();
            assert_eq!(panic.downcast_ref::<&str>(), Some(&"from a spawned future"));
            tx.send(()).unwrap();
            ctx.run_until_idle();
        });
        assert!(finished.load(Ordering::SeqCst));
        assert!(!rt.is_job_pending());
    })
}

/// `idle` does not wait for a future whose tokio runtime is gone, and its waker too.
#[test]
fn a_future_that_nothing_can_wake() {
    // In one go, because other tests use the same thread and leave timers behind.
    js_thread(|| {
        for _ in 0..2 {
            let tokio = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            tokio.block_on(async {
                let rt = AsyncRuntime::new().unwrap();
                let ctx = AsyncContext::full(&rt).await.unwrap();
                tokio::time::timeout(Duration::from_secs(5), rt.idle()).await.unwrap();
                async_with!(ctx => |ctx| {
                    let (tx, rx) = tokio::sync::oneshot::channel();
                    ctx.spawn(async move {
                        tx.send(()).unwrap();
                        loop {
                            tokio::task::yield_now().await;
                        }
                    });
                    rx.await.unwrap();
                })
                .await;
            });
        }
        assert!(!Runtime::new().unwrap().is_job_pending());
    });
}

/// The modules that `eval_promise` makes are not kept.
#[test]
fn eval_promise_leaves_nothing_behind() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.with(|ctx| {
            let run = |source: String| ctx.eval_promise(source).unwrap().finish::<Object>().unwrap();
            assert_eq!(run("export const a = await Promise.resolve(1)".into()).get::<_, i32>("a").unwrap(), 1);
            ctx.run_gc();
            let before = rt.handle_count();
            for i in 0..50 {
                run(format!("export default {i}"));
            }
            ctx.run_gc();
            assert!(rt.handle_count() <= before + 5, "{before} -> {}", rt.handle_count());
        })
    })
}
