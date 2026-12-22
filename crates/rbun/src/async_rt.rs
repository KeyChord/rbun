//! [`AsyncRuntime`] and [`AsyncContext`]: the async half of the API, shaped after
//! rquickjs with its `full-async` feature.
//!
//! Bun has an event loop of its own, which waits in the kernel for Bun's timers and
//! sockets. The host has another one, such as tokio. A thread can only sleep in one
//! of them. The *driver* here is what polls the future of
//! [`async_with`](AsyncContext::async_with), the futures from
//! [`Ctx::spawn`](crate::Ctx::spawn), and Bun's loop, in turn, for as long as any of
//! them makes progress. When none does:
//!
//! - If nothing keeps Bun's loop alive, it returns `Pending`, and the thread sleeps
//!   in the host's executor.
//! - Otherwise it gives the executor one turn, and then sleeps in Bun's loop. A
//!   waker, from any thread, ends that sleep at once.
//!
//! What the executor itself has to notice does not end it: a timer or socket of a
//! current-thread tokio runtime that runs on the same thread, or the waker of
//! another of its tasks. So the driver only sleeps for a while, twice as long each time up to 128 ms, before it gives the
//! executor another turn. Do I/O that has to be prompt on another thread
//! (`spawn_blocking`, or a multi-threaded runtime) and hand it over through a
//! channel.
//!
//! A host that does so holds a guard from
//! [`Ctx::keep_event_loop_alive`](crate::Ctx::keep_event_loop_alive). With one, the
//! sleeps get longer for up to a minute, so that an idle process does not wake up all
//! the time. A timer of tokio's on the same thread then takes up to twice its time,
//! and other tasks may wait for a minute.
//!
//! Tokio gives each poll of a task a budget of channel and socket operations, and
//! expects the task to return when it is spent. The driver goes on for longer than
//! that, so with the `tokio` feature everything it polls is exempt
//! (`tokio::task::unconstrained`).

use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::marker::PhantomData;
use core::pin::Pin;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::task::{Context as TaskContext, Poll, Waker};
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::task::Wake;
use std::time::{Duration, Instant};

use crate::ctx::{Ctx, change_lifetime};
use crate::error::Result;
use crate::ffi::{self, RawGlobal};
use crate::function::call_host;
use crate::loader::{Loader, Resolver};
use crate::runtime::{Context, ErrorHook, ImportMetaHook, Runtime, RuntimeInner, RuntimeOptions};
use crate::value::{FromJs, IntoJs, Promise, Value};

// ─── What other threads can reach ────────────────────────────────────────

struct Shared {
    vm: *mut c_void,
    /// The runtime's thread sleeps in Bun's loop, or is about to.
    sleeping: AtomicBool,
    /// Tasks to poll.
    ready: Mutex<VecDeque<Arc<TaskWake>>>,
    /// What to wake when there is something to do: the host tasks of the drivers that
    /// have given their thread back. The address is that of the driver's [`MainWake`].
    parked: Mutex<Vec<(usize, Waker)>>,
    /// For `bun_embed_post`.
    context_id: u32,
    /// See [`Executor::let_bun_drive`].
    bun_drives: AtomicBool,
    /// [`run_posted`] is in the queue of Bun's loop.
    posted: AtomicBool,
}

// SAFETY: `vm` is only used for `bun_embed_vm_wakeup`, which any thread may call,
// also after the runtime's thread is gone: a VM is never freed.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

/// Nothing panics while it holds one of these locks, so poison means nothing.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// There is something new to do. Whoever calls this has stored what that is.
    fn notify(&self) {
        // `Executor::wait` sets this before it looks for something to do, so either
        // it finds what the caller has stored, or this finds the flag.
        if self.sleeping.load(Ordering::SeqCst) {
            // SAFETY: any thread may call this.
            unsafe { ffi::bun_embed_vm_wakeup(self.vm) };
        }
        if self.bun_drives.load(Ordering::SeqCst) {
            self.post();
        }
        let parked = core::mem::take(&mut *lock(&self.parked));
        parked.into_iter().for_each(|(_, waker)| waker.wake());
    }

    fn unpark(&self, driver: usize) {
        let mut parked = lock(&self.parked);
        let index = parked.iter().position(|(other, _)| *other == driver);
        let waker = index.map(|index| parked.swap_remove(index));
        // Dropping a waker can run code of the host.
        drop(parked);
        drop(waker);
    }

    fn enqueue(&self, task: Arc<TaskWake>) {
        lock(&self.ready).push_back(task);
        self.notify();
    }

    fn post(&self) {
        if !self.posted.swap(true, Ordering::SeqCst) {
            // SAFETY: any thread may call this, and `run_posted` ignores its data.
            unsafe { ffi::bun_embed_post(self.context_id, run_posted, core::ptr::null_mut()) };
        }
    }
}

