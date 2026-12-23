//! `bun_embed_*`: the C ABI that rbun uses to host Bun's VM inside another
//! process. The Rust side of it is `crates/rbun/src/ffi.rs`.
//!
//! This file covers the process, the VM, the event loop and `bun:test`. It
//! follows `bin_entry::main` and `RunCommand::boot_main`, without what belongs
//! to the command line: argument parsing, bunfig, and exiting the process when
//! something fails. `src/jsc/bindings/RbunEmbed.cpp` covers JavaScript values.
//!
//! Threads: a VM belongs to the thread that created it, which holds the JSC API
//! lock from then on, as `Run::start` does. Only `bun_embed_vm_wakeup` and, in the
//! other file, `bun_embed_post` may be called from another thread. A VM lives as long
//! as the process.

#![allow(clippy::missing_safety_doc)]

use core::cell::{Cell, RefCell};
use core::ffi::{c_int, c_void};
use std::sync::{Once, OnceLock};

use bun_core::{CStrRef, EncodedSlice, StackCheck, output};
use bun_jsc::js_promise::Status as PromiseStatus;
use bun_jsc::virtual_machine::{
    ErrorOrigin, IS_MAIN_THREAD_VM, InitOptions, MainEntryPoint, VirtualMachine, VmThread,
};
use bun_jsc::{JSGlobalObject, JSValue};
use bun_options_types::schema::api;

use crate::cli::test_command::{CommandLineReporter, embed as test_command};

/// Increase it with every incompatible change to a `bun_embed_*` function or
/// struct, together with `ABI_VERSION` in `crates/rbun/src/ffi.rs`.
const ABI_VERSION: u32 = 3;

static PROCESS_INIT: Once = Once::new();
static PROCESS_TEST_MODE: OnceLock<bool> = OnceLock::new();

thread_local! {
    static LAST_ERROR: RefCell<String> = const { RefCell::new(String::new()) };
    static ERROR_CALLBACK: Cell<Option<(ErrorCallback, *mut c_void)>> = const { Cell::new(None) };
    static IN_ERROR_CALLBACK: Cell<bool> = const { Cell::new(false) };
    static TEST_REPORTER: Cell<Option<&'static CommandLineReporter>> = const { Cell::new(None) };
    /// A VM is never taken down, so a thread gets one even if setting it up fails.
    static HAS_VM: Cell<bool> = const { Cell::new(false) };
}

/// Bytes that the host lends for one call. `ptr` may be null when `len` is 0.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct BunEmbedBytes {
    ptr: *const u8,
    len: usize,
}

impl BunEmbedBytes {
    /// # Safety
    /// `ptr` is valid for reads of `len` bytes during `'a`, or `len` is 0.
    unsafe fn as_slice<'a>(self) -> &'a [u8] {
        if self.ptr.is_null() || self.len == 0 {
            return &[];
        }
        // SAFETY: the caller's contract.
        unsafe { core::slice::from_raw_parts(self.ptr, self.len) }
    }

    /// # Safety
    /// That of [`Self::as_slice`].
    unsafe fn leak(self) -> &'static [u8] {
        // SAFETY: the caller's contract.
        Box::leak(Box::from(unsafe { self.as_slice() }))
    }
}

#[repr(C)]
pub(crate) struct BunEmbedVmOptions {
    /// Absolute directory that modules resolve from.
    cwd: BunEmbedBytes,
    /// Absolute path of the program, or empty for a VM that is not made to run
    /// one program. It is what `Bun.main`, `import.meta.main`, `process.argv[1]`
    /// and `require.main` go by. The file does not need to exist.
    main: BunEmbedBytes,
    /// `process.argv` from index 2 on.
    arguments: *const BunEmbedBytes,
    argument_count: usize,
    /// Install `bun:test`. All VMs of a process are test VMs or none is, because
    /// Bun keeps the mode in process globals.
    test_mode: bool,
    /// `bun --smol`: a smaller heap that is collected more often.
    smol: bool,
}

/// What `bun_embed_test_run_file` reports.
#[repr(C)]
#[derive(Default)]
pub(crate) struct BunEmbedTestResult {
    pass: u32,
    fail: u32,
    skip: u32,
    todo: u32,
    expectations: u32,
    files: u32,
    unhandled_errors: u32,
}

fn set_last_error(message: String) {
    LAST_ERROR.with(|cell| *cell.borrow_mut() = message);
}

