//! [`Ctx`]: the handle through which everything reaches the runtime.

use core::any::TypeId;
use std::path::Path;
use std::rc::Rc;

use crate::async_rt::{BusyRounds, Wait, Waiting};
use crate::error::{Error, ErrorKind, Exception, Result};
use crate::ffi::{self, RawGlobal, RawValue};
use crate::function::Function;
use crate::heap::Handle;
use crate::module::Module;
use crate::runtime::{JsLifetime, RuntimeInner, UserDataGuard};
use crate::utils::file_url;
use crate::value::{Array, FromJs, IntoJs, Object, Promise, String as JsString, Symbol, Value};

/// A handle to a live runtime. Cheap to copy.
///
/// `'js` is the lifetime of the runtime, and no other lifetime will do for it. What
/// must live for `'js`, such as a spawned future or a host function, cannot borrow
/// from the closure that got the `Ctx`, or from what is around that:
///
/// ```compile_fail
/// # let rt = rbun::Runtime::new().unwrap();
/// let name = String::from("local");
/// rt.with(|ctx| ctx.spawn(async { println!("{}", name.len()) }));
/// ```
/// ```compile_fail
/// # let rt = rbun::Runtime::new().unwrap();
/// rt.with(|ctx| {
///     let name = String::from("local");
///     let function = rbun::Function::new(ctx, || name.len() as u32).unwrap();
///     ctx.globals().set("later", function).unwrap();
/// });
/// ```
///
/// They own what they need:
///
/// ```no_run
/// # let rt = rbun::Runtime::new().unwrap();
/// let name = String::from("moved");
/// rt.with(|ctx| ctx.spawn(async move { println!("{}", name.len()) }));
/// ```
#[derive(Clone, Copy)]
pub struct Ctx<'js> {
    pub(crate) inner: &'static RuntimeInner,
    /// Invariant. A shorter `'js` would let the runtime, which lives forever, keep
    /// a future or function that borrows a local variable.
    js: core::marker::PhantomData<fn(&'js ()) -> &'js ()>,
}

/// Options for [`Ctx::eval_with_options`].
#[derive(Debug, Clone)]
pub struct EvalOptions {
    /// Evaluate in strict mode.
    pub strict: bool,
    /// Evaluate as a module, which can use `import` and top-level `await`. The
    /// result is a promise for the module's namespace.
    pub promise: bool,
}

impl Default for EvalOptions {
    fn default() -> Self {
        EvalOptions { strict: true, promise: false }
    }
}

/// Keeps Bun's event loop alive while it exists; see [`Ctx::keep_event_loop_alive`].
#[must_use = "the event loop is released as soon as the guard is dropped"]
pub struct EventLoopKeepAlive<'js> {
    ctx: Ctx<'js>,
}

impl Drop for EventLoopKeepAlive<'_> {
    fn drop(&mut self) {
        let guards = &self.ctx.inner.keep_alive_guards;
        guards.set(guards.get() - 1);
        // SAFETY: the runtime's VM, on its thread. Balances the guard's reference.
        unsafe { ffi::bun_embed_vm_unref_keep_alive(self.ctx.inner.vm) };
    }
}

/// Keys that are longer than this are not worth keeping.
const LONGEST_CACHED_ATOM: usize = 64;
const MOST_CACHED_ATOMS: usize = 4096;

impl<'js> Ctx<'js> {
    pub(crate) fn from_inner(inner: &'static RuntimeInner) -> Self {
        Ctx { inner, js: core::marker::PhantomData }
    }

    #[inline]
    pub(crate) fn global(&self) -> RawGlobal {
        self.inner.global
    }

