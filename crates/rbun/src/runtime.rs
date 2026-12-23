//! [`Runtime`] and [`Context`]: the synchronous half of the API, shaped after
//! `rquickjs::{Runtime, Context}`.
//!
//! Bun has one VM per thread, with one global object, and it never takes a VM
//! down. So:
//! - the first `Runtime::new()` on a thread boots Bun. Later calls on that
//!   thread return handles to the same VM, whose state they share;
//! - a [`Context`] is a handle to its runtime and not a realm of its own;
//! - a runtime cannot leave its thread, which holds JavaScriptCore's lock from
//!   then on, as the main thread of the `bun` command does;
//! - what belongs to a runtime lives as long as the process.

use core::any::{Any, TypeId};
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::ops::Deref;
use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::async_rt::{Executor, Waiting};
use crate::class::ClassEntry;
use crate::error::{Error, Result};
use crate::ffi::{self, BunEmbedBytes, RawGlobal, RawValue};
use crate::heap::{Handle, Heap};
use crate::loader::{Loader, Resolver};
use crate::module::ModuleRegistry;
use crate::utils::FastHasher;
use crate::value::{Object, Value};

pub use crate::ctx::{Ctx, EvalOptions, EventLoopKeepAlive};

/// How to boot a [`Runtime`].
#[derive(Debug, Clone)]
pub struct RuntimeOptions {
    /// The directory that modules resolve from, and `process.cwd()`.
    pub cwd: PathBuf,
    /// The program that the runtime is there to run, if there is one. This is
    /// what `Bun.main`, `import.meta.main`, `require.main` and `process.argv[1]`
    /// go by. With it, the runtime treats errors as `bun run` does: one that
    /// nothing handles ends the program (see [`Runtime::finish_process`]). A
    /// runtime without it reports the error and goes on.
    pub entrypoint: Option<PathBuf>,
    /// `process.argv` from index 2 on: the arguments of the program.
    pub arguments: Vec<OsString>,
    /// `process.execArgv`: what Bun should take for the flags of its own command
    /// line, such as `-e` and the source for a program without a file. The flags of
    /// the host are not among them. This is for the whole process, and only the first
    /// runtime decides it.
    pub exec_arguments: Vec<OsString>,
    /// Use less memory at the cost of speed, like `bun --smol`.
    pub smol: bool,
    /// Take over signals like `SIGSEGV` and the Rust panic hook, to print Bun's
    /// crash report. For hosts that are nothing but a Bun process. This is for the
    /// whole process, and only the first runtime decides it.
    pub install_crash_handler: bool,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        RuntimeOptions {
            cwd: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            entrypoint: None,
            arguments: Vec::new(),
            exec_arguments: Vec::new(),
            smol: false,
            install_crash_handler: false,
        }
    }
}

thread_local! {
    static CURRENT: Cell<Option<&'static RuntimeInner>> = const { Cell::new(None) };
}

/// The runtime of this thread, for callbacks from Bun that carry no data.
pub(crate) fn current() -> Option<&'static RuntimeInner> {
    CURRENT.get()
}

/// Called with `(ctx, specifier, import_meta)`; see [`Runtime::set_import_meta_hook`].
pub type ImportMetaHook = Box<dyn for<'js> Fn(Ctx<'js>, Value<'js>, Object<'js>)>;
/// Called with `(ctx, error)`; see [`Runtime::set_error_hook`].
pub type ErrorHook = Box<dyn for<'js> Fn(Ctx<'js>, Value<'js>)>;
pub(crate) type DeferredJob = Box<dyn FnOnce() -> Result<()>>;