/// # Safety
/// `vm` came from [`bun_embed_vm_create`]. It is never freed.
#[inline]
unsafe fn vm_ref(vm: *mut c_void) -> &'static VirtualMachine {
    debug_assert!(!vm.is_null());
    // SAFETY: the caller's contract.
    unsafe { &*vm.cast::<VirtualMachine>() }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn bun_embed_abi_version() -> u32 {
    ABI_VERSION
}

/// The first thing that a host's `main` calls. `Bun.WebView` starts the current
/// executable again with `BUN_INTERNAL_WEBVIEW_HOST` set, and that process has
/// to become the WebKit host instead of a second copy of the application. In any
/// other process this does nothing.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn bun_embed_run_internal_process_mode() {
    #[cfg(target_os = "macos")]
    if let Some(fd_str) = bun_core::env_var::BUN_INTERNAL_WEBVIEW_HOST::get() {
        let fd: u32 = match bun_core::parse_int::<u32>(fd_str, 10).ok() {
            Some(value) if value <= i32::MAX as u32 => value,
            _ => output::panic(format_args!(
                "Invalid BUN_INTERNAL_WEBVIEW_HOST fd: {}",
                bstr::BStr::new(fd_str),
            )),
        };
        unsafe extern "C" {
            #[link_name = "Bun__WebView__hostMain"]
            safe fn webview_host_main(fd: i32) -> !;
        }
        webview_host_main(fd as i32);
    }
}

