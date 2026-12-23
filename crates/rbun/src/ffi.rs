//! Raw bindings to `libbun_embed.dylib`: rbun's own C ABI, and the few parts of
//! JavaScriptCore's public C API (`<JavaScriptCore/JavaScript.h>`) that it does
//! not replace.
//!
//! The `bun_embed_*` functions are defined next to Bun, in
//! `packages/dev/improve/rbun/configs/patching/codemods/bun/files/`:
//! `src/runtime/embed.rs` has the process, the VM and the event loop, and
//! `src/jsc/bindings/RbunEmbed.cpp` has JavaScript values. Their contracts are
//! documented there.
//!
//! Nothing here is stable: it changes with every [`ABI_VERSION`].

#![allow(non_snake_case)]

use core::cell::Cell;
use core::ffi::{c_int, c_uint, c_void};

/// The version of the `bun_embed_*` ABI these declarations describe. A runtime
/// refuses to start with a library that reports another.
pub const ABI_VERSION: u32 = 4;

/// The bits of a JavaScript value (`EncodedJSValue`, also the C API's
/// `JSValueRef`). Never zero for a value, so zero stands for "none".
pub type RawValue = usize;

/// The VM's global object, which is also the C API's `JSContextRef`.
pub type RawGlobal = *mut c_void;

/// What the library keeps for the calls that are made most. Only its first field is
/// the host's to use.
#[repr(C)]
pub struct Host {
    /// Whether a microtask checkpoint is due after a call into script that did not
    /// throw.
    pub needs_checkpoint: Cell<bool>,
    _opaque: [u8; 0],
}

/// Bytes lent for one call.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BunEmbedBytes {
    pub ptr: *const u8,
    pub len: usize,
}

impl BunEmbedBytes {
    pub fn new(bytes: &[u8]) -> Self {
        BunEmbedBytes { ptr: bytes.as_ptr(), len: bytes.len() }
    }
}

#[repr(C)]
pub struct BunEmbedVmOptions {
    pub cwd: BunEmbedBytes,
    /// Empty for a VM that is not made to run one program.
    pub main: BunEmbedBytes,
    pub arguments: *const BunEmbedBytes,
    pub argument_count: usize,
    pub test_mode: bool,
    pub smol: bool,
}

/// Counters produced by Bun's native `bun:test` runner.
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct BunEmbedTestResult {
    pub pass: u32,
    pub fail: u32,
    pub skip: u32,
    pub todo: u32,
    pub expectations: u32,
    pub files: u32,
    pub unhandled_errors: u32,
}

/// One call into a host function. Valid until it returns.
#[repr(C)]
pub struct CallInfo {
    pub callee: RawValue,
    /// `undefined` in a construct call.
    pub this_value: RawValue,
    /// `undefined` in an ordinary call.
    pub new_target: RawValue,
    pub arguments: *const RawValue,
    pub argument_count: usize,
}

/// The characters of a string: Latin-1 or UTF-16.
#[repr(C)]
pub struct StringCharacters {
    pub characters: *const c_void,
    pub length: usize,
    pub is_8bit: bool,
}

/// What kind of binary data a value is.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferKind {
    None,
    ArrayBuffer,
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
    DataView,
}

#[repr(C)]
pub struct BufferBytes {
    pub data: *mut c_void,
    pub byte_length: usize,
    pub kind: BufferKind,
    pub detached: bool,
    pub shared: bool,
}

/// Bits of [`bun_embed_classify`].
pub mod kind {
    pub const STRING: u32 = 1 << 0;
    pub const SYMBOL: u32 = 1 << 1;
    pub const BIG_INT: u32 = 1 << 2;
    pub const OBJECT: u32 = 1 << 3;
    pub const CALLABLE: u32 = 1 << 4;
    pub const CONSTRUCTOR: u32 = 1 << 5;
    pub const ARRAY: u32 = 1 << 6;
    pub const ERROR: u32 = 1 << 7;
    pub const PROMISE: u32 = 1 << 8;
    pub const DATE: u32 = 1 << 9;
}

/// Bits of a property's `flags`.
pub mod property {
    pub const WRITABLE: u32 = 1 << 0;
    pub const ENUMERABLE: u32 = 1 << 1;
    pub const CONFIGURABLE: u32 = 1 << 2;
}