pub(crate) struct RuntimeInner {
    pub(crate) vm: *mut c_void,
    pub(crate) global: RawGlobal,
    /// Never freed.
    pub(crate) host: &'static ffi::Host,
    pub(crate) heap: Heap,
    pub(crate) cwd: PathBuf,
    pub(crate) test_mode: bool,
    /// Whether Bun asks this runtime for modules, which is the last step.
    booted: Cell<bool>,
    /// `RBUN_DEBUG` is set: log how modules resolve.
    pub(crate) debug: bool,
    /// How many [`EventLoopKeepAlive`]s there are.
    pub(crate) keep_alive_guards: Cell<usize>,
    /// How many callbacks from script are on the stack. The event loop cannot
    /// run unless this is zero.
    pub(crate) depth: Cell<usize>,
    /// What a host function panicked with. It cannot unwind through the frames
    /// of JavaScriptCore, so the function throws an error instead, and the panic
    /// goes on where Rust called into script.
    pub(crate) panic: Cell<Option<Box<dyn Any + Send>>>,
    pub(crate) pending_exception: Cell<Option<Handle>>,
    /// Symbols, and functions that script made, for [`Ctx::helper`].
    pub(crate) helpers: RefCell<HashMap<&'static str, Handle, FastHasher>>,
    /// Strings that were used as property keys.
    pub(crate) atoms: RefCell<HashMap<Box<str>, Handle, FastHasher>>,
    pub(crate) classes: RefCell<HashMap<TypeId, ClassEntry, FastHasher>>,
    pub(crate) userdata: RefCell<HashMap<TypeId, Rc<dyn Any>, FastHasher>>,
    pub(crate) modules: RefCell<ModuleRegistry>,
    pub(crate) resolver: RefCell<Option<Box<dyn Resolver>>>,
    pub(crate) loader: RefCell<Option<Box<dyn Loader>>>,
    pub(crate) import_meta_hook: RefCell<Option<Rc<ImportMetaHook>>>,
    error_hook: RefCell<Option<Rc<ErrorHook>>>,
    pub(crate) executor: Executor,
    /// Calls queued by [`Function::defer`](crate::Function::defer).
    pub(crate) deferred: RefCell<VecDeque<DeferredJob>>,
}

/// Counts one callback from script for as long as it lives.
pub(crate) struct Entered(&'static RuntimeInner);

impl RuntimeInner {
    pub(crate) fn enter(&'static self) -> Entered {
        self.depth.set(self.depth.get() + 1);
        Entered(self)
    }
}

impl Drop for Entered {
    fn drop(&mut self) {
        self.0.depth.set(self.0.depth.get() - 1);
    }
}

/// The embedded Bun VM of a thread.
#[derive(Clone, Copy)]
pub struct Runtime {
    pub(crate) inner: &'static RuntimeInner,
}

/// Counters from one file executed by Bun's native `bun:test` runner.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TestResult {
    pub pass: u32,
    pub fail: u32,
    pub skip: u32,
    pub todo: u32,
    pub expectations: u32,
    pub files: u32,
    pub unhandled_errors: u32,
}

impl TestResult {
    pub fn passed(self) -> bool {
        self.fail == 0 && self.unhandled_errors == 0
    }
}

impl Runtime {
    /// Boot Bun on this thread, in the current directory of the process. Returns
    /// the runtime that the thread already has, if it has one.
    pub fn new() -> Result<Runtime> {
        Runtime::new_with(RuntimeOptions::default())
    }

    /// Boot Bun on this thread. If the thread has a runtime already, this returns
    /// that one and ignores the options.
    ///
    /// JavaScriptCore takes the size of the stack from the thread. For deep
    /// recursion in script, spawn the thread with a larger one.
    pub fn new_with(options: RuntimeOptions) -> Result<Runtime> {
        Self::boot(options, false)
    }

    /// Boot Bun on this thread with its native `bun:test` runner, to run one file
    /// with [`Runtime::run_test_file`].
    ///
    /// A process has either ordinary runtimes or test runtimes, because Bun keeps
    /// the mode in process globals.
    pub fn new_test_with(options: RuntimeOptions) -> Result<Runtime> {
        Self::boot(options, true)
    }