/// Everything that is done once per process. Later calls do nothing.
///
/// `exec_arguments`: `process.execArgv`.
///
/// `install_crash_handler`: take over SIGSEGV and the like, and the Rust panic
/// hook, to print Bun's crash report.
///
/// # Safety
/// `exec_arguments` points to `exec_argument_count` byte ranges that are valid for
/// the call, or that count is 0.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_init(
    exec_arguments: *const BunEmbedBytes,
    exec_argument_count: usize,
    install_crash_handler: bool,
) {
    PROCESS_INIT.call_once(|| {
        // What Bun takes for its own command line. Not that of the host, whose
        // flags mean something else.
        let argv0 = std::env::args_os()
            .next()
            .map(std::os::unix::ffi::OsStringExt::into_vec)
            .unwrap_or_default();
        let exec_arguments: &[BunEmbedBytes] = if exec_argument_count == 0 {
            &[]
        } else {
            // SAFETY: the caller's contract, here and below.
            unsafe { core::slice::from_raw_parts(exec_arguments, exec_argument_count) }
        };
        let mut argv: Vec<Option<CStrRef<'static>>> = core::iter::once(argv0)
            .chain(exec_arguments.iter().map(|argument| unsafe { argument.as_slice() }.to_vec()))
            .map(|mut argument| {
                argument.push(0);
                let argument = core::ffi::CStr::from_bytes_until_nul(Box::leak(argument.into_boxed_slice()));
                Some(CStrRef::from(argument.expect("a NUL was appended")))
            })
            .collect();
        let count = argv.len();
        argv.push(None);
        // SAFETY: that many NUL-terminated strings and the null that ends the list, all leaked.
        unsafe { bun_core::init_argv(count as _, argv.leak().as_ptr().cast::<CStrRef<'static>>()) };

        if install_crash_handler {
            bun_crash_handler::init();
        }

        // Writes to a closed socket or pipe have to fail with EPIPE.
        // SAFETY: valid signal numbers and a valid disposition.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_IGN);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        }

        output::stdio::init();
        StackCheck::configure_thread();
        bun_crash_handler::cli_state::set_main_thread_id(bun_threading::current_thread_id());
        bun_core::set_start_time(bun_core::time::nano_timestamp());
        bun_jsc::initialize(bun_jsc::InitializeOptions::default());
    });
}

/// Create this thread's VM and take its API lock for good. Null on failure: see
/// [`bun_embed_last_error`].
///
/// # Safety
/// `options` and what it points to are valid for the call, and
/// [`bun_embed_init`] has returned.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_create(
    options: *const BunEmbedVmOptions,
) -> *mut c_void {
    // SAFETY: the caller's contract.
    match unsafe { create_vm(&*options) } {
        Ok(vm) => core::ptr::from_ref(vm).cast_mut().cast(),
        Err(message) => {
            set_last_error(message);
            core::ptr::null_mut()
        }
    }
}

/// # Safety
/// That of [`bun_embed_vm_create`].
unsafe fn create_vm(options: &BunEmbedVmOptions) -> Result<&'static VirtualMachine, String> {
    if HAS_VM.get() {
        return Err("this thread has a virtual machine already, which could not be set up".into());
    }
    let test_mode = options.test_mode;
    // SAFETY: the caller's contract, here and for the other byte ranges.
    let cwd = unsafe { options.cwd.as_slice() };
    if !cwd.starts_with(b"/") {
        return Err("the working directory of a runtime must be an absolute path".into());
    }
    if *PROCESS_TEST_MODE.get_or_init(|| test_mode) != test_mode {
        return Err("a process cannot have both ordinary and `bun:test` runtimes".into());
    }

    let is_program = options.main.len != 0;
    // Bun keeps `main` for as long as the VM lives.
    let main: &'static [u8] = if is_program {
        // SAFETY: as above.
        unsafe { options.main.leak() }
    } else {
        let separator: &[u8] = if cwd.ends_with(b"/") { b"" } else { b"/" };
        Box::leak([cwd, separator, b"[rbun-host].js"].concat().into_boxed_slice())
    };
    let arguments: Vec<Box<[u8]>> = if options.argument_count == 0 {
        Vec::new()
    } else {
        // SAFETY: as above.
        unsafe { core::slice::from_raw_parts(options.arguments, options.argument_count) }
            .iter()
            .map(|argument| Box::from(unsafe { argument.as_slice() }))
            .collect()
    };

    StackCheck::configure_thread();
    if test_mode {
        bun_jsc::virtual_machine::isBunTest.store(true, core::sync::atomic::Ordering::Relaxed);
        bun_http::http_thread::init(&Default::default());
    }
    bun_ast::initialize_store_or_reset();

    let mut transform_options = api::TransformOptions::default();
    transform_options.absolute_working_dir = Some(cwd.into());
    let vm = VirtualMachine::init(
        Box::leak(Box::new(bun_ast::Log::init())),
        InitOptions {
            transform_options,
            argv: arguments.leak(),
            smol: options.smol,
            mini_mode: options.smol,
            thread: VmThread::Main,
            ..Default::default()
        },
    )
    .map_err(|error| format!("Bun could not create its virtual machine: {error:?}"))?;
    HAS_VM.set(true);

    if test_mode {
        // SAFETY: `init` just made this loader, and nothing else reads it before this returns.
        unsafe { (*vm.transpiler.get().env).map.put_default(b"NODE_ENV", b"test") };
    }
    let configured = vm.transpiler.with_mut(|transpiler| {
        transpiler.options.rewrite_jest_for_tests = test_mode;
        transpiler.options.env.behavior = api::DotEnvBehavior::LoadAllWithoutInlining;
        transpiler.configure_defines().is_ok()
    });
    if !configured {
        return Err("Bun could not read the environment files or defines".into());
    }

    vm.main_entry_point.set(MainEntryPoint::File);
    vm.set_main(Some(main));
    bun_http::async_http::load_env(vm.log, vm.env_loader());
    vm.load_extra_env();
    IS_MAIN_THREAD_VM.set(true);

    // `bun test` runs in UTC unless `TZ` is set. An empty `TZ` is the local zone.
    let default_time_zone: &[u8] = if test_mode { b"Etc/UTC" } else { b"" };
    let time_zone = vm.env_loader().get(b"TZ").unwrap_or(default_time_zone);
    if !time_zone.is_empty() {
        let _ = vm
            .global()
            .set_time_zone(&EncodedSlice::from_bytes(time_zone));
    }

    if test_mode {
        let _ = vm.test_isolation_state.time_zone.set(Box::from(time_zone));
        crate::jsc_hooks::timer_all()
            .zero_delay_is_due_when_idle
            .set(true);
        let reporter = test_command::create_reporter();
        crate::jsc_hooks::runtime_state_of(vm)
            .test_runner
            .set(Some(&reporter.jest));
        TEST_REPORTER.set(Some(reporter));
    } else if !is_program {
        vm.on_unhandled_rejection.set(report_and_continue);
    }

    core::mem::forget(vm.global().vm().get_api_lock());
    Ok(vm)
}