/// Runs what is ready as a task of Bun's loop; see [`Executor::let_bun_drive`].
unsafe extern "C" fn run_posted(_data: *mut c_void) {
    let Some(inner) = crate::runtime::current() else { return };
    let executor = &inner.executor;
    executor.shared.posted.store(false, Ordering::SeqCst);
    if !executor.shared.bun_drives.load(Ordering::SeqCst) {
        // There is a driver again.
        return;
    }
    // Like a function that script calls, this cannot run the loop: it is in it.
    call_host(inner, |ctx| {
        ctx.run_deferred();
        executor.run_ready();
    });
    if executor.finishing.get() && inner.panic.take().is_some() {
        // There is no Rust code to go back to that could continue the panic.
        call_host(inner, |ctx| ctx.report_error(ctx.throw(ctx.new_error("a Rust function panicked"))));
    }
    if executor.has_ready() || !inner.deferred.borrow().is_empty() {
        executor.shared.post();
    }
    executor.hold_loop(executor.has_tasks(Waiting::Thread));
}

// ─── Executor ────────────────────────────────────────────────────────────

type LocalFuture = Pin<Box<dyn Future<Output = ()>>>;

/// The waker of one task.
struct TaskWake {
    shared: Arc<Shared>,
    index: usize,
    /// It is in `Shared::ready` already.
    queued: AtomicBool,
    /// How many of its wakers are for a promise. Only the runtime's thread uses this.
    promises: AtomicUsize,
}

impl Wake for TaskWake {
    fn wake(self: Arc<Self>) {
        if !self.queued.swap(true, Ordering::SeqCst) {
            let shared = self.shared.clone();
            shared.enqueue(self);
        }
    }
    fn wake_by_ref(self: &Arc<Self>) {
        if !self.queued.swap(true, Ordering::SeqCst) {
            self.shared.enqueue(self.clone());
        }
    }
}

struct Task {
    wake: Arc<TaskWake>,
    /// `None` while the task runs.
    future: Option<LocalFuture>,
    /// It was woken while it ran.
    woken: bool,
}

/// Runs the futures from [`Ctx::spawn`](crate::Ctx::spawn).
pub(crate) struct Executor {
    tasks: RefCell<Tasks>,
    shared: Arc<Shared>,
    /// How many calls on the stack poll futures and go on to run Bun's loop.
    drivers: Cell<usize>,
    /// A driver has given its thread back since the last [`hand_over`](Self::hand_over).
    parked: Cell<bool>,
    /// The task that runs.
    running: RefCell<Option<Arc<TaskWake>>>,
    /// See [`hold_loop`](Self::hold_loop).
    holds_loop: Cell<bool>,
    /// The process ends once Bun's loop is done.
    pub(crate) finishing: Cell<bool>,
}

#[derive(Default)]
struct Tasks {
    slots: Vec<Option<Task>>,
    free: Vec<usize>,
}

/// How long to sleep in Bun's loop.
#[derive(Clone, Copy)]
pub(crate) enum Wait {
    Forever,
    Millis(u32),
}

/// What waits for the runtime to finish its work.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Waiting {
    /// The runtime's thread, on which nothing else happens in the meantime.
    Thread,
    /// A future. Other futures on the thread can call into the runtime.
    Future,
}

/// Counts one driver for as long as it lives.
struct Driving<'a>(&'a Executor);

impl<'a> Driving<'a> {
    fn new(executor: &'a Executor) -> Self {
        executor.drivers.set(executor.drivers.get() + 1);
        Driving(executor)
    }
}

impl Drop for Driving<'_> {
    fn drop(&mut self) {
        self.0.drivers.set(self.0.drivers.get() - 1);
    }
}

/// Returned by [`Executor::let_bun_drive`].
pub(crate) struct BunDrives<'a>(&'a Executor);

impl Drop for BunDrives<'_> {
    fn drop(&mut self) {
        self.0.shared.bun_drives.store(false, Ordering::SeqCst);
        self.0.hold_loop(false);
    }
}

