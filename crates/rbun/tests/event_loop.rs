//! How the async driver shares a thread between Bun's event loop and the host
//! executor (tokio), for code that waits on both.

mod common;

use common::{block_on, test_with};
use rbun::{AsyncContext, AsyncRuntime, Ctx, Function, Promise, async_with};
use std::time::{Duration, Instant};

/// While Bun's event loop is alive, the driver keeps polling the host future
/// inside one poll of the tokio task. Tokio allows a task a fixed number of
/// channel and socket operations per poll, so without an exemption the host
/// future stopped receiving after that many, until the loop died down.
#[test]
fn a_host_channel_keeps_working_while_bun_holds_the_thread() {
    let (elapsed, received) = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<u32>();
        const MESSAGES: u32 = 1_000;
        std::thread::spawn(move || {
            for message in 0..MESSAGES {
                if tx.send(message).is_err() {
                    return;
                }
            }
        });
        async_with!(ctx => |ctx| {
            // Alive for 3 s, then free to end: a starved receiver resumes only
            // after that, so a hang shows up as a slow test, not a stuck one.
            // Tests share one thread and VM, so the timers are cleared at the end.
            let release: Function = ctx
                .eval("(() => { const timer = setInterval(() => {}, 1000); const limit = setTimeout(() => clearInterval(timer), 3000); return () => { clearInterval(timer); clearTimeout(limit); }; })()")
                .unwrap();
            let started = Instant::now();
            let mut received = 0;
            while received < MESSAGES {
                if rx.recv().await.is_none() {
                    break;
                }
                received += 1;
            }
            let elapsed = started.elapsed();
            release.call::<_, ()>(()).unwrap();
            (elapsed, received)
        })
        .await
    });
    assert_eq!(received, 1_000);
    assert!(
        elapsed < Duration::from_secs(2),
        "the host channel stalled while Bun held the thread: {elapsed:?}"
    );
}

/// A timer that does not hold the loop open (`unref`) still runs while the host
/// future waits on something else, as long as a keep-alive guard is held. Without
/// one, the driver gives the thread to tokio and the timer waits for the next poll.
#[test]
fn a_keep_alive_guard_runs_bun_timers_while_the_host_waits() {
    let (with_guard, without_guard) = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let mut ticks = Vec::new();
        for keep_alive in [true, false] {
            let count = async_with!(ctx => |ctx| {
                let guard = keep_alive.then(|| ctx.keep_event_loop_alive());
                let read: Function = ctx
                    .eval("(() => { let count = 0; const timer = setInterval(() => { count++; }, 10); timer.unref(); return () => { clearInterval(timer); return count; }; })()")
                    .unwrap();
                let (tx, rx) = tokio::sync::oneshot::channel::<()>();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(300));
                    let _ = tx.send(());
                });
                rx.await.unwrap();
                drop(guard);
                read.call::<_, u32>(()).unwrap()
            })
            .await;
            ticks.push(count);
        }
        (ticks[0], ticks[1])
    });
    assert!(
        with_guard >= 10,
        "an unref'd 10 ms timer ran {with_guard} times in 300 ms with the loop kept alive"
    );
    assert!(
        without_guard < with_guard / 2,
        "without a guard the timer is expected to wait for the next poll ({without_guard} vs {with_guard})"
    );
}

/// Dropping the guard releases the loop, so an idle runtime can finish.
#[test]
fn dropping_the_keep_alive_guard_lets_the_loop_go_idle() {
    let finished = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        ctx.with(|ctx| drop(ctx.keep_event_loop_alive())).await;
        tokio::time::timeout(Duration::from_secs(2), rt.idle()).await.is_ok()
    });
    assert!(finished, "the event loop stayed alive after the guard was dropped");
}

/// Bun's loop is alive, but it has nothing to do for long. A timer of tokio on the same
/// thread still fires in time.
#[test]
fn a_tokio_timer_fires_while_bun_holds_the_thread() {
    let elapsed = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        async_with!(ctx => |ctx| {
            let release: Function = ctx
                .eval("(() => { const timer = setTimeout(() => {}, 5000); return () => clearTimeout(timer); })()")
                .unwrap();
            let started = Instant::now();
            tokio::time::sleep(Duration::from_millis(50)).await;
            release.call::<_, ()>(()).unwrap();
            started.elapsed()
        })
        .await
    });
    assert!(elapsed < Duration::from_secs(2), "slept for {elapsed:?} instead of 50 ms");
}