/// `bun run` ends at the first error that nothing handles: Bun counts it, and
/// the loop no longer counts as alive. That is right for one program, but a host
/// that keeps a VM would find that no timer or socket works after the error.
fn report_and_continue(vm: &VirtualMachine, _: &JSGlobalObject, error: JSValue) {
    match ERROR_CALLBACK.get() {
        Some((callback, data)) => {
            // An error from a timer comes in the engine's wrapper, which holds the
            // stack trace. Script and hosts must never see that cell: using it as a
            // value crashes. `to_error` takes out what was thrown, and has nothing
            // for a termination, which is not an error of the script.
            // (`Exception::value` is no help: it returns the wrapper.)
            if !error.is_termination_exception() {
                let outer = IN_ERROR_CALLBACK.replace(true);
                // SAFETY: the contract of `bun_embed_vm_set_error_callback`.
                unsafe { callback(data, error.to_error().unwrap_or(error)) };
                IN_ERROR_CALLBACK.set(outer);
            }
        }
        None => vm.run_error_handler(error, None),
    }
    vm.unhandled_error_counter.set(0);
}

type ErrorCallback = unsafe extern "C" fn(data: *mut c_void, error: JSValue);

/// Hand the errors that nothing in script handles to the host, or with a null
/// `callback` print them to stderr again. Only for a VM without a `main`.
///
/// # Safety
/// `callback` can be called with `data` from now on, and returns without a
/// pending exception.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_set_error_callback(
    _vm: *mut c_void,
    callback: Option<ErrorCallback>,
    data: *mut c_void,
) {
    ERROR_CALLBACK.set(callback.map(|callback| (callback, data)));
}

/// Run one file with `bun:test`. The VM's `exit` listeners run too, so a host
/// can do no more with it than to exit.
///
/// 0: passed. 1: failed. 2: not run, see [`bun_embed_last_error`].
///
/// # Safety
/// `vm` is this thread's VM, `path` is valid for the call and `result` is valid
/// for writes.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_test_run_file(
    vm: *mut c_void,
    path: BunEmbedBytes,
    result: *mut BunEmbedTestResult,
) -> c_int {
    let Some(reporter) = TEST_REPORTER.take() else {
        set_last_error("this runtime has no `bun:test` runner, or has run its file".into());
        return 2;
    };
    // SAFETY: the caller's contract.
    let (vm, path) = unsafe { (vm_ref(vm), path.as_slice()) };
    let outcome = test_command::run_file(reporter, vm, path);
    crate::jsc_hooks::runtime_state_of(vm).test_runner.set(None);
    reporter.jest.bun_test_root.deinit_for_exit();
    output::flush();

    match outcome {
        Ok(outcome) => {
            // SAFETY: the caller's contract.
            unsafe {
                result.write(BunEmbedTestResult {
                    pass: outcome.summary.pass,
                    fail: outcome.summary.fail,
                    skip: outcome.summary.skip,
                    todo: outcome.summary.todo,
                    expectations: outcome.summary.expectations,
                    files: outcome.summary.files,
                    unhandled_errors: outcome.unhandled_errors,
                });
            }
            c_int::from(outcome.failed)
        }
        Err(error) => {
            set_last_error(format!("Bun could not run the test file: {error:?}"));
            2
        }
    }
}

/// The global object, which is also a `JSGlobalContextRef`.
///
/// # Safety
/// `vm` is this thread's VM, here and in every function below.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_global_object(vm: *mut c_void) -> *mut c_void {
    // SAFETY: the caller's contract.
    core::ptr::from_ref(unsafe { vm_ref(vm) }.global())
        .cast_mut()
        .cast()
}

/// Run `source` as `bun -e` does, with static imports and top-level `await`. The
/// VM's `main` has to end in `/[eval]`, and a VM does this once.
///
/// 0: started. 1: threw, and the error is reported. 2: not run, see
/// [`bun_embed_last_error`].
///
/// # Safety
/// `source` is valid for the call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_run_eval(
    vm: *mut c_void,
    source: BunEmbedBytes,
) -> c_int {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    let Some(main) = vm.main().filter(|main| main.ends_with(b"/[eval]")) else {
        set_last_error("the entry point of a runtime that evaluates a program must end in /[eval]".into());
        return 2;
    };
    // SAFETY: the caller's contract. Bun keeps the source.
    let source = bun_ast::Source::init_path_string(main, unsafe { source.leak() });
    if vm.module_loader.eval_source.set(Box::new(source)).is_err() {
        set_last_error("this runtime has already evaluated its program".into());
        return 2;
    }
    let promise = match vm.load_entry_point(Some(main)) {
        Ok(promise) => promise,
        Err(error) => {
            set_last_error(format!("Bun could not load the program: {error:?}"));
            return 2;
        }
    };
    if promise.status() != PromiseStatus::Rejected {
        return 0;
    }
    let origin = if vm.entry_point_is_commonjs() {
        ErrorOrigin::UncaughtException
    } else {
        ErrorOrigin::UnhandledRejection
    };
    let handled = vm.uncaught_exception(vm.global(), promise.result(vm.jsc_vm()), origin);
    promise.set_handled();
    if handled {
        return 0;
    }
    vm.exit_handler.exit_code.set(1);
    vm.exit_handler.requested.set(true);
    1
}