impl Executor {
    /// `global` is the global object of `vm`, which belongs to this thread.
    pub(crate) fn new(vm: *mut c_void, global: RawGlobal) -> Self {
        Executor {
            tasks: RefCell::default(),
            shared: Arc::new(Shared {
                vm,
                sleeping: AtomicBool::new(false),
                ready: Mutex::default(),
                parked: Mutex::default(),
                // SAFETY: from the caller.
                context_id: unsafe { ffi::bun_embed_context_id(global) },
                bun_drives: AtomicBool::new(false),
                posted: AtomicBool::new(false),
            }),
            drivers: Cell::new(0),
            parked: Cell::new(false),
            running: RefCell::new(None),
            holds_loop: Cell::new(false),
            finishing: Cell::new(false),
        }
    }

    pub(crate) fn spawn<'js>(&self, future: impl Future<Output = ()> + 'js) {
        let future: Pin<Box<dyn Future<Output = ()> + 'js>> = Box::pin(exempt_from_budget(future));
        // SAFETY: only the lifetime differs. The executor is part of the runtime,
        // which is never freed, so what the future borrows for `'js` outlives it.
        let future: LocalFuture = unsafe { change_lifetime(future) };
        let wake = {
            let tasks = &mut *self.tasks.borrow_mut();
            let index = tasks.free.pop().unwrap_or_else(|| {
                tasks.slots.push(None);
                tasks.slots.len() - 1
            });
            let wake = Arc::new(TaskWake {
                shared: self.shared.clone(),
                index,
                queued: AtomicBool::new(true),
                promises: AtomicUsize::new(0),
            });
            tasks.slots[index] = Some(Task { wake: wake.clone(), future: Some(future), woken: false });
            wake
        };
        self.shared.enqueue(wake);
    }

    /// Whether a task waits for something. These do not count:
    ///
    /// - Tasks on the stack right now. Whatever the caller does next, they cannot go
    ///   on until it returns.
    /// - Tasks that nothing can wake: no waker is left other than the one in the
    ///   table. That happens to a future whose tokio runtime is gone.
    /// - While the whole thread waits, tasks that only wait for a promise. Something
    ///   else has to settle it, and that counts by itself. This only sees it if the task
    ///   polls the promise with its own waker, and not through `FuturesUnordered`.
    pub(crate) fn has_tasks(&self, waiting: Waiting) -> bool {
        let tasks = self.tasks.borrow();
        tasks.slots.iter().flatten().any(|task| {
            let useless = 1 + if waiting == Waiting::Thread { task.wake.promises.load(Ordering::Relaxed) } else { 0 };
            task.future.is_some() && Arc::strong_count(&task.wake) > useless
        })
    }

    fn has_ready(&self) -> bool {
        !lock(&self.shared.ready).is_empty()
    }

    /// Tell a driver that waits that there is something to do.
    pub(crate) fn notify(&self) {
        self.shared.notify();
    }

    /// Rust is done with the runtime for now. If it has left something in Bun's loop
    /// and a driver has given its thread back because there was nothing, that driver
    /// has to go on.
    pub(crate) fn hand_over(&self, ctx: &Ctx<'_>) {
        if self.parked.get() && self.drivers.get() == 0 && ctx.is_event_loop_alive() {
            self.parked.set(false);
            self.notify();
        }
    }

    /// For as long as the result lives, Bun runs its loop by itself, and not one of
    /// the drivers here. What is ready then runs as a task of that loop.
    pub(crate) fn let_bun_drive(&self, ctx: &Ctx<'_>) -> BunDrives<'_> {
        self.shared.bun_drives.store(true, Ordering::SeqCst);
        if self.has_ready() || !ctx.inner.deferred.borrow().is_empty() {
            self.shared.post();
        }
        self.hold_loop(self.has_tasks(Waiting::Thread));
        BunDrives(self)
    }

    /// Keep Bun's loop alive or not. Bun knows nothing of the tasks here, and would
    /// take a program that only waits for them for finished.
    fn hold_loop(&self, hold: bool) {
        if self.holds_loop.replace(hold) == hold {
            return;
        }
        // SAFETY: the runtime's VM, on its thread, and one call for each change.
        unsafe {
            if hold {
                ffi::bun_embed_vm_ref_keep_alive(self.shared.vm);
            } else {
                ffi::bun_embed_vm_unref_keep_alive(self.shared.vm);
            }
        }
    }

    /// Poll the tasks that are ready now, but not what they make ready. Returns
    /// whether there were any.
    pub(crate) fn run_ready(&self) -> bool {
        let count = lock(&self.shared.ready).len();
        for _ in 0..count {
            // Not in the condition of a `while let`, which would hold the lock.
            let next = lock(&self.shared.ready).pop_front();
            // A nested call may have run the rest.
            let Some(wake) = next else { break };
            self.run(wake);
        }
        count > 0
    }

    fn run(&self, wake: Arc<TaskWake>) {
        /// Takes the task out of the table once it is done, or if it panics.
        struct Running<'a> {
            executor: &'a Executor,
            index: usize,
            pending: Option<LocalFuture>,
            /// What ran before, further up the stack.
            outer: Option<Arc<TaskWake>>,
        }
        impl Drop for Running<'_> {
            fn drop(&mut self) {
                self.executor.running.replace(self.outer.take());
                let tasks = &mut *self.executor.tasks.borrow_mut();
                if self.pending.is_none() {
                    tasks.slots[self.index] = None;
                    tasks.free.push(self.index);
                    return;
                }
                let Some(task) = &mut tasks.slots[self.index] else { unreachable!("only this removes a running task") };
                task.future = self.pending.take();
                if core::mem::take(&mut task.woken) {
                    let wake = task.wake.clone();
                    // Not a waker, whose flag is set already.
                    lock(&self.executor.shared.ready).push_back(wake);
                }
            }
        }

        let index = wake.index;
        let future = {
            let tasks = &mut *self.tasks.borrow_mut();
            // The waker of a task that is done may outlive it, and its slot may
            // belong to another by now.
            let Some(task) = tasks.slots[index].as_mut().filter(|task| Arc::ptr_eq(&task.wake, &wake)) else { return };
            let Some(future) = task.future.take() else {
                // It runs further up the stack, and has to run again after that.
                task.woken = true;
                return;
            };
            future
        };
        // From here on, waking it queues it again.
        wake.queued.store(false, Ordering::SeqCst);
        // Whoever called this will also run Bun's loop.
        let _driving = Driving::new(self);
        let outer = self.running.replace(Some(wake.clone()));
        let mut running = Running { executor: self, index, pending: None, outer };
        let mut future = future;
        let waker = Waker::from(wake);
        if future.as_mut().poll(&mut TaskContext::from_waker(&waker)).is_pending() {
            running.pending = Some(future);
        }
    }

    /// Sleep in Bun's loop until it has done something, a waker wakes one of the
    /// tasks or `woken` is true.
    pub(crate) fn wait(&self, ctx: &Ctx<'_>, wait: Wait, woken: impl FnOnce() -> bool) {
        let longest_wait_ms = match wait {
            Wait::Forever => -1,
            Wait::Millis(millis) => millis.into(),
        };
        self.shared.sleeping.store(true, Ordering::SeqCst);
        if !self.has_ready() && ctx.inner.deferred.borrow().is_empty() && !woken() {
            // SAFETY: the runtime's VM, on its thread, with no script on the stack.
            unsafe { ffi::bun_embed_vm_wait(self.shared.vm, longest_wait_ms) };
        }
        self.shared.sleeping.store(false, Ordering::SeqCst);
        ctx.resume_panic();
    }
}