/// `kJSRelationConditionEqual`, from `JSValueCompareInt64`.
pub const RELATION_EQUAL: u32 = 1;

/// `JSTypedArrayType`, for `JSObjectMakeTypedArrayWithArrayBuffer`.
pub mod typed_array {
    pub const INT8: u32 = 0;
    pub const INT16: u32 = 1;
    pub const INT32: u32 = 2;
    pub const UINT8: u32 = 3;
    pub const UINT16: u32 = 5;
    pub const UINT32: u32 = 6;
    pub const FLOAT32: u32 = 7;
    pub const FLOAT64: u32 = 8;
    pub const BIG_INT64: u32 = 11;
    pub const BIG_UINT64: u32 = 12;
}

pub type CallFn = unsafe extern "C" fn(data: *mut c_void, call: *const CallInfo, exception: *mut RawValue) -> RawValue;
/// Runs while the collector sweeps, so it may only queue `data`.
pub type DropFn = unsafe extern "C" fn(data: *mut c_void);
/// Runs with the VM stopped, possibly on a collector thread. `phase` is 0 for
/// roots and 1 for what live instances hold.
pub type VisitFn = unsafe extern "C" fn(data: *mut c_void, visitor: *mut c_void, phase: c_int);
pub type ImportMetaFn = unsafe extern "C" fn(global: RawGlobal, key: RawValue, meta: RawValue);
pub type ErrorFn = unsafe extern "C" fn(data: *mut c_void, error: RawValue);
pub type BytesDeallocator = unsafe extern "C" fn(bytes: *mut c_void, context: *mut c_void);