/// Handle what is due now, without waiting. Only with no script on the stack: a
/// call from a function that script called must not get here.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_tick(vm: *mut c_void) {
    // SAFETY: the caller's contract.
    unsafe { vm_ref(vm) }.tick();
}

#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_drain_microtasks(vm: *mut c_void) {
    // SAFETY: the caller's contract.
    unsafe { vm_ref(vm) }.drain_microtasks();
}

/// Whether a microtask checkpoint has anything to do besides running microtasks. For
/// `RbunEmbed.cpp`, which knows of those.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn Rbun__eventLoopOwesCheckpoint(vm: *mut c_void) -> bool {
    // SAFETY: `RbunEmbed.cpp` has it from the global object of the VM.
    let vm = unsafe { vm_ref(vm) };
    let event_loop = vm.event_loop();
    event_loop.deferred_tasks.may_have_unrun_tasks()
        || vm.deferred_task_called_js.get()
        || vm.has_pending_test_step.get()
        || event_loop.uws_loop().has_quic()
}

/// Whether a timer, a socket or a task will still need the loop, or a turn of it has
/// left microtasks or rejections behind, as the listeners of `unhandledRejection` do.
///
/// Unlike `VirtualMachine::is_event_loop_alive`, this is also true after an error that
/// ended a program: the host decides when to finish the process, and until then may
/// wait for something in the loop.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_is_event_loop_alive(vm: *mut c_void) -> bool {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    vm.event_loop().uws_loop().is_active()
        || vm.has_queued_work()
        || bun_jsc::cpp::Bun__hasJobsForCheckpoint(vm.global())
}

/// Whether anything could still run script. Unlike
/// [`bun_embed_vm_is_event_loop_alive`], this counts what `unref()` was called on.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_has_work_left(vm: *mut c_void) -> bool {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    vm.has_work_left() || bun_jsc::cpp::Bun__hasJobsForCheckpoint(vm.global())
}

/// Wait for the next event and handle it, for no longer than `longest_wait_ms`
/// unless that is negative. It waits even if nothing keeps the loop alive.
///
/// Like [`bun_embed_vm_tick`], only with no script on the stack.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_wait(vm: *mut c_void, longest_wait_ms: i64) {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    let longest_wait = (longest_wait_ms >= 0).then_some(longest_wait_ms);
    // Without a handle that is active, the loop does not wait.
    let idle = !vm.event_loop().uws_loop().is_active();
    if idle {
        vm.event_loop().ref_keep_alive();
    }
    crate::jsc_hooks::auto_tick_within(vm, longest_wait);
    if idle {
        vm.event_loop().unref_keep_alive();
    }
}

/// Make [`bun_embed_vm_wait`] return. Any thread may call it.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_wakeup(vm: *mut c_void) {
    // SAFETY: a VM is never freed, and this reads only the loop's wakeup handle.
    unsafe { vm_ref(vm) }.wakeup();
}

/// Count one more thing that keeps the loop alive.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_ref_keep_alive(vm: *mut c_void) {
    // SAFETY: the caller's contract.
    unsafe { vm_ref(vm) }.event_loop().ref_keep_alive();
}

/// Take back one [`bun_embed_vm_ref_keep_alive`].
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_unref_keep_alive(vm: *mut c_void) {
    // SAFETY: the caller's contract.
    unsafe { vm_ref(vm) }.event_loop().unref_keep_alive();
}

/// Report an error that no script can catch any more, as Bun reports one that is
/// thrown in a timer: to `process.on("uncaughtException")`, else to the host's
/// callback or stderr. From that callback it goes to stderr: for an error in the
/// handling of an error, Bun ends the process.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_report_error(vm: *mut c_void, error: usize) {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    if IN_ERROR_CALLBACK.get() {
        vm.run_error_handler(JSValue::from_encoded(error), None);
        return;
    }
    vm.uncaught_exception(
        vm.global(),
        JSValue::from_encoded(error),
        ErrorOrigin::UncaughtException,
    );
}