// ─── Driver ──────────────────────────────────────────────────────────────

/// The waker of the future that a driver is for.
struct MainWake {
    shared: Arc<Shared>,
    woken: AtomicBool,
}

impl Wake for MainWake {
    fn wake(self: Arc<Self>) {
        self.wake_by_ref();
    }
    fn wake_by_ref(self: &Arc<Self>) {
        if !self.woken.swap(true, Ordering::SeqCst) {
            self.shared.notify();
        }
    }
}

/// Counts the rounds in a row that all made progress. After so many of them, Bun's timers
/// and sockets get a turn, and so does the host's executor.
#[derive(Default)]
pub(crate) struct BusyRounds(u32);

impl BusyRounds {
    const MOST: u32 = 32;

    /// Whether it is time for the others.
    pub(crate) fn count(&mut self, progress: bool) -> bool {
        self.0 = if progress && self.0 < Self::MOST { self.0 + 1 } else { 0 };
        self.0 == Self::MOST
    }
}

/// See the [module documentation](self).
struct Driver {
    inner: &'static RuntimeInner,
    main: Arc<MainWake>,
    waker: Waker,
    /// The main future does not use its waker: poll it whenever things go quiet.
    eager: bool,
    /// The executor has had its turn since the last sleep.
    yielded: bool,
    /// This is in [`Shared::parked`], unless something has woken it since.
    parked: bool,
    busy_rounds: BusyRounds,
    next_wait_ms: u32,
    longest_wait_ms: u32,
    longest_guarded_wait_ms: u32,
}