    fn boot(options: RuntimeOptions, test_mode: bool) -> Result<Runtime> {
        if let Some(inner) = current() {
            if inner.test_mode != test_mode {
                return Err(Error::Init("this thread has a runtime of the other kind (ordinary or `bun:test`)".into()));
            }
            if !inner.booted.get() {
                return Err(Error::Init("the runtime of this thread failed to start".into()));
            }
            return Ok(Runtime { inner });
        }

        // SAFETY: takes no arguments, and exists in every version of the library.
        let abi_version = unsafe { ffi::bun_embed_abi_version() };
        if abi_version != ffi::ABI_VERSION {
            return Err(Error::Init(format!(
                "this version of rbun needs a Bun library with ABI version {}, but the one it was linked with has version {abi_version}",
                ffi::ABI_VERSION,
            )));
        }

        let cwd = std::path::absolute(&options.cwd)?;
        let cwd = cwd.canonicalize().unwrap_or(cwd);
        let entrypoint = options.entrypoint.as_deref().map(std::path::absolute).transpose()?;
        let bytes_of = |arguments: &[OsString]| -> Vec<BunEmbedBytes> {
            arguments.iter().map(|argument| BunEmbedBytes::new(argument.as_encoded_bytes())).collect()
        };
        let arguments = bytes_of(&options.arguments);
        let exec_arguments = bytes_of(&options.exec_arguments);
        let vm_options = ffi::BunEmbedVmOptions {
            cwd: BunEmbedBytes::new(cwd.as_os_str().as_encoded_bytes()),
            main: BunEmbedBytes::new(entrypoint.as_ref().map_or(&[], |path| path.as_os_str().as_encoded_bytes())),
            arguments: arguments.as_ptr(),
            argument_count: arguments.len(),
            test_mode,
            smol: options.smol,
        };
        static PROCESS: std::sync::Once = std::sync::Once::new();
        // SAFETY: this happens once, before the process has any VM, and the arguments
        // outlive the call.
        PROCESS.call_once(|| unsafe {
            ffi::bun_embed_init(exec_arguments.as_ptr(), exec_arguments.len(), options.install_crash_handler);
            ffi::bun_embed_set_import_meta_callback(Some(crate::module::import_meta_callback));
        });
        // SAFETY: the options outlive the call, which copies what it keeps.
        let vm = unsafe { ffi::bun_embed_vm_create(&vm_options) };
        if vm.is_null() {
            return Err(Error::Init(last_error()));
        }

        // SAFETY: the VM was made on this thread just now.
        let global = unsafe { ffi::bun_embed_vm_global_object(vm) };
        let inner: &'static RuntimeInner = Box::leak(Box::new(RuntimeInner {
            vm,
            global,
            // SAFETY: the VM's global object. What the call returns is never freed.
            host: unsafe { &*ffi::bun_embed_host_create(global) },
            heap: Heap::new(),
            cwd,
            test_mode,
            booted: Cell::new(false),
            debug: std::env::var_os("RBUN_DEBUG").is_some(),
            keep_alive_guards: Cell::new(0),
            depth: Cell::new(0),
            panic: Cell::new(None),
            pending_exception: Cell::new(None),
            helpers: RefCell::default(),
            atoms: RefCell::default(),
            classes: RefCell::default(),
            userdata: RefCell::default(),
            modules: RefCell::default(),
            resolver: RefCell::new(None),
            loader: RefCell::new(None),
            import_meta_hook: RefCell::new(None),
            error_hook: RefCell::new(None),
            executor: Executor::new(vm, global),
            deferred: RefCell::default(),
        }));
        CURRENT.set(Some(inner));
        // SAFETY: the VM's global object, whose heap this is the first to attach to.
        unsafe { inner.heap.attach(inner.global) };

        let runtime = Runtime { inner };
        runtime.with(|ctx| {
            let booted = crate::module::set_hooks(ctx);
            booted.map_err(|error| Error::Init(crate::utils::format_error(&ctx, error)))
        })?;
        inner.booted.set(true);
        Ok(runtime)
    }

    /// Run source as the program of `bun -e`, with static imports and top-level
    /// `await`. The runtime needs an [`entrypoint`](RuntimeOptions::entrypoint)
    /// that ends in `/[eval]`, and can do this once.
    ///
    /// Bun reports an error in the program itself, and
    /// [`Runtime::finish_process`] ends the process with the code for it.
    ///
    /// Fails with [`Error::WouldBlock`] inside a function that script called.
    pub fn run_eval_source(&self, source: impl AsRef<[u8]>) -> Result<()> {
        let status = self.let_bun_drive(|| {
            // SAFETY: the runtime's VM, on its thread, with no script on the stack.
            // The call copies the source.
            unsafe { ffi::bun_embed_vm_run_eval(self.inner.vm, BunEmbedBytes::new(source.as_ref())) }
        })?;
        match status {
            0 | 1 => Ok(()),
            _ => Err(Error::Init(last_error())),
        }
    }

    /// End the process as `bun run` does once the program is done: run the event
    /// loop until nothing is left, emit `beforeExit` and `exit`, and exit with the
    /// program's code. Deferred calls and spawned futures count as part of the
    /// program.
    ///
    /// # Panics
    /// Inside a function that script called, where the event loop cannot run.
    pub fn finish_process(&self) -> ! {
        let vm = self.inner.vm;
        assert_eq!(self.inner.depth.get(), 0, "finish_process was called inside a function that script called");
        let ctx = Ctx::from_inner(self.inner);
        ctx.run_until_idle();
        self.inner.executor.finishing.set(true);
        // For what `beforeExit` starts.
        let _bun_drives = self.inner.executor.let_bun_drive(&ctx);
        // SAFETY: the runtime's VM, on its thread, with no script on the stack.
        unsafe { ffi::bun_embed_vm_finish_process(vm) }
    }

    /// Make a call that runs Bun's event loop.
    fn let_bun_drive<R>(&self, call: impl FnOnce() -> R) -> Result<R> {
        if self.inner.depth.get() != 0 {
            return Err(Error::WouldBlock);
        }
        self.with(|ctx| {
            let bun_drives = self.inner.executor.let_bun_drive(&ctx);
            let result = call();
            drop(bun_drives);
            ctx.resume_panic();
            Ok(result)
        })
    }

    /// Run one file with Bun's native `bun:test` runner, on a runtime from
    /// [`Runtime::new_test_with`].
    ///
    /// This uses the runtime up: Bun takes the runner down and emits `exit`
    /// before it returns. The host should end the process with the result.
    ///
    /// Fails with [`Error::WouldBlock`] inside a function that script called.
    pub fn run_test_file(&self, path: impl AsRef<Path>) -> Result<TestResult> {
        if !self.inner.test_mode {
            return Err(Error::Init("run_test_file needs a runtime from Runtime::new_test_with".into()));
        }
        let path = path.as_ref().canonicalize()?;
        let mut result = ffi::BunEmbedTestResult::default();
        let status = self.let_bun_drive(|| {
            let path = BunEmbedBytes::new(path.as_os_str().as_encoded_bytes());
            // SAFETY: a test VM on its thread, with no script on the stack. The path and
            // the result outlive the call.
            unsafe { ffi::bun_embed_test_run_file(self.inner.vm, path, &mut result) }
        })?;
        if status == 2 {
            return Err(Error::Init(last_error()));
        }
        Ok(TestResult {
            pass: result.pass,
            fail: result.fail,
            skip: result.skip,
            todo: result.todo,
            expectations: result.expectations,
            files: result.files,
            unhandled_errors: result.unhandled_errors,
        })
    }

    /// Run a closure with a [`Ctx`]. The same as [`Context::with`], because a
    /// runtime has one context.
    pub fn with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(Ctx<'_>) -> R,
    {
        /// Also when `f` panics.
        struct HandOver(&'static RuntimeInner);
        impl Drop for HandOver {
            fn drop(&mut self) {
                self.0.executor.hand_over(&Ctx::from_inner(self.0));
            }
        }
        let _hand_over = HandOver(self.inner);
        f(Ctx::from_inner(self.inner))
    }

    /// The directory that modules resolve from.
    pub fn cwd(&self) -> &Path {
        &self.inner.cwd
    }

    /// Ask this [`Resolver`] and [`Loader`] about each import before Bun resolves
    /// it. See [`crate::loader`].
    ///
    /// # Panics
    /// If one of those it replaces calls this.
    pub fn set_loader<R, L>(&self, resolver: R, loader: L)
    where
        R: Resolver + 'static,
        L: Loader + 'static,
    {
        // What was there is dropped after the borrow: its destructor may use the runtime.
        drop(self.inner.resolver.replace(Some(Box::new(resolver))));
        drop(self.inner.loader.replace(Some(Box::new(loader))));
    }

    /// Call `hook` with the `import.meta` of each module that uses it and is loaded
    /// from now on, before the module can see it. What the hook sets on the object
    /// is there for the module.
    ///
    /// JavaScriptCore has no way to ask for the `import.meta` of a module later.
    /// For a module that was declared from Rust there is
    /// [`Module::meta`](crate::Module::meta).
    ///
    /// ```no_run
    /// # use rbun::{Runtime, Result};
    /// # fn main() -> Result<()> {
    /// let rt = Runtime::new()?;
    /// rt.set_import_meta_hook(Some(Box::new(|_ctx, _specifier, meta| {
    ///     let _ = meta.set("answer", 42);
    /// })));
    /// # Ok(())
    /// # }
    /// ```
    pub fn set_import_meta_hook(&self, hook: Option<ImportMetaHook>) {
        drop(self.inner.import_meta_hook.replace(hook.map(Rc::new)));
    }

    /// Call `hook` with each error that nothing in script handles: a rejection
    /// without a handler, or an exception from a timer. Without a hook, Bun prints
    /// them to stderr. `process.on("uncaughtException")` and
    /// `process.on("unhandledRejection")` come first.
    ///
    /// A runtime with an [`entrypoint`](RuntimeOptions::entrypoint) does not call
    /// it: there, such an error ends the program.
    pub fn set_error_hook(&self, hook: Option<ErrorHook>) {
        unsafe extern "C" fn call_hook(data: *mut c_void, error: RawValue) {
            // SAFETY: `data` is the runtime, which is never freed.
            let inner = unsafe { &*data.cast::<RuntimeInner>() };
            let hook = inner.error_hook.borrow().clone();
            let Some(hook) = hook else { return };
            crate::function::call_host(inner, |ctx| {
                // SAFETY: Bun keeps the error alive during the call.
                hook(ctx, unsafe { Value::from_raw(ctx, error) });
            });
        }
        let callback: Option<ffi::ErrorFn> = if hook.is_some() { Some(call_hook) } else { None };
        let previous = self.inner.error_hook.replace(hook.map(Rc::new));
        // SAFETY: the runtime's VM, on its thread, and data that is never freed.
        unsafe {
            ffi::bun_embed_vm_set_error_callback(self.inner.vm, callback, core::ptr::from_ref(self.inner).cast_mut().cast());
        }
        // Its destructor may use the runtime.
        drop(previous);
    }

    /// Whether a deferred call is waiting, or a spawned future for more than a promise,
    /// or whether anything in Bun (a timer, a socket, …) keeps the event loop alive.
    pub fn is_job_pending(&self) -> bool {
        self.with(|ctx| ctx.has_pending_jobs(Waiting::Thread))
    }

    /// Run one deferred call, or if there is none, whatever else is due now.
    /// Returns whether there is more to do, now or later.
    pub fn execute_pending_job(&self) -> Result<bool> {
        self.with(|ctx| ctx.run_pending_job())
    }

    /// Collect garbage now, and free the Rust data of what was collected.
    pub fn run_gc(&self) {
        self.with(|ctx| ctx.run_gc());
    }

    /// Run the event loop until nothing is left to do. See [`Ctx::run_until_idle`].
    pub fn idle(&self) {
        self.with(|ctx| ctx.run_until_idle());
    }

    /// How many values Rust is keeping alive, for tests that look for leaks.
    #[doc(hidden)]
    pub fn handle_count(&self) -> usize {
        self.inner.heap.handle_count()
    }
}

pub(crate) fn last_error() -> String {
    let mut len = 0;
    // SAFETY: a valid out pointer. The bytes stay until the next failing call.
    let message = unsafe {
        let ptr = ffi::bun_embed_last_error(&mut len);
        if ptr.is_null() { &[] } else { core::slice::from_raw_parts(ptr, len) }
    };
    if message.is_empty() { "unknown error".into() } else { String::from_utf8_lossy(message).into_owned() }
}

// ─── Context ─────────────────────────────────────────────────────────────

/// Where script runs. Bun has one realm per VM, so every `Context` of a runtime
/// has the same global object, with all of Bun's globals.
#[derive(Clone, Copy)]
pub struct Context {
    runtime: Runtime,
}

impl Context {
    pub fn full(runtime: &Runtime) -> Result<Context> {
        Ok(Context { runtime: *runtime })
    }

    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// Run a closure with a [`Ctx`].
    pub fn with<F, R>(&self, f: F) -> R
    where
        F: FnOnce(Ctx<'_>) -> R,
    {
        self.runtime.with(f)
    }
}

// ─── User data ───────────────────────────────────────────────────────────

/// Guard returned by [`Ctx::userdata`]; derefs to the stored value.
pub struct UserDataGuard<T>(pub(crate) Rc<T>);

impl<T> Deref for UserDataGuard<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Names a type with its `'js` lifetime replaced, so that rbun can store it and
/// look it up by its `TypeId`. For user data and classes;
/// `#[derive(rbun::derive::JsLifetime)]` writes it.
///
/// # Safety
/// `Changed<'to>` is the same type with `'to` in the place of `'js`.
pub unsafe trait JsLifetime<'js> {
    type Changed<'to>: 'to;
}

macro_rules! js_lifetime_static {
    ($($t:ty),* $(,)?) => {$(
        // SAFETY: there is no lifetime to replace.
        unsafe impl<'js> JsLifetime<'js> for $t { type Changed<'to> = $t; }
    )*};
}
js_lifetime_static!(
    (), bool, char, i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64, std::string::String, PathBuf,
);

macro_rules! js_lifetime_value {
    ($($t:ident),* $(,)?) => {$(
        // SAFETY: replaces the lifetime.
        unsafe impl<'js> JsLifetime<'js> for crate::$t<'js> { type Changed<'to> = crate::$t<'to>; }
    )*};
}
js_lifetime_value!(Value, Object, Function, Constructor, Array, Promise, Exception, String, Symbol, BigInt, ArrayBuffer);

macro_rules! js_lifetime_container {
    ($($t:ident),* $(,)?) => {$(
        // SAFETY: replaces the lifetime.
        unsafe impl<'js, T: JsLifetime<'js>> JsLifetime<'js> for $t<T> { type Changed<'to> = $t<T::Changed<'to>>; }
    )*};
}
js_lifetime_container!(Vec, Option, Box, Rc, RefCell, VecDeque);

// SAFETY: replaces the lifetime.
unsafe impl<'js, C: JsLifetime<'js>> JsLifetime<'js> for crate::Class<'js, C> {
    type Changed<'to> = crate::Class<'to, C::Changed<'to>>;
}


// SAFETY: replaces the lifetime.
unsafe impl<'js, K: 'static, V: JsLifetime<'js>, S: 'static> JsLifetime<'js> for HashMap<K, V, S> {
    type Changed<'to> = HashMap<K, V::Changed<'to>, S>;
}