unsafe extern "C" {
    // ─── Process and VM ───
    pub fn bun_embed_abi_version() -> u32;
    pub fn bun_embed_run_internal_process_mode();
    pub fn bun_embed_init(exec_arguments: *const BunEmbedBytes, exec_argument_count: usize, install_crash_handler: bool);
    pub fn bun_embed_vm_create(options: *const BunEmbedVmOptions) -> *mut c_void;
    pub fn bun_embed_vm_global_object(vm: *mut c_void) -> RawGlobal;
    pub fn bun_embed_host_create(global: RawGlobal) -> *mut Host;
    pub fn bun_embed_vm_run_eval(vm: *mut c_void, source: BunEmbedBytes) -> c_int;
    pub fn bun_embed_vm_finish_process(vm: *mut c_void) -> !;
    pub fn bun_embed_vm_delete_module_registry_entry(vm: *mut c_void, specifier: BunEmbedBytes);
    pub fn bun_embed_vm_garbage_collect(vm: *mut c_void) -> usize;
    pub fn bun_embed_vm_report_error(vm: *mut c_void, error: RawValue);
    pub fn bun_embed_gc_report_memory(global: RawGlobal, bytes: usize);
    pub fn bun_embed_vm_is_exiting(vm: *mut c_void) -> bool;
    pub fn bun_embed_context_id(global: RawGlobal) -> u32;
    pub fn bun_embed_post(context_id: u32, callback: unsafe extern "C" fn(data: *mut c_void), data: *mut c_void);
    pub fn bun_embed_vm_set_error_callback(vm: *mut c_void, callback: Option<ErrorFn>, data: *mut c_void);
    pub fn bun_embed_set_import_meta_callback(callback: Option<ImportMetaFn>);
    pub fn bun_embed_last_error(out_len: *mut usize) -> *const u8;
    pub fn bun_embed_test_run_file(vm: *mut c_void, path: BunEmbedBytes, result: *mut BunEmbedTestResult) -> c_int;

    // ─── Event loop ───
    pub fn bun_embed_vm_tick(vm: *mut c_void);
    pub fn bun_embed_vm_wait(vm: *mut c_void, longest_wait_ms: i64);
    pub fn bun_embed_vm_drain_microtasks(vm: *mut c_void);
    pub fn bun_embed_vm_is_event_loop_alive(vm: *mut c_void) -> bool;
    pub fn bun_embed_vm_has_work_left(vm: *mut c_void) -> bool;
    /// Any thread may call this one.
    pub fn bun_embed_vm_wakeup(vm: *mut c_void);
    pub fn bun_embed_vm_ref_keep_alive(vm: *mut c_void);
    pub fn bun_embed_vm_unref_keep_alive(vm: *mut c_void);

    // ─── Functions and scripts ───
    pub fn bun_embed_function_create(
        global: RawGlobal,
        name: *const u8,
        name_length: usize,
        length: c_uint,
        constructible: bool,
        data: *mut c_void,
        call: CallFn,
        drop: DropFn,
    ) -> RawValue;
    pub fn bun_embed_call(
        host: *const Host,
        function: RawValue,
        this_value: RawValue,
        arguments: *const RawValue,
        argument_count: usize,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn bun_embed_construct(
        host: *const Host,
        constructor: RawValue,
        arguments: *const RawValue,
        argument_count: usize,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn bun_embed_evaluate(
        host: *const Host,
        source: *const u8,
        source_length: usize,
        url: *const u8,
        url_length: usize,
        exception: *mut RawValue,
    ) -> RawValue;

    // ─── Modules ───
    pub fn bun_embed_module_set_hooks(
        host: *const Host,
        on_resolve: RawValue,
        on_load: RawValue,
        namespace: *const u8,
        namespace_length: usize,
    );
    pub fn bun_embed_module_import(
        host: *const Host,
        key: *const u8,
        key_length: usize,
        contents: *const u8,
        length: usize,
        loader: u8,
        namespace: *mut RawValue,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn bun_embed_module_namespace(host: *const Host, key: *const u8, key_length: usize) -> RawValue;

    // ─── Instances ───
    pub fn bun_embed_instance_structure(global: RawGlobal, prototype: RawValue) -> RawValue;
    pub fn bun_embed_instance_create(global: RawGlobal, structure: RawValue, data: *mut c_void, drop: DropFn) -> RawValue;
    pub fn bun_embed_instance_data(value: RawValue) -> *mut c_void;

    // ─── Garbage collection ───
    pub fn bun_embed_gc_set_visitor(global: RawGlobal, data: *mut c_void, visit: VisitFn);
    pub fn bun_embed_gc_append(visitor: *mut c_void, values: *const RawValue, count: usize);
    pub fn bun_embed_gc_is_marked(cell: RawValue) -> bool;

    // ─── Strings and symbols ───
    pub fn bun_embed_string_create(global: RawGlobal, characters: *const u8, length: usize, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_atom_create(global: RawGlobal, characters: *const u8, length: usize) -> RawValue;
    pub fn bun_embed_string_characters(
        global: RawGlobal,
        string: RawValue,
        out: *mut StringCharacters,
        exception: *mut RawValue,
    ) -> bool;
    pub fn bun_embed_to_string(global: RawGlobal, value: RawValue, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_symbol_create(global: RawGlobal, description: *const u8, length: usize) -> RawValue;
    pub fn bun_embed_symbol_well_known(global: RawGlobal, name: *const u8, length: usize) -> RawValue;
    pub fn bun_embed_symbol_description(global: RawGlobal, symbol: RawValue) -> RawValue;

    // ─── Properties ───
    pub fn bun_embed_get(host: *const Host, object: RawValue, key: RawValue, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_set(host: *const Host, object: RawValue, key: RawValue, value: RawValue, exception: *mut RawValue);
    pub fn bun_embed_define_value(
        global: RawGlobal,
        object: RawValue,
        key: RawValue,
        value: RawValue,
        flags: c_uint,
        exception: *mut RawValue,
    );
    pub fn bun_embed_define_accessor(
        global: RawGlobal,
        object: RawValue,
        key: RawValue,
        getter: RawValue,
        setter: RawValue,
        flags: c_uint,
        exception: *mut RawValue,
    );
    pub fn bun_embed_own_keys(
        global: RawGlobal,
        object: RawValue,
        strings: bool,
        symbols: bool,
        enumerable_only: bool,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn bun_embed_get_prototype(global: RawGlobal, object: RawValue, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_set_prototype(global: RawGlobal, object: RawValue, prototype: RawValue, exception: *mut RawValue);

    // ─── Kinds, errors, JSON, buffers ───
    pub fn bun_embed_classify(global: RawGlobal, value: RawValue) -> u32;
    pub fn bun_embed_error_create(global: RawGlobal, kind: c_int, message: *const u8, length: usize) -> RawValue;
    pub fn bun_embed_json_parse(global: RawGlobal, text: *const u8, length: usize, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_json_stringify(global: RawGlobal, value: RawValue, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_json_stringify_function(global: RawGlobal, exception: *mut RawValue) -> RawValue;
    pub fn bun_embed_buffer_bytes(value: RawValue, out: *mut BufferBytes);

    // ─── Promises ───
    pub fn bun_embed_promise_create(global: RawGlobal) -> RawValue;
    pub fn bun_embed_promise_settle(global: RawGlobal, promise: RawValue, value: RawValue, rejected: bool);
    pub fn bun_embed_promise_on_settled(global: RawGlobal, promise: RawValue, callback: RawValue);
    pub fn bun_embed_promise_status(promise: RawValue) -> c_int;
    pub fn bun_embed_promise_result(vm: *mut c_void, promise: RawValue) -> RawValue;
    pub fn bun_embed_promise_set_handled(vm: *mut c_void, promise: RawValue);

    // ─── JavaScriptCore's C API ───
    pub fn JSContextGetGlobalObject(ctx: RawGlobal) -> RawValue;
    pub fn JSObjectMake(ctx: RawGlobal, class: *mut c_void, data: *mut c_void) -> RawValue;
    pub fn JSObjectMakeArray(ctx: RawGlobal, count: usize, values: *const RawValue, exception: *mut RawValue) -> RawValue;
    pub fn JSObjectMakeDate(ctx: RawGlobal, count: usize, arguments: *const RawValue, exception: *mut RawValue) -> RawValue;
    pub fn JSObjectMakeDeferredPromise(
        ctx: RawGlobal,
        resolve: *mut RawValue,
        reject: *mut RawValue,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn JSObjectHasPropertyForKey(ctx: RawGlobal, object: RawValue, key: RawValue, exception: *mut RawValue) -> bool;
    pub fn JSObjectDeletePropertyForKey(ctx: RawGlobal, object: RawValue, key: RawValue, exception: *mut RawValue) -> bool;

    pub fn JSValueIsStrictEqual(ctx: RawGlobal, a: RawValue, b: RawValue) -> bool;
    pub fn JSValueIsInstanceOfConstructor(
        ctx: RawGlobal,
        value: RawValue,
        constructor: RawValue,
        exception: *mut RawValue,
    ) -> bool;
    pub fn JSValueToBoolean(ctx: RawGlobal, value: RawValue) -> bool;
    pub fn JSValueToNumber(ctx: RawGlobal, value: RawValue, exception: *mut RawValue) -> f64;
    pub fn JSValueToInt32(ctx: RawGlobal, value: RawValue, exception: *mut RawValue) -> i32;
    pub fn JSValueToInt64(ctx: RawGlobal, value: RawValue, exception: *mut RawValue) -> i64;
    pub fn JSValueToUInt64(ctx: RawGlobal, value: RawValue, exception: *mut RawValue) -> u64;
    pub fn JSValueCompareInt64(ctx: RawGlobal, value: RawValue, integer: i64, exception: *mut RawValue) -> u32;
    pub fn JSValueCompareUInt64(ctx: RawGlobal, value: RawValue, integer: u64, exception: *mut RawValue) -> u32;
    pub fn JSBigIntCreateWithInt64(ctx: RawGlobal, integer: i64, exception: *mut RawValue) -> RawValue;
    pub fn JSBigIntCreateWithUInt64(ctx: RawGlobal, integer: u64, exception: *mut RawValue) -> RawValue;

    pub fn JSObjectMakeArrayBufferWithBytesNoCopy(
        ctx: RawGlobal,
        bytes: *mut c_void,
        byte_length: usize,
        deallocator: Option<BytesDeallocator>,
        deallocator_context: *mut c_void,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn JSObjectMakeTypedArrayWithArrayBuffer(
        ctx: RawGlobal,
        array_type: c_uint,
        buffer: RawValue,
        exception: *mut RawValue,
    ) -> RawValue;
    pub fn JSObjectGetTypedArrayBuffer(ctx: RawGlobal, object: RawValue, exception: *mut RawValue) -> RawValue;
}