impl Driver {
    fn new(inner: &'static RuntimeInner, eager: bool) -> Self {
        let main = Arc::new(MainWake { shared: inner.executor.shared.clone(), woken: AtomicBool::new(true) });
        Driver {
            inner,
            waker: Waker::from(main.clone()),
            main,
            eager,
            yielded: false,
            parked: false,
            busy_rounds: BusyRounds::default(),
            next_wait_ms: 1,
            longest_wait_ms: 128,
            longest_guarded_wait_ms: 1 << 16,
        }
    }

    fn park(&mut self, waker: &Waker) {
        self.parked = true;
        let executor = &self.inner.executor;
        lock(&executor.shared.parked).push((self.address(), waker.clone()));
        executor.parked.set(true);
    }

    fn unpark(&mut self) {
        if core::mem::take(&mut self.parked) {
            self.inner.executor.shared.unpark(self.address());
        }
    }

    fn address(&self) -> usize {
        Arc::as_ptr(&self.main).addr()
    }

    fn poll<R>(&mut self, cx: &mut TaskContext<'_>, mut main: impl FnMut(&mut TaskContext<'_>) -> Poll<R>) -> Poll<R> {
        self.unpark();
        let mut main = exempt_from_budget(core::future::poll_fn(|cx| self.drive(cx, &mut main)));
        // SAFETY: it is not moved again, and dropped at the end of this call.
        let result = unsafe { Pin::new_unchecked(&mut main) }.poll(cx);
        if !self.parked {
            // As in `drop`, which may be much later, and so may the next poll.
            self.inner.executor.hand_over(&Ctx::from_inner(self.inner));
        }
        result
    }

    fn drive<R>(&mut self, cx: &mut TaskContext<'_>, main: &mut dyn FnMut(&mut TaskContext<'_>) -> Poll<R>) -> Poll<R> {
        let executor = &self.inner.executor;
        // What polls this is itself polled by a driver, or by a loop that blocks.
        let nested = executor.drivers.get() > 0;
        let _driving = Driving::new(executor);

        let ctx = Ctx::from_inner(self.inner);
        let waker = self.waker.clone();
        let mut main_cx = TaskContext::from_waker(&waker);
        loop {
            let mut progress = ctx.run_deferred();
            if self.main.woken.swap(false, Ordering::SeqCst) {
                if let Poll::Ready(result) = main(&mut main_cx) {
                    return Poll::Ready(result);
                }
                progress = true;
            }
            progress |= executor.run_ready();
            ctx.run_tasks();

            if self.busy_rounds.count(progress) {
                ctx.poll_events();
                return yield_to_host(cx, nested);
            }
            if progress {
                self.next_wait_ms = 1;
                continue;
            }
            if self.eager
                && let Poll::Ready(result) = main(&mut main_cx)
            {
                return Poll::Ready(result);
            }

            // Script is on the stack: a host function polls this. Bun's loop cannot
            // run before that has returned.
            if self.inner.depth.get() != 0 || !ctx.is_event_loop_alive() {
                self.park(cx.waker());
                if self.has_something_to_do() {
                    self.unpark();
                    continue;
                }
                return Poll::Pending;
            }

            if !self.yielded {
                self.yielded = true;
                return yield_to_host(cx, nested);
            }
            self.yielded = false;
            let longest = if self.inner.keep_alive_guards.get() > 0 { self.longest_guarded_wait_ms } else { self.longest_wait_ms };
            let wait_ms = self.next_wait_ms.min(longest);
            let started = Instant::now();
            executor.wait(&ctx, Wait::Millis(wait_ms), || self.main.woken.load(Ordering::SeqCst));
            // Not if an event of Bun's ended it early: many of those in a short time
            // would make the executor wait for long.
            if started.elapsed() * 2 >= Duration::from_millis(wait_ms.into()) {
                self.next_wait_ms = wait_ms * 2;
            }
        }
    }

    fn has_something_to_do(&self) -> bool {
        self.main.woken.load(Ordering::SeqCst) || self.inner.executor.has_ready() || !self.inner.deferred.borrow().is_empty()
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.unpark();
        // There may be another driver that has to go on with Bun's loop.
        self.inner.executor.hand_over(&Ctx::from_inner(self.inner));
    }
}