/// Whether the program is over, whatever is left to do: it could not start, or an
/// error that nothing handled ended it.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_is_exiting(vm: *mut c_void) -> bool {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    vm.exit_handler.requested.get() || vm.unhandled_error_counter.get() > 0
}

/// End the process as `bun run` does once its program is done: run the loop until
/// it is idle, emit `beforeExit` and `exit`, and exit with the program's code.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_finish_process(vm: *mut c_void) -> ! {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    if !vm.exit_handler.requested.get() {
        while vm.is_event_loop_alive() {
            vm.tick();
            vm.auto_tick_active();
        }
        vm.on_before_exit();
    }
    let _ = vm.global().handle_rejected_promises();
    if vm.unhandled_error_counter.get() > 0 {
        vm.exit_handler.exit_code.set(1);
        vm.exit_handler.requested.set(true);
    }
    vm.on_exit();
    output::flush();
    vm.global_exit()
}

/// -1: not a promise. 0: pending. 1: fulfilled. 2: rejected.
#[unsafe(no_mangle)]
pub(crate) extern "C" fn bun_embed_promise_status(promise: usize) -> c_int {
    match JSValue::from_encoded(promise)
        .as_any_promise()
        .map(|promise| promise.status())
    {
        None => -1,
        Some(PromiseStatus::Pending) => 0,
        Some(PromiseStatus::Fulfilled) => 1,
        Some(PromiseStatus::Rejected) => 2,
    }
}

/// What a settled promise holds. `undefined` for any other value.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_promise_result(vm: *mut c_void, promise: usize) -> usize {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    match JSValue::from_encoded(promise).as_any_promise() {
        Some(promise) if promise.status() != PromiseStatus::Pending => {
            promise.result(vm.jsc_vm()).encoded()
        }
        _ => JSValue::UNDEFINED.encoded(),
    }
}

/// The host deals with the rejection of this promise, now or later.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_promise_set_handled(vm: *mut c_void, promise: usize) {
    // SAFETY: the caller's contract.
    let vm = unsafe { vm_ref(vm) };
    if let Some(promise) = JSValue::from_encoded(promise).as_any_promise() {
        promise.set_handled(vm.jsc_vm());
    }
}

/// Forget a module, so that the next import of `specifier` loads it again.
///
/// # Safety
/// `specifier` is valid for the call.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_delete_module_registry_entry(
    vm: *mut c_void,
    specifier: BunEmbedBytes,
) {
    // SAFETY: the caller's contract.
    let (global, specifier) = unsafe { (vm_ref(vm).global(), specifier.as_slice()) };
    let name = EncodedSlice::from_bytes(specifier);
    if let Err(error) = global.delete_module_registry_entry(&name) {
        let _ = global.take_exception(error);
    }
}

/// Collect garbage now and give the freed memory back to the system. Returns the
/// size of the heap afterwards.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_vm_garbage_collect(vm: *mut c_void) -> usize {
    // SAFETY: the caller's contract.
    unsafe { vm_ref(vm) }.garbage_collect_from_js(true)
}

/// Why the last call on this thread failed, as UTF-8 without a NUL. Valid until
/// the next failure on this thread.
///
/// # Safety
/// `out_len` is valid for writes.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_last_error(out_len: *mut usize) -> *const u8 {
    LAST_ERROR.with(|cell| {
        let message = cell.borrow();
        // SAFETY: the caller's contract.
        unsafe { out_len.write(message.len()) };
        message.as_ptr()
    })
}

type ImportMetaCallback = unsafe extern "C" fn(global: *mut c_void, key: JSValue, meta: JSValue);

/// Set or clear what is called with every new `import.meta`, on the thread of
/// the VM that made it. It must return without a pending exception. There is one
/// callback for all VMs of the process.
///
/// JavaScriptCore keeps the object that `moduleLoaderCreateImportMetaProperties`
/// returns and offers no way to get it afterwards, so this is the only point at
/// which a host can add to a module's `import.meta`.
///
/// # Safety
/// No VM of the process is running.
#[unsafe(no_mangle)]
pub(crate) unsafe extern "C" fn bun_embed_set_import_meta_callback(
    callback: Option<ImportMetaCallback>,
) {
    unsafe extern "C" {
        /// Defined by the `[rbun patch]` in `ZigGlobalObject.cpp`.
        static mut bun_embed_import_meta_callback: Option<ImportMetaCallback>;
    }
    // SAFETY: the caller's contract.
    unsafe { bun_embed_import_meta_callback = callback };
}