/// The same with a guard, which lets the driver sleep for longer. Frequent events of Bun's
/// must not make it sleep for the full minute.
#[test]
fn a_tokio_timer_fires_in_time_with_a_keep_alive_guard() {
    let elapsed = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        async_with!(ctx => |ctx| {
            let _guard = ctx.keep_event_loop_alive();
            let limit: Function = ctx
                .eval("(() => { let count = 0; const often = setInterval(() => { if (++count === 100) clearInterval(often) }, 1); const limit = setTimeout(() => {}, 8000); return () => clearTimeout(limit); })()")
                .unwrap();
            let started = Instant::now();
            tokio::time::sleep(Duration::from_millis(400)).await;
            let elapsed = started.elapsed();
            limit.call::<_, ()>(()).unwrap();
            elapsed
        })
        .await
    });
    assert!(elapsed < Duration::from_secs(3), "slept for {elapsed:?} instead of 400 ms");
}

/// The timer that settles the promise is also the last thing that kept Bun's loop alive.
#[test]
fn the_last_event_of_the_loop_wakes_the_future() {
    let result = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let waited = async_with!(ctx => |ctx| {
            for i in 0..20 {
                let promise: rbun::Promise = ctx.eval(format!("new Promise((resolve) => setTimeout(resolve, 1, {i}))")).unwrap();
                assert_eq!(promise.into_future::<i32>().await.unwrap(), i);
            }
        });
        tokio::time::timeout(Duration::from_secs(10), waited).await
    });
    assert!(result.is_ok(), "a wakeup was lost");
}

/// Both `idle` and `drive` run Bun's timers.
#[test]
fn idle_and_drive_run_bun_timers() {
    let (idle, drive) = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let count = async |name: &'static str| ctx.with(move |ctx| ctx.globals().get::<_, u32>(name).unwrap()).await;

        ctx.with(|ctx| ctx.eval::<(), _>("globalThis.idle_count = 0; setTimeout(() => { idle_count++ }, 5)").unwrap()).await;
        tokio::time::timeout(Duration::from_secs(10), rt.idle()).await.unwrap();
        let idle = count("idle_count").await;

        let driver = tokio::task::spawn_local(rt.drive());
        ctx.with(|ctx| ctx.eval::<(), _>("globalThis.drive_count = 0; setTimeout(() => { drive_count++ }, 5)").unwrap()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        driver.abort();
        (idle, count("drive_count").await)
    });
    assert_eq!((idle, drive), (1, 1));
}

/// A driver gives its thread back when Bun's loop has nothing to do, and goes on when
/// other code on the thread gives the loop something.
#[test]
fn a_parked_driver_goes_on() {
    let (from_with, from_async_with) = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let count = async || ctx.with(|ctx| ctx.globals().get::<_, u32>("parked_count").unwrap()).await;
        const TIMER: &str = "setTimeout(() => { parked_count++ }, 5)";
        ctx.with(|ctx| ctx.globals().set("parked_count", 0).unwrap()).await;

        let driver = tokio::task::spawn_local(rt.drive());
        tokio::time::sleep(Duration::from_millis(50)).await;
        ctx.with(|ctx| ctx.eval::<(), _>(format!("{TIMER};")).unwrap()).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        let from_with = count().await;

        // This driver ends before the timer does.
        async_with!(ctx => |ctx| { ctx.eval::<(), _>(format!("{TIMER};")).unwrap() }).await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        driver.abort();
        (from_with, count().await)
    });
    assert_eq!((from_with, from_async_with), (1, 2));
}

/// A function that defers itself leaves timers and futures their turn.
#[test]
fn a_function_that_defers_itself() {
    fn again(ctx: Ctx<'_>) -> rbun::Result<()> {
        if ctx.globals().get("keep_deferring")? {
            ctx.globals().get::<_, Function>("defer_again")?.defer(())?;
        }
        Ok(())
    }
    test_with(|ctx| {
        ctx.globals().set("defer_again", Function::new(ctx, again).unwrap()).unwrap();
        ctx.eval::<(), _>("globalThis.keep_deferring = true; setTimeout(() => { keep_deferring = false }, 5)").unwrap();
        ctx.globals().get::<_, Function>("defer_again").unwrap().defer(()).unwrap();
        ctx.run_until_idle();
        assert!(!ctx.globals().get::<_, bool>("keep_deferring").unwrap());
    });
}

/// The same for a future that is always ready to go on, under both kinds of driver, and
/// for a host that only asks for what is due.
#[test]
fn a_busy_future_leaves_timers_their_turn() {
    const STOP: &str = "globalThis.keep_busy = true; setTimeout(() => { keep_busy = false }, 5);";
    async fn work(ctx: Ctx<'_>) {
        while ctx.globals().get("keep_busy").unwrap() {
            // Not tokio's, which makes room for other tasks by itself.
            let mut yielded = false;
            std::future::poll_fn(|cx| {
                cx.waker().wake_by_ref();
                if std::mem::replace(&mut yielded, true) { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
            })
            .await;
        }
    }
    block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        async_with!(ctx => |ctx| {
            ctx.eval::<(), _>(STOP).unwrap();
            work(ctx).await;
        })
        .await;
    });
    test_with(|ctx| {
        ctx.eval::<(), _>(STOP).unwrap();
        ctx.spawn(work(ctx));
        ctx.run_until_idle();
        ctx.eval::<(), _>(STOP).unwrap();
        while ctx.execute_pending_job() {}
        assert!(!ctx.globals().get::<_, bool>("keep_busy").unwrap());
    });
}