/// Exempts `future` from tokio's budget; see the [module documentation](self).
#[cfg(feature = "tokio")]
fn exempt_from_budget<F: Future>(future: F) -> tokio::task::Unconstrained<F> {
    tokio::task::unconstrained(future)
}
#[cfg(not(feature = "tokio"))]
fn exempt_from_budget<F: Future>(future: F) -> F {
    future
}

/// Have the executor poll this again, once it has looked at its other tasks and at
/// its timers and sockets. A plain wake has tokio do the latter only now and then.
///
/// That is for a driver that tokio polls. One that is `nested` in a task of
/// [`Executor`] may be under a loop that blocks the thread, and tokio would only pass
/// the waker on after that.
fn yield_to_host<R>(cx: &mut TaskContext<'_>, nested: bool) -> Poll<R> {
    #[cfg(feature = "tokio")]
    if !nested {
        // Pending the first time that it is polled, always.
        let _ = core::pin::pin!(tokio::task::yield_now()).poll(cx);
        return Poll::Pending;
    }
    let _ = nested;
    cx.waker().wake_by_ref();
    Poll::Pending
}

// ─── Promises ────────────────────────────────────────────────────────────

/// A waker that a promise wakes. If it is that of a task, it counts in
/// [`TaskWake::promises`] until it is dropped.
struct PromiseWaker {
    waker: Waker,
    /// The task, if any. Weak, because `waker` counts as a waker already.
    task: Option<Weak<TaskWake>>,
}

impl PromiseWaker {
    /// `executor` runs what `waker` wakes, if that is a task.
    fn new(waker: &Waker, executor: &Executor) -> Self {
        let running = executor.running.borrow();
        // Not that of a combinator such as `FuturesUnordered`.
        let task = running.as_ref().filter(|task| waker.data() == Arc::as_ptr(task).cast()).map(|task| {
            task.promises.fetch_add(1, Ordering::Relaxed);
            Arc::downgrade(task)
        });
        PromiseWaker { waker: waker.clone(), task }
    }
}

impl Drop for PromiseWaker {
    fn drop(&mut self) {
        if let Some(task) = self.task.as_ref().and_then(Weak::upgrade) {
            task.promises.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// Waits for a promise; see [`Promise::into_future`].
pub struct PromiseFuture<'js, V> {
    promise: Promise<'js>,
    /// What to wake when the promise is settled.
    waker: Option<Rc<Cell<Option<PromiseWaker>>>>,
    /// For when no other driver is there to run the event loop.
    driver: Option<Box<Driver>>,
    value: PhantomData<fn() -> V>,
}

impl<'js, V> PromiseFuture<'js, V> {
    pub(crate) fn new(promise: Promise<'js>) -> Self {
        PromiseFuture { promise, waker: None, driver: None, value: PhantomData }
    }
}

impl<'js, V: FromJs<'js>> Future for PromiseFuture<'js, V> {
    type Output = Result<V>;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let promise = &this.promise;
        if let Some(result) = promise.result() {
            return Poll::Ready(result);
        }
        let inner = promise.ctx().inner;
        if inner.executor.drivers.get() == 0 {
            let driver = this.driver.get_or_insert_with(|| Box::new(Driver::new(inner, true)));
            let result = driver.poll(cx, |_| promise.result().map_or(Poll::Pending, Poll::Ready));
            if result.is_ready() {
                return result;
            }
            // Other code on this thread can settle it before the next poll.
        }
        let waker = Some(PromiseWaker::new(cx.waker(), &inner.executor));
        match &this.waker {
            Some(slot) => slot.set(waker),
            None => {
                let slot = Rc::new(Cell::new(waker));
                this.waker = Some(slot.clone());
                let registered = promise.on_settled(move || {
                    if let Some(waker) = slot.take() {
                        waker.waker.wake_by_ref();
                    }
                });
                if let Err(error) = registered {
                    return Poll::Ready(Err(error));
                }
            }
        }
        Poll::Pending
    }
}