    #[inline]
    pub(crate) fn host(&self) -> &'static ffi::Host {
        self.inner.host
    }

    /// The directory that modules resolve from.
    pub fn cwd(&self) -> &'js Path {
        &self.inner.cwd
    }

    // ─── Calls into JavaScriptCore ───

    /// Make a call that can throw or run script. Everything that can goes through
    /// here, so that a panic in a host function gets to the Rust code that called
    /// into script.
    #[inline]
    pub(crate) fn check<R>(&self, call: impl FnOnce(&mut RawValue) -> R) -> Result<R> {
        let mut exception = 0;
        let result = call(&mut exception);
        self.resume_panic();
        if exception != 0 {
            return Err(self.throw_raw(exception));
        }
        Ok(result)
    }

    /// [`Self::check`] for a call that returns a value.
    #[inline]
    pub(crate) fn check_value(&self, call: impl FnOnce(&mut RawValue) -> RawValue) -> Result<Value<'js>> {
        // SAFETY: a value that a call returned just now.
        self.check(call).map(|raw| unsafe { Value::from_raw(*self, raw) })
    }

    /// [`Self::check_value`] for a call or a script, after which the microtasks
    /// run, as they do when Bun calls back into script. In a host function they
    /// have to wait until the script that called it is done.
    ///
    /// `call` is one of the functions that set [`ffi::Host::needs_checkpoint`].
    #[inline]
    pub(crate) fn check_script(&self, call: impl FnOnce(&mut RawValue) -> RawValue) -> Result<Value<'js>> {
        if self.inner.depth.get() != 0 {
            return self.check_value(call);
        }
        // Rust may go on for long without a turn of the event loop.
        self.inner.heap.free_dead();
        let mut exception = 0;
        let raw = call(&mut exception);
        // Most calls leave nothing behind.
        if exception == 0 && !self.host().needs_checkpoint.get() {
            // SAFETY: the value that the call returned just now.
            let result = unsafe { Value::from_raw(*self, raw) };
            self.resume_panic();
            return Ok(result);
        }
        self.finish_script(raw, exception)
    }

    #[inline(never)]
    fn finish_script(&self, raw: RawValue, exception: RawValue) -> Result<Value<'js>> {
        // SAFETY: both come from the call.
        let (result, thrown) = unsafe {
            (Value::from_raw(*self, raw), (exception != 0).then(|| Value::from_raw(*self, exception)))
        };
        self.resume_panic();
        self.drain_microtasks();
        match thrown {
            Some(thrown) => Err(self.throw(thrown)),
            None => Ok(result),
        }
    }

    #[inline]
    pub(crate) fn resume_panic(&self) {
        // Taking it out and putting nothing back is two writes.
        if let Some(payload) = self.inner.panic.take() {
            std::panic::resume_unwind(payload);
        }
    }

    // ─── Evaluation ───

    /// Evaluate a script in strict mode and convert its completion value.
    pub fn eval<V: FromJs<'js>, S: Into<Vec<u8>>>(&self, source: S) -> Result<V> {
        self.eval_with_options(source, EvalOptions::default())
    }

    pub fn eval_with_options<V: FromJs<'js>, S: Into<Vec<u8>>>(&self, source: S, options: EvalOptions) -> Result<V> {
        let source = String::from_utf8(source.into())?;
        if options.promise {
            return V::from_js(self, Module::evaluate_once(*self, source)?.into_value());
        }
        let source = if options.strict {
            // On the line of the source, so that line numbers stay right. Without
            // `void 0`, the directive is the completion value of an empty script.
            let comment = if source.starts_with("#!") { "//" } else { "" };
            format!("'use strict';void 0;{comment}{source}")
        } else {
            source
        };
        let url = file_url(&self.inner.cwd.join("[rbun-eval].js"));
        self.eval_with_source_url(source, &url)
    }

    /// Evaluate a script as it is, under a URL of its own. Errors show the URL,
    /// and `import()` in the script resolves from it if it is a `file://` URL.
    pub fn eval_with_source_url<V: FromJs<'js>, S: AsRef<[u8]>>(&self, source: S, source_url: &str) -> Result<V> {
        let source = core::str::from_utf8(source.as_ref())?;
        self.check_text_length(source)?;
        // SAFETY: a live context. The call copies both strings.
        let value = self.check_script(|exception| unsafe {
            ffi::bun_embed_evaluate(self.host(), source.as_ptr(), source.len(), source_url.as_ptr(), source_url.len(), exception)
        })?;
        V::from_js(self, value)
    }

    /// Evaluate a file as a script. For a module there is [`Module::import`].
    pub fn eval_file<V: FromJs<'js>, P: AsRef<Path>>(&self, path: P) -> Result<V> {
        let path = self.inner.cwd.join(path);
        self.eval_with_source_url(std::fs::read(&path)?, &file_url(&path))
    }

    /// Evaluate source as a module, which can use `import` and top-level `await`,
    /// and return a promise for its namespace.
    pub fn eval_promise<S: Into<Vec<u8>>>(&self, source: S) -> Result<Promise<'js>> {
        self.eval_with_options(source, EvalOptions { promise: true, ..Default::default() })
    }

    /// `import(specifier)`: a promise for the module's namespace.
    pub fn import(&self, specifier: &str) -> Result<Promise<'js>> {
        Module::import(self, specifier)
    }

    /// Forget a module, so that the next `import` of `specifier` reads and
    /// evaluates it again. `specifier` is the resolved name: the absolute path of
    /// a file, or the name of a module declared from Rust.
    ///
    /// Modules that have imported it keep what they have. Before importing an
    /// entry point again, evict each of its modules that may have changed. A module
    /// declared from Rust is gone until it is declared again, or until the
    /// [`Loader`](crate::Loader) is asked for it.
    pub fn evict_module(&self, specifier: &str) {
        crate::module::evict(*self, specifier);
    }

    // ─── Event loop ───

    /// Keep Bun's event loop open until the guard is dropped, as a listening
    /// server would.
    ///
    /// [`AsyncContext::async_with`](crate::AsyncContext::async_with) waits inside
    /// Bun's loop only while that loop is alive. Otherwise it gives the thread back
    /// to the host's executor, and Bun's own unreferenced timers and sockets wait
    /// for the next poll. A host that keeps a context open and waits for its own
    /// I/O in between holds this guard, so that Bun goes on serving them. The
    /// thread sleeps while there is nothing to do, and a waker interrupts that. See
    /// [`crate::async_rt`] for what does not.
    pub fn keep_event_loop_alive(&self) -> EventLoopKeepAlive<'js> {
        self.inner.keep_alive_guards.set(self.inner.keep_alive_guards.get() + 1);
        // SAFETY: the runtime's VM, on its thread.
        unsafe { ffi::bun_embed_vm_ref_keep_alive(self.inner.vm) };
        EventLoopKeepAlive { ctx: *self }
    }

    /// Whether anything (a timer, a socket, a subprocess, …) keeps Bun's event
    /// loop alive.
    pub fn is_event_loop_alive(&self) -> bool {
        // SAFETY: the runtime's VM, on its thread.
        unsafe { ffi::bun_embed_vm_is_event_loop_alive(self.inner.vm) }
    }

    /// Do what is due in Bun's event loop now, without waiting for anything. Does
    /// nothing inside a function that script called.
    pub fn tick(&self) {
        self.poll_events();
        self.run_tasks();
    }

    /// The part of [`Self::tick`] for timers, immediates, sockets and files.
    pub(crate) fn poll_events(&self) {
        if self.inner.depth.get() == 0 {
            // SAFETY: the runtime's VM, on its thread, with no script on the stack.
            unsafe { ffi::bun_embed_vm_wait(self.inner.vm, 0) };
            self.resume_panic();
        }
    }

    /// The part of [`Self::tick`] for what those and other threads have queued. It
    /// makes no system call.
    pub(crate) fn run_tasks(&self) {
        self.inner.heap.free_dead();
        if self.inner.depth.get() == 0 {
            // SAFETY: the runtime's VM, on its thread, with no script on the stack.
            unsafe { ffi::bun_embed_vm_tick(self.inner.vm) };
            self.resume_panic();
        }
    }

    /// Run the promise reactions that are ready. Does nothing inside a function
    /// that script called: they run when that script is done.
    pub fn drain_microtasks(&self) {
        if self.inner.depth.get() == 0 {
            // SAFETY: the runtime's VM, on its thread, with no script on the stack.
            unsafe { ffi::bun_embed_vm_drain_microtasks(self.inner.vm) };
            self.resume_panic();
        }
    }

    /// Run the calls queued with [`Function::defer`], but not those that they queue
    /// in turn: a function that defers itself would leave nothing else a turn.
    /// Returns whether there were any.
    pub(crate) fn run_deferred(&self) -> bool {
        let count = self.inner.deferred.borrow().len();
        for _ in 0..count {
            let job = self.inner.deferred.borrow_mut().pop_front();
            // A nested call may have run the rest.
            let Some(job) = job else { break };
            if let Err(error) = job() {
                // Nothing waits for the result, as for a callback of a timer.
                self.report_error(error);
            }
        }
        count > 0
    }

    /// Give an error that nothing handles to `process.on("uncaughtException")`, or
    /// else to the [error hook](crate::Runtime::set_error_hook) or stderr. From the
    /// error hook itself it goes to stderr.
    pub fn report_error(&self, error: Error) {
        let error = error.into_value(self);
        // SAFETY: the runtime's VM, on its thread, and a live value.
        unsafe { ffi::bun_embed_vm_report_error(self.inner.vm, error.raw()) };
        self.resume_panic();
    }

    /// Whether an error that nothing handled has ended the program, whatever is left to
    /// do. Under `bun run`, the process then exits with 1. A host that does not call
    /// [`Runtime::finish_process`](crate::Runtime::finish_process) can do the same with
    /// this; `process.exitCode` does not tell.
    ///
    /// Always `false` without an [`entrypoint`](crate::RuntimeOptions::entrypoint).
    pub fn is_program_over(&self) -> bool {
        // SAFETY: the runtime's VM, on its thread.
        unsafe { ffi::bun_embed_vm_is_exiting(self.inner.vm) }
    }

    /// `waiting` is what waits for the answer; see [`Executor::has_tasks`].
    pub(crate) fn has_pending_jobs(&self, waiting: Waiting) -> bool {
        let has_jobs = !self.inner.deferred.borrow().is_empty() || self.inner.executor.has_tasks(waiting) || self.is_event_loop_alive();
        has_jobs && !self.is_program_over()
    }

    /// Whether anything is left that could settle a promise. Unlike
    /// [`Self::has_pending_jobs`], this counts what does not keep the loop alive.
    pub(crate) fn has_work_left(&self) -> bool {
        !self.inner.deferred.borrow().is_empty()
            || self.inner.executor.has_tasks(Waiting::Thread)
            // SAFETY: the runtime's VM, on its thread.
            || unsafe { ffi::bun_embed_vm_has_work_left(self.inner.vm) }
    }

    pub(crate) fn run_pending_job(&self) -> Result<bool> {
        let job = self.inner.deferred.borrow_mut().pop_front();
        match job {
            Some(job) => job()?,
            None => {
                self.inner.executor.run_ready();
                self.tick();
            }
        }
        Ok(self.has_pending_jobs(Waiting::Thread))
    }

    /// Run one deferred call, or if there is none, whatever else is due now.
    /// Returns whether there is more to do, now or later. The error of a deferred
    /// call is reported like any other that nothing handles.
    pub fn execute_pending_job(&self) -> bool {
        self.run_pending_job().unwrap_or_else(|error| {
            self.report_error(error);
            self.has_pending_jobs(Waiting::Thread)
        })
    }

    /// Run the event loop, waiting as needed, until nothing is left that keeps it
    /// alive: no timers, sockets, subprocesses, deferred calls or spawned futures.
    /// A future that only waits for a promise, and that directly, stays behind if
    /// nothing is left that could settle it.
    ///
    /// With an [`entrypoint`](crate::RuntimeOptions::entrypoint), an error that nothing
    /// handles ends the program, and with it this, even if a timer is still running.
    ///
    /// Futures that wait for tokio's timers or sockets need tokio to run on other
    /// threads, or [`AsyncRuntime::idle`](crate::AsyncRuntime::idle).
    pub fn run_until_idle(&self) {
        self.run_until(|| self.is_program_over(), || self.has_pending_jobs(Waiting::Thread));
    }

    /// Run the event loop, and block the thread while there is nothing to do, until
    /// `is_done`, or until `may_go_on` says that waiting would be useless. Does nothing
    /// inside a function that script called.
    pub(crate) fn run_until(&self, is_done: impl Fn() -> bool, may_go_on: impl Fn() -> bool) {
        let mut busy_rounds = BusyRounds::default();
        while self.inner.depth.get() == 0 && !is_done() {
            let mut progress = self.run_deferred();
            progress |= self.inner.executor.run_ready();
            self.run_tasks();
            if busy_rounds.count(progress) {
                self.poll_events();
            }
            if progress {
                continue;
            }
            if is_done() || !may_go_on() {
                return;
            }
            self.inner.executor.wait(self, Wait::Forever, || false);
        }
    }

    /// Collect garbage now, and free the Rust data of what was collected.
    pub fn run_gc(&self) {
        // SAFETY: the runtime's VM, on its thread.
        unsafe { ffi::bun_embed_vm_garbage_collect(self.inner.vm) };
        self.resume_panic();
        self.inner.heap.free_dead();
    }

    /// Tell the garbage collector that script has got hold of `bytes` more of Rust's
    /// memory, with an instance or function that owns a large buffer, for example. The
    /// collector only knows the size of the Rust value itself, and would let many of
    /// them pile up before it frees the ones that are not in use.
    ///
    /// It forgets the number each time it has looked at all objects, so there is no
    /// need to take it back.
    ///
    /// ```no_run
    /// # use rbun::{Class, Ctx, class::Trace};
    /// #[rbun::class]
    /// #[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
    /// struct Image { pixels: Vec<u8> }
    ///
    /// #[rbun::methods]
    /// impl Image {
    ///     #[qjs(constructor)]
    ///     fn new(ctx: Ctx<'_>, width: usize, height: usize) -> Self {
    ///         let pixels = vec![0; width * height * 4];
    ///         ctx.report_memory(pixels.len());
    ///         Image { pixels }
    ///     }
    /// }
    /// ```
    pub fn report_memory(&self, bytes: usize) {
        // SAFETY: a live context. A collection runs no script and no destructors.
        unsafe { ffi::bun_embed_gc_report_memory(self.global(), bytes) };
    }

    /// Run a future on the runtime's executor. It makes progress whenever Rust
    /// drives the event loop: in `async_with`, `Promise::finish`,
    /// `run_until_idle` or `AsyncRuntime::drive`.
    pub fn spawn<F>(&self, future: F)
    where
        F: Future<Output = ()> + 'js,
    {
        self.inner.executor.spawn(future);
    }

    // ─── Values ───

    pub fn globals(&self) -> Object<'js> {
        // SAFETY: a live context, whose global object lives as long.
        Object(unsafe { Value::from_raw(*self, ffi::JSContextGetGlobalObject(self.global())) })
    }

    pub(crate) fn string(&self, value: &str) -> Result<Value<'js>> {
        // SAFETY: a live context. The call copies the string.
        self.check_value(|exception| unsafe { ffi::bun_embed_string_create(self.global(), value.as_ptr(), value.len(), exception) })
    }

    pub fn new_object(&self) -> Result<Object<'js>> {
        Object::new(*self)
    }

    pub fn new_array(&self) -> Result<Array<'js>> {
        Array::new(*self)
    }

    pub(crate) fn error_of(&self, kind: ErrorKind, message: &str) -> Value<'js> {
        // SAFETY: a live context. The call copies the message.
        unsafe { Value::from_raw(*self, ffi::bun_embed_error_create(self.global(), kind as i32, message.as_ptr(), message.len())) }
    }

    /// Fail for text that is longer than a JavaScript string can be, which the
    /// calls that do not make a string of it first cannot report.
    fn check_text_length(&self, text: &str) -> Result<()> {
        if text.len() > i32::MAX as usize {
            return Err(Exception::throw_range(self, "the text is longer than a JavaScript string can be"));
        }
        Ok(())
    }

    /// `new Error(message)`.
    pub fn new_error(&self, message: &str) -> Value<'js> {
        self.error_of(ErrorKind::Error, message)
    }

    /// `new TypeError(message)`.
    pub fn new_type_error(&self, message: &str) -> Value<'js> {
        self.error_of(ErrorKind::Type, message)
    }

    /// `new RangeError(message)`.
    pub fn new_range_error(&self, message: &str) -> Value<'js> {
        self.error_of(ErrorKind::Range, message)
    }

    /// `new ReferenceError(message)`.
    pub fn new_reference_error(&self, message: &str) -> Value<'js> {
        self.error_of(ErrorKind::Reference, message)
    }

    /// `new SyntaxError(message)`.
    pub fn new_syntax_error(&self, message: &str) -> Value<'js> {
        self.error_of(ErrorKind::Syntax, message)
    }

    /// `JSON.parse(json)`.
    pub fn json_parse<S: AsRef<[u8]>>(&self, json: S) -> Result<Value<'js>> {
        let json = core::str::from_utf8(json.as_ref())?;
        self.check_text_length(json)?;
        // SAFETY: a live context. The call reads the text.
        self.check_value(|exception| unsafe { ffi::bun_embed_json_parse(self.global(), json.as_ptr(), json.len(), exception) })
    }

    /// `JSON.stringify(value)`; `None` for values that JSON cannot represent.
    pub fn json_stringify<V: IntoJs<'js>>(&self, value: V) -> Result<Option<JsString<'js>>> {
        let value = value.into_js(self)?;
        // SAFETY: a live context and value.
        let json = self.check_value(|exception| unsafe { ffi::bun_embed_json_stringify(self.global(), value.raw(), exception) })?;
        Ok(json.into_string())
    }

    /// `JSON.stringify(value, replacer)`.
    pub fn json_stringify_replacer<V, R>(&self, value: V, replacer: R) -> Result<Option<JsString<'js>>>
    where
        V: IntoJs<'js>,
        R: IntoJs<'js>,
    {
        self.json_stringify_replacer_space(value, replacer, ())
    }

    /// `JSON.stringify(value, replacer, space)`.
    pub fn json_stringify_replacer_space<V, R, S>(&self, value: V, replacer: R, space: S) -> Result<Option<JsString<'js>>>
    where
        V: IntoJs<'js>,
        R: IntoJs<'js>,
        S: IntoJs<'js>,
    {
        let json: Value<'js> = self.helper("stringify")?.call((value, replacer, space))?;
        Ok(json.into_string())
    }

    /// Convert anything that implements [`IntoJs`] to a value.
    pub fn value<V: IntoJs<'js>>(&self, value: V) -> Result<Value<'js>> {
        value.into_js(self)
    }

    // ─── Exceptions ───

    /// Take the pending exception. `undefined` if there is none.
    pub fn catch(&self) -> Value<'js> {
        match self.inner.pending_exception.take() {
            Some(handle) => Value { ctx: *self, handle },
            None => Value::new_undefined(*self),
        }
    }

    /// Make `value` the pending exception and return `Error::Exception`.
    pub fn throw(&self, value: Value<'js>) -> Error {
        let previous = self.inner.pending_exception.replace(Some(value.into_handle()));
        if let Some(previous) = previous {
            self.inner.heap.release(&previous);
        }
        Error::Exception
    }

    pub(crate) fn throw_raw(&self, raw: RawValue) -> Error {
        // SAFETY: an exception that a call reported just now.
        self.throw(unsafe { Value::from_raw(*self, raw) })
    }

    /// Run something whose exception does not matter, and leave the exception
    /// that was pending as it was.
    pub(crate) fn quietly<R>(&self, run: impl FnOnce() -> Result<R>) -> Option<R> {
        let pending = self.inner.pending_exception.take();
        let result = run().ok();
        if let Some(discarded) = self.inner.pending_exception.replace(pending) {
            self.inner.heap.release(&discarded);
        }
        result
    }

    // ─── User data ───

    /// Store a value that [`Ctx::userdata`] finds by its type. Returns the one it
    /// replaces.
    pub fn store_userdata<U: JsLifetime<'js> + 'js>(&self, data: U) -> Result<Option<Rc<U::Changed<'static>>>> {
        // SAFETY: the same type with another lifetime, by the contract of
        // `JsLifetime`. The runtime outlives the data, which stays on this thread.
        let data: U::Changed<'static> = unsafe { change_lifetime(data) };
        let previous = self.inner.userdata.borrow_mut().insert(TypeId::of::<U::Changed<'static>>(), Rc::new(data));
        Ok(previous.and_then(|previous| previous.downcast().ok()))
    }

    pub fn userdata<U: JsLifetime<'js> + 'js>(&self) -> Option<UserDataGuard<U::Changed<'static>>> {
        let data = self.inner.userdata.borrow().get(&TypeId::of::<U::Changed<'static>>()).cloned();
        data.and_then(|data| data.downcast().ok()).map(UserDataGuard)
    }

    /// Remove user data. Fails with [`Error::UserDataBorrow`] while a
    /// [`UserDataGuard`] for it exists.
    pub fn remove_userdata<U: JsLifetime<'js> + 'js>(&self) -> Result<Option<Rc<U::Changed<'static>>>> {
        let id = TypeId::of::<U::Changed<'static>>();
        let mut userdata = self.inner.userdata.borrow_mut();
        if userdata.get(&id).is_some_and(|data| Rc::strong_count(data) > 1) {
            return Err(Error::UserDataBorrow);
        }
        Ok(userdata.remove(&id).and_then(|data| data.downcast().ok()))
    }

    // ─── Internals ───

    /// A string to use as a property key. The runtime remembers short ones, so
    /// that using a key again does not make another string.
    pub fn intern(&self, name: &str) -> Result<Value<'js>> {
        if name.len() > LONGEST_CACHED_ATOM {
            return self.string(name);
        }
        if let Some(handle) = self.inner.atoms.borrow().get(name) {
            // SAFETY: the cache keeps it alive.
            return Ok(unsafe { Value::from_raw(*self, handle.raw()) });
        }
        // SAFETY: a live context. The call copies the string.
        let atom = unsafe { Value::from_raw(*self, ffi::bun_embed_atom_create(self.global(), name.as_ptr(), name.len())) };
        let mut atoms = self.inner.atoms.borrow_mut();
        if atoms.len() >= MOST_CACHED_ATOMS {
            // Keys that come from data rather than code. The rest come back soon.
            atoms.drain().for_each(|(_, handle)| self.inner.heap.release(&handle));
        }
        atoms.insert(name.into(), atom.clone().into_handle());
        Ok(atom)
    }

    /// Call `use_key` with the bits of what [`Self::intern`] returns, for a key that is
    /// only used for one call into JavaScriptCore. That call keeps it alive itself.
    #[inline]
    pub(crate) fn with_interned<R>(&self, name: &str, use_key: impl FnOnce(RawValue) -> R) -> Result<R> {
        let known = self.inner.atoms.borrow().get(name).map(Handle::raw);
        match known {
            Some(raw) => Ok(use_key(raw)),
            None => self.intern(name).map(|key| use_key(key.raw())),
        }
    }

    /// One of the [`HELPERS`].
    pub(crate) fn helper(&self, name: &'static str) -> Result<Function<'js>> {
        if let Some(helper) = self.kept(name) {
            return Ok(Function(Object(helper)));
        }
        let url = file_url(&self.inner.cwd.join(HOST_SCRIPT));
        let make: Function<'js> = self.eval_with_source_url(HELPERS, &url)?;
        let evict = Function::new_named(*self, "evict", |ctx: Ctx<'js>, name: String| ctx.evict_module(&name))?;
        let stringify = self.check_value(|exception| {
            // SAFETY: a live context.
            unsafe { ffi::bun_embed_json_stringify_function(self.global(), exception) }
        })?;
        let helpers: Object<'js> = make.call((Symbol::iterator(*self), evict))?;
        self.keep("stringify", stringify);
        for name in ["import", "importOnce", "getIterator", "makeIterable"] {
            self.keep(name, helpers.get(name)?);
        }
        Ok(Function(Object(self.kept(name).unwrap_or_else(|| panic!("there is no helper `{name}`")))))
    }

    /// `Symbol[name]`.
    pub(crate) fn well_known_symbol(&self, name: &'static str) -> Symbol<'js> {
        Symbol(self.kept(name).unwrap_or_else(|| {
            // SAFETY: a live context. The call reads the name, and returns a new handle.
            let symbol = unsafe {
                Value::from_raw(*self, ffi::bun_embed_symbol_well_known(self.global(), name.as_ptr(), name.len()))
            };
            assert!(symbol.is_symbol(), "there is no `Symbol.{name}`");
            self.keep(name, symbol.clone());
            symbol
        }))
    }

    fn kept(&self, name: &'static str) -> Option<Value<'js>> {
        let raw = self.inner.helpers.borrow().get(name).map(Handle::raw)?;
        // SAFETY: the table keeps it alive.
        Some(unsafe { Value::from_raw(*self, raw) })
    }

    fn keep(&self, name: &'static str, value: Value<'js>) {
        let previous = self.inner.helpers.borrow_mut().insert(name, value.into_handle());
        // Making the helpers can get here again.
        if let Some(previous) = previous {
            self.inner.heap.release(&previous);
        }
    }
}

/// A `transmute` between two types that are the same but for their lifetimes,
/// which `transmute` itself cannot check for a generic type.
///
/// # Safety
/// `A` and `B` are the same type up to lifetimes.
pub(crate) unsafe fn change_lifetime<A, B>(value: A) -> B {
    const { assert!(size_of::<A>() == size_of::<B>() && align_of::<A>() == align_of::<B>()) };
    let value = core::mem::ManuallyDrop::new(value);
    // SAFETY: the caller's contract. The original is not dropped.
    unsafe { core::mem::transmute_copy(&*value) }
}

/// The name of the script with the helpers, from which `import()` in Rust resolves.
const HOST_SCRIPT: &str = "[rbun-host].js";

/// Evaluates to a function that returns operations that JavaScriptCore has no API for.
/// Most programs need none, so it is compiled when the first of them is used. Script may
/// have changed the globals by then, so this uses none but for the errors it throws.
const HELPERS: &str = r#""use strict";
((iterator, evict) => ({
  import: (specifier) => import(specifier),
  importOnce: async (specifier) => {
    try {
      return await import(specifier);
    } finally {
      evict(specifier);
    }
  },
  getIterator: (value) => {
    const method = value?.[iterator];
    if (typeof method === "function") return method.call(value);
    if (typeof value?.next === "function") return value;
    throw new TypeError("the value is not iterable");
  },
  makeIterable: (next) => ({ next, [iterator]() { return this; } }),
}))
"#;