/// Without a program, an error that nothing handles is reported and no more.
#[test]
fn an_unhandled_error_does_not_end_a_runtime_without_a_program() {
    test_with(|ctx| {
        ctx.eval::<(), _>("globalThis.ran_after = false; setTimeout(() => { throw new Error('reported') }, 1); setTimeout(() => { ran_after = true }, 20)").unwrap();
        ctx.run_until_idle();
        assert!(ctx.globals().get::<_, bool>("ran_after").unwrap());
        assert!(!ctx.is_program_over());
    });
}

/// What the listeners of `unhandledRejection` leave behind at the end of a turn of the
/// loop is work too: microtasks, and rejections in turn.
#[test]
fn listeners_of_unhandled_rejections_leave_work_behind() {
    const LISTEN: &str = r#"
        (() => {
            const { promise, resolve } = Promise.withResolvers();
            process.on("unhandledRejection", async function listener(error) {
                await null;
                if (error < 3) throw error + 1;
                process.off("unhandledRejection", listener);
                resolve(error);
            });
            Promise.reject(1);
            return promise;
        })()
    "#;
    test_with(|ctx| {
        let promise: Promise = ctx.eval(LISTEN).unwrap();
        assert_eq!(promise.finish::<i32>().unwrap(), 3);
    });
    let result = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        let waited = async_with!(ctx => |ctx| {
            let promise: Promise = ctx.eval(LISTEN).unwrap();
            promise.into_future::<i32>().await.unwrap()
        });
        tokio::time::timeout(Duration::from_secs(10), waited).await
    });
    assert_eq!(result.expect("the driver stopped with work left"), 3);
}

/// A loop that blocks a thread of tokio's runs a task that has a driver of its own.
#[test]
fn a_driver_in_a_task_under_a_blocking_loop() {
    block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        ctx.with(|js| {
            js.globals().set("nested_done", false).unwrap();
            js.spawn(async move {
                async_with!(ctx => |ctx| {
                    let timer: Promise = ctx.eval("new Promise((resolve) => setTimeout(resolve, 20))").unwrap();
                    timer.into_future::<()>().await.unwrap();
                    ctx.globals().set("nested_done", true).unwrap();
                })
                .await;
            });
            js.run_until_idle();
            assert!(js.globals().get::<_, bool>("nested_done").unwrap());
        })
        .await;
    });
}

/// Another driver gives the loop something to do, and is then left alone.
#[test]
fn a_parked_driver_goes_on_for_one_that_nobody_polls() {
    let count = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        ctx.with(|ctx| ctx.globals().set("left_count", 0).unwrap()).await;
        let driver = tokio::task::spawn_local(rt.drive());
        tokio::time::sleep(Duration::from_millis(50)).await;

        let mut left = std::pin::pin!(async_with!(ctx => |ctx| {
            let promise: Promise = ctx.eval("new Promise((resolve) => setTimeout(() => { left_count++; resolve() }, 20))").unwrap();
            promise.into_future::<()>().await.unwrap();
        }));
        let polled = std::future::poll_fn(|cx| std::task::Poll::Ready(left.as_mut().poll(cx).is_pending())).await;
        assert!(polled);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let count = ctx.with(|ctx| ctx.globals().get::<_, u32>("left_count").unwrap()).await;
        left.await;
        driver.abort();
        count
    });
    assert_eq!(count, 1);
}

/// A waker from another thread ends the driver's sleep in Bun's loop.
#[test]
fn a_waker_from_another_thread_is_prompt() {
    let slowest = block_on(|| async {
        let rt = AsyncRuntime::new().unwrap();
        let ctx = AsyncContext::full(&rt).await.unwrap();
        async_with!(ctx => |ctx| {
            let _guard = ctx.keep_event_loop_alive();
            let mut slowest = Duration::ZERO;
            for _ in 0..5 {
                let (tx, rx) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    // Long enough for the driver to sleep for half a second at once.
                    std::thread::sleep(Duration::from_millis(600));
                    tx.send(Instant::now()).unwrap();
                });
                slowest = slowest.max(rx.await.unwrap().elapsed());
            }
            slowest
        })
        .await
    });
    assert!(slowest < Duration::from_millis(150), "a waker took {slowest:?} to get through");
}