impl<V> Drop for PromiseFuture<'_, V> {
    fn drop(&mut self) {
        // The promise may never be settled, and what waited for it is not
        // interested any more.
        if let Some(waker) = &self.waker {
            waker.take();
        }
    }
}

/// A future that converts to a promise for its output. The runtime's executor runs
/// it; see [`Ctx::spawn`](crate::Ctx::spawn).
pub struct Promised<T>(pub T);

impl<T> From<T> for Promised<T> {
    fn from(future: T) -> Self {
        Promised(future)
    }
}

impl<'js, T, R> IntoJs<'js> for Promised<T>
where
    T: Future<Output = R> + 'js,
    R: IntoJs<'js> + 'js,
{
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Promise::from_future(*ctx, self.0).map(Promise::into_value)
    }
}

// ─── AsyncRuntime ────────────────────────────────────────────────────────

/// A [`Runtime`] for async code. Its methods are those of the runtime, and async
/// only to match rquickjs.
#[derive(Clone, Copy)]
pub struct AsyncRuntime {
    inner: Runtime,
}

impl AsyncRuntime {
    /// See [`Runtime::new`].
    pub fn new() -> Result<Self> {
        Ok(AsyncRuntime { inner: Runtime::new()? })
    }

    /// See [`Runtime::new_with`].
    pub fn new_with(options: RuntimeOptions) -> Result<Self> {
        Ok(AsyncRuntime { inner: Runtime::new_with(options)? })
    }

    pub fn inner(&self) -> &Runtime {
        &self.inner
    }

    /// See [`Runtime::set_loader`].
    pub async fn set_loader<R, L>(&self, resolver: R, loader: L)
    where
        R: Resolver + 'static,
        L: Loader + 'static,
    {
        self.inner.set_loader(resolver, loader);
    }

    /// See [`Runtime::set_import_meta_hook`].
    pub async fn set_import_meta_hook(&self, hook: Option<ImportMetaHook>) {
        self.inner.set_import_meta_hook(hook);
    }

    /// See [`Runtime::set_error_hook`].
    pub async fn set_error_hook(&self, hook: Option<ErrorHook>) {
        self.inner.set_error_hook(hook);
    }

    /// See [`Runtime::run_gc`].
    pub async fn run_gc(&self) {
        self.inner.run_gc();
    }

    /// See [`Runtime::is_job_pending`].
    pub async fn is_job_pending(&self) -> bool {
        self.inner.is_job_pending()
    }

    /// See [`Runtime::execute_pending_job`].
    pub async fn execute_pending_job(&self) -> Result<bool> {
        self.inner.execute_pending_job()
    }

    /// Wait until nothing is left to do: no deferred calls, no spawned futures, and
    /// nothing in Bun that keeps its event loop alive. A future that nothing can wake
    /// any more does not count, such as one that waited for a tokio runtime that is
    /// gone. One that waits for a promise does, because other tasks on this thread can
    /// still settle that.
    pub fn idle(&self) -> Idle {
        Idle { driver: Driver::new(self.inner.inner, true) }
    }

    /// Run the event loop and the spawned futures for as long as this is polled,
    /// also while no [`async_with`](AsyncContext::async_with) does. It never ends:
    /// `tokio::task::spawn_local(runtime.drive())`.
    ///
    /// Other tasks of a current-thread executor wait for up to 16 ms at a time while
    /// something keeps Bun's loop alive, and that includes a guard.
    pub fn drive(&self) -> Drive {
        let mut driver = Driver::new(self.inner.inner, false);
        driver.longest_wait_ms = 16;
        driver.longest_guarded_wait_ms = 16;
        Drive { driver }
    }
}

/// Returned by [`AsyncRuntime::idle`].
#[must_use = "futures do nothing unless polled"]
pub struct Idle {
    driver: Driver,
}

impl Future for Idle {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        let ctx = Ctx::from_inner(self.driver.inner);
        self.driver.poll(cx, |_| if ctx.has_pending_jobs(Waiting::Future) { Poll::Pending } else { Poll::Ready(()) })
    }
}

/// Returned by [`AsyncRuntime::drive`].
#[must_use = "futures do nothing unless polled"]
pub struct Drive {
    driver: Driver,
}

impl Future for Drive {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<()> {
        self.driver.poll(cx, |_| Poll::Pending)
    }
}

// ─── AsyncContext ────────────────────────────────────────────────────────

/// A [`Context`] for async code.
#[derive(Clone, Copy)]
pub struct AsyncContext {
    inner: Context,
    runtime: AsyncRuntime,
}

impl AsyncContext {
    /// See [`Context::full`].
    pub async fn full(runtime: &AsyncRuntime) -> Result<Self> {
        Ok(AsyncContext { inner: Context::full(&runtime.inner)?, runtime: *runtime })
    }

    pub fn runtime(&self) -> &AsyncRuntime {
        &self.runtime
    }

    /// Run a closure with a [`Ctx`].
    pub async fn with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(Ctx<'_>) -> R,
    {
        self.inner.with(f)
    }

    /// Run a future that has a [`Ctx`], and Bun's event loop and the spawned futures
    /// along with it. [`async_with!`](crate::async_with) is a shorter way to write
    /// it. The [module documentation](crate::async_rt) tells how this shares the
    /// thread with tokio.
    pub fn async_with<F, R>(&self, f: F) -> WithFuture<F, R>
    where
        F: for<'js> FnOnce(Ctx<'js>) -> Pin<Box<dyn Future<Output = R> + 'js>>,
    {
        let inner = self.runtime.inner.inner;
        WithFuture { future: f(Ctx::from_inner(inner)), driver: Driver::new(inner, false), closure: PhantomData }
    }
}

/// Returned by [`AsyncContext::async_with`].
///
/// It cannot outlive what the block borrows:
///
/// ```compile_fail
/// # use rbun::{AsyncContext, async_with};
/// # async fn run(context: AsyncContext) {
/// let length = {
///     let name = String::from("local");
///     let name = &name;
///     async_with!(context => |ctx| { let _ = ctx; name.len() })
/// };
/// length.await;
/// # }
/// ```
#[must_use = "futures do nothing unless polled"]
pub struct WithFuture<F, R> {
    future: Pin<Box<dyn Future<Output = R>>>,
    driver: Driver,
    /// `future` may have borrows that only the type of its closure still tells of;
    /// see [`uplift`].
    closure: PhantomData<fn() -> F>,
}

/// With this, what `F` borrows has to live for longer than the `WithFuture`. For
/// the drop of a `PhantomData` alone, the compiler does not ask that.
impl<F, R> Drop for WithFuture<F, R> {
    fn drop(&mut self) {}
}

impl<F, R> Future for WithFuture<F, R> {
    type Output = R;

    fn poll(self: Pin<&mut Self>, cx: &mut TaskContext<'_>) -> Poll<R> {
        let this = self.get_mut();
        this.driver.poll(cx, |cx| this.future.as_mut().poll(cx))
    }
}

/// Changes the lifetime of a boxed future, for [`async_with!`](crate::async_with).
///
/// # Safety
/// The future must be dropped before anything that it borrows. The macro returns it
/// from a closure that has captured the same, and whose type is part of the
/// [`WithFuture`] that owns the future.
#[doc(hidden)]
pub unsafe fn uplift<'a, 'b, R>(future: Pin<Box<dyn Future<Output = R> + 'a>>) -> Pin<Box<dyn Future<Output = R> + 'b>> {
    // SAFETY: only the lifetime differs, and the caller answers for that.
    unsafe { change_lifetime(future) }
}

/// Run an async block with a [`Ctx`](crate::Ctx) on an
/// [`AsyncContext`](crate::AsyncContext):
///
/// ```no_run
/// # use rbun::{AsyncContext, AsyncRuntime, Promise, async_with};
/// # async fn run() -> rbun::Result<()> {
/// # let context = AsyncContext::full(&AsyncRuntime::new()?).await?;
/// let status = async_with!(context => |ctx| {
///     let response: Promise = ctx.eval("fetch('https://example.com').then((response) => response.status)")?;
///     response.into_future::<u16>().await
/// })
/// .await?;
/// # Ok(()) }
/// ```
#[macro_export]
macro_rules! async_with {
    ($context:expr => |$ctx:ident| { $($t:tt)* }) => {
        $crate::AsyncContext::async_with(&$context, move |$ctx| {
            let future = ::std::boxed::Box::pin(async move { $($t)* });
            // SAFETY: see `uplift`. What the block uses, this closure has captured.
            unsafe { $crate::async_rt::uplift(future) }
        })
    };
}
