//! What the garbage collector knows about the values and data that Rust holds.
//!
//! JavaScriptCore finds values on the machine stack by itself, but not in boxed
//! futures, struct fields or `Vec`s. So every cell that a [`Value`](crate::Value)
//! refers to sits in a [`Slot`] of a table that the collector reads as its roots.
//! Taking and returning a slot is a push and a pop on a free list, where the C
//! API's `JSValueProtect` takes a lock and updates a hash table.
//!
//! **Class instances.** A value stored in the Rust side of an instance must live
//! as long as that instance does, and no longer: as a root it would keep a cycle
//! through the instance alive forever. [`Trace`] tells which values an instance
//! owns. The collector leaves those out of the roots, and marks them only once it
//! has reached the instance itself.
//!
//! **Host data.** Closures and instances are owned by a JavaScript cell. The
//! collector may find such a cell dead on any thread and at any allocation, so it
//! only queues the data. The runtime's thread frees it later, at a point where
//! running a destructor is safe.

use core::any::TypeId;
use core::cell::{Cell, RefCell, UnsafeCell};
use core::ffi::{c_int, c_void};
use core::marker::PhantomData;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};

use crate::ffi::{self, RawGlobal, RawValue};
use crate::value::Value;

/// JavaScriptCore's encoding of a value in 64 bits (`JSCJSValue.h`): numbers,
/// booleans, `undefined` and `null` are in the bits themselves, and everything
/// else is a pointer to a cell.
pub(crate) mod encoding {
    use super::RawValue;

    pub const NUMBER_TAG: RawValue = 0xfffe_0000_0000_0000;
    pub const NOT_CELL_MASK: RawValue = 0xfffe_0000_0000_0002;
    const DOUBLE_ENCODE_OFFSET: RawValue = 1 << 49;
    pub const UNDEFINED: RawValue = 0xa;
    pub const NULL: RawValue = 0x2;
    pub const TRUE: RawValue = 0x7;
    pub const FALSE: RawValue = 0x6;

    #[inline]
    pub fn is_cell(bits: RawValue) -> bool {
        bits & NOT_CELL_MASK == 0
    }
    #[inline]
    pub fn is_int32(bits: RawValue) -> bool {
        bits & NUMBER_TAG == NUMBER_TAG
    }
    #[inline]
    pub fn is_number(bits: RawValue) -> bool {
        bits & NUMBER_TAG != 0
    }
    #[inline]
    pub fn number(bits: RawValue) -> f64 {
        if is_int32(bits) { f64::from(bits as u32 as i32) } else { f64::from_bits(bits.wrapping_sub(DOUBLE_ENCODE_OFFSET) as u64) }
    }
    #[inline]
    pub const fn encode_int32(n: i32) -> RawValue {
        NUMBER_TAG | n as u32 as RawValue
    }
    #[inline]
    pub fn encode_number(n: f64) -> RawValue {
        let int = n as i32;
        // The comparison of bits keeps -0 a double.
        if f64::from(int).to_bits() == n.to_bits() {
            return encode_int32(int);
        }
        // Other bit patterns of NaN would decode as something else.
        let n = if n.is_nan() { f64::NAN } else { n };
        (n.to_bits() as RawValue).wrapping_add(DOUBLE_ENCODE_OFFSET)
    }
}

// ─── Slots ───────────────────────────────────────────────────────────────

const SLOTS_PER_BLOCK: usize = 512;

/// In the bits of a slot: not a cell for the collector to mark. Free slots have
/// it, and for a moment also those that an instance owns.
const HIDDEN: RawValue = 0x2;
/// The end of the free list.
const NO_SLOT: RawValue = HIDDEN;

/// The bits of a cell while a handle uses it. Otherwise the address of the next
/// free slot, with [`HIDDEN`].
#[repr(transparent)]
struct Slot(Cell<RawValue>);

type SlotBlock = [Slot; SLOTS_PER_BLOCK];

/// A value in one word, kept alive by its owner: the bits of a value that is not
/// a cell, or the address of the [`Slot`] that holds the cell. An address looks
/// like a cell itself, which is how the two are told apart.
///
/// It has no destructor. Whoever owns it returns it with [`Heap::release`].
#[derive(Debug)]
#[repr(transparent)]
pub(crate) struct Handle(RawValue);

impl Handle {
    #[inline]
    pub(crate) const fn immediate(bits: RawValue) -> Self {
        Handle(bits)
    }

    #[inline]
    fn slot(&self) -> Option<&Slot> {
        // SAFETY: a handle that looks like a cell has the address of a slot, and
        // slots are never freed.
        encoding::is_cell(self.0).then(|| unsafe { &*(self.0 as *const Slot) })
    }

    #[inline]
    pub(crate) fn raw(&self) -> RawValue {
        match self.slot() {
            Some(slot) => slot.0.get(),
            None => self.0,
        }
    }
}

// ─── Host data ───────────────────────────────────────────────────────────

/// The collector ignores reports of no more bytes than this.
pub(crate) const SMALL_DATA: usize = 256;

/// The start of everything that Rust gives a JavaScript cell to own.
#[repr(C)]
pub(crate) struct HostData {
    /// The next in [`Heap::dead`].
    next: Cell<*mut HostData>,
    heap: *const Heap,
    /// Frees the whole allocation, which starts with this header.
    free: unsafe fn(*mut HostData),
}

impl HostData {
    /// The header of a boxed `T`, which must start with it.
    pub(crate) fn new<T>(heap: &'static Heap) -> Self {
        unsafe fn free<T>(data: *mut HostData) {
            // SAFETY: `data` is the start of a `T` that its cell owned.
            drop(unsafe { Box::from_raw(data.cast::<T>()) });
        }
        HostData { next: Cell::new(ptr::null_mut()), heap, free: free::<T> }
    }
}

/// The [`ffi::DropFn`] of host data without anything more to do.
pub(crate) unsafe extern "C" fn drop_host_data(data: *mut c_void) {
    let data = data.cast::<HostData>();
    // SAFETY: the cell that owned `data` is gone, so nothing else uses it. The
    // heap lives as long as the process.
    unsafe { (*(*data).heap).bury(data) };
}

// ─── Instances ───────────────────────────────────────────────────────────

#[repr(C)]
pub(crate) struct InstanceHeader {
    host: HostData,
    pub(crate) type_id: TypeId,
    /// The cell is gone. `object` and the values of the instance may be too.
    dead: AtomicBool,
    /// The cell that owns this. Zero for an instance that is not registered.
    object: Cell<RawValue>,
    /// Where this is in [`Heap::instances`].
    index: Cell<usize>,
    trace: unsafe fn(*const InstanceHeader, Mode<'_>),
}

/// The Rust side of a class instance. `C` is stored with its `'js` lifetime
/// erased, and `type_id` tells which class it is.
#[repr(C)]
pub(crate) struct Instance<C> {
    pub(crate) header: InstanceHeader,
    pub(crate) value: RefCell<C>,
}

impl<'js, C: Trace<'js> + 'js> Instance<C> {
    pub(crate) fn new(heap: &'static Heap, type_id: TypeId, value: C) -> Self {
        unsafe fn trace<'js, C: Trace<'js> + 'js>(header: *const InstanceHeader, mode: Mode<'_>) {
            // SAFETY: `header` is the start of an `Instance<C>`.
            let instance = unsafe { &*header.cast::<Instance<C>>() };
            // While a method has it mutably borrowed, its values stay roots.
            if let Ok(value) = instance.value.try_borrow() {
                value.trace(Tracer { mode, js: PhantomData });
            }
        }
        unsafe fn free<C>(data: *mut HostData) {
            let instance = data.cast::<Instance<C>>();
            // SAFETY: `data` is the start of an `Instance<C>` that its cell owned.
            unsafe {
                (*(*data).heap).unregister(&(*instance).header);
                drop(Box::from_raw(instance));
            }
        }
        Instance {
            header: InstanceHeader {
                host: HostData { next: Cell::new(ptr::null_mut()), heap, free: free::<C> },
                type_id,
                dead: AtomicBool::new(false),
                object: Cell::new(0),
                index: Cell::new(0),
                trace: trace::<C>,
            },
            value: RefCell::new(value),
        }
    }
}

/// The [`ffi::DropFn`] of an [`Instance`].
pub(crate) unsafe extern "C" fn drop_instance(data: *mut c_void) {
    // SAFETY: `data` is an instance whose cell is gone.
    unsafe {
        (*data.cast::<InstanceHeader>()).dead.store(true, Ordering::Relaxed);
        drop_host_data(data);
    }
}

// ─── Tracing ─────────────────────────────────────────────────────────────

/// What the values of a type look like to the garbage collector.
///
/// Every class needs it, and `#[derive(rbun::derive::Trace)]` writes it. It passes
/// the tracer on to each field that can hold JavaScript values:
///
/// ```
/// # use rbun::{Function, class::{Trace, Tracer}};
/// struct Button<'js> { label: String, on_click: Vec<Function<'js>> }
///
/// // SAFETY: a `Button` is the only owner of the functions in `on_click`.
/// unsafe impl<'js> Trace<'js> for Button<'js> {
///     fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
///         self.on_click.trace(tracer);
///     }
/// }
/// ```
///
/// A value that is left out is a root for as long as the instance lives. That is
/// safe, but an instance that is reachable from it is never freed.
///
/// # Safety
/// - `trace` passes on only values that `self` alone owns. A value in an `Rc`
///   that something else may use after the instance is gone must be left out.
/// - Two calls without a change to `self` in between pass on the same values.
/// - `trace` only reads fields. It runs in the middle of a garbage collection,
///   possibly on another thread while this one is stopped: it must not use a
///   [`Ctx`](crate::Ctx) or a thread-local, or clone or drop a value.
#[diagnostic::on_unimplemented(
    message = "`{Self}` does not implement `Trace`",
    label = "may hold JavaScript values that the garbage collector has to know of",
    note = "in a struct or enum with `#[derive(Trace)]`, put `#[qjs(skip_trace)]` on a field that holds none"
)]
pub unsafe trait Trace<'js> {
    /// `false` when no value of this type ever holds a JavaScript value. The
    /// collector then skips instances of it.
    const TRACES: bool = true;

    fn trace<'a>(&self, tracer: Tracer<'a, 'js>);
}

/// Passed through [`Trace::trace`] to the values of an instance.
#[derive(Clone, Copy)]
pub struct Tracer<'a, 'js> {
    mode: Mode<'a>,
    js: PhantomData<&'js ()>,
}

#[derive(Clone, Copy)]
enum Mode<'a> {
    /// Leave the values out of the roots…
    Hide,
    /// …and undo that.
    Show,
    /// Mark the values, for the visitor of the current collection.
    Mark(*mut c_void),
    /// The instance is dead, and perhaps its values are too. Replace them before
    /// a destructor can touch them.
    Bury(&'a Remains),
}

/// What a handle in a dead instance refers to while the instance is dropped.
pub(crate) struct Remains {
    object: Handle,
    string: Handle,
    symbol: Handle,
    big_int: Handle,
}

/// The types that a handle can promise to refer to.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Any,
    Object,
    String,
    Symbol,
    BigInt,
}

impl<'js> Tracer<'_, 'js> {
    pub(crate) fn visit(self, value: &Value<'js>, kind: Kind) {
        let Some(slot) = value.handle.slot() else { return };
        match self.mode {
            Mode::Hide => slot.0.set(slot.0.get() | HIDDEN),
            Mode::Show => slot.0.set(slot.0.get() & !HIDDEN),
            // SAFETY: `visitor` is the one of the collection in progress.
            Mode::Mark(visitor) => unsafe { ffi::bun_embed_gc_append(visitor, slot.0.as_ptr(), 1) },
            Mode::Bury(remains) => slot.0.set(match kind {
                Kind::Any => encoding::UNDEFINED,
                Kind::Object => remains.object.raw(),
                Kind::String => remains.string.raw(),
                Kind::Symbol => remains.symbol.raw(),
                Kind::BigInt => remains.big_int.raw(),
            }),
        }
    }
}

macro_rules! trace_nothing {
    ($($t:ty),* $(,)?) => {$(
        // SAFETY: it holds no values.
        unsafe impl<'js> Trace<'js> for $t {
            const TRACES: bool = false;
            fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
        }
    )*};
}
trace_nothing!(
    (), bool, char, i8, i16, i32, i64, i128, isize, u8, u16, u32, u64, u128, usize, f32, f64, std::string::String,
    std::path::PathBuf, std::time::Duration, std::time::Instant, std::time::SystemTime,
);

macro_rules! trace_with {
    ($([$($generics:tt)*] $t:ty: $this:ident, $tracer:ident => $body:expr;)*) => {$(
        // SAFETY: it owns what it contains.
        unsafe impl<'js, $($generics)*> Trace<'js> for $t {
            const TRACES: bool = T::TRACES;
            fn trace<'a>(&self, $tracer: Tracer<'a, 'js>) {
                let $this = self;
                $body
            }
        }
    )*};
}
trace_with! {
    [T: Trace<'js>] Option<T>: this, tracer => if let Some(value) = this { value.trace(tracer) };
    [T: Trace<'js> + ?Sized] Box<T>: this, tracer => (**this).trace(tracer);
    [T: Trace<'js>] [T]: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [T: Trace<'js>, const N: usize] [T; N]: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [T: Trace<'js>] Vec<T>: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [T: Trace<'js>] std::collections::VecDeque<T>: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [T: Trace<'js>] std::collections::LinkedList<T>: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [T: Trace<'js>] std::collections::BTreeSet<T>: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [T: Trace<'js>, S] std::collections::HashSet<T, S>: this, tracer => this.iter().for_each(|value| value.trace(tracer));
    [K, T: Trace<'js>] std::collections::BTreeMap<K, T>: this, tracer => this.values().for_each(|value| value.trace(tracer));
    [K, T: Trace<'js>, S] std::collections::HashMap<K, T, S>: this, tracer => this.values().for_each(|value| value.trace(tracer));
    // While it is borrowed mutably, its values stay roots.
    [T: Trace<'js>] RefCell<T>: this, tracer => if let Ok(value) = this.try_borrow() { value.trace(tracer) };
}

macro_rules! trace_tuple {
    ($($t:ident $i:tt),+) => {
        // SAFETY: it owns what it contains.
        unsafe impl<'js, $($t: Trace<'js>),+> Trace<'js> for ($($t,)+) {
            const TRACES: bool = $($t::TRACES)||+;
            fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
                $(self.$i.trace(tracer);)+
            }
        }
    };
}
trace_tuple!(A 0);
trace_tuple!(A 0, B 1);
trace_tuple!(A 0, B 1, C 2);
trace_tuple!(A 0, B 1, C 2, D 3);

macro_rules! trace_value {
    ($($t:ident => $kind:ident),* $(,)?) => {$(
        // SAFETY: a handle is its own root, and nothing else uses its slot.
        unsafe impl<'js> Trace<'js> for crate::$t<'js> {
            fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
                tracer.visit(self.as_value(), Kind::$kind);
            }
        }
    )*};
}
trace_value! {
    Value => Any, Object => Object, Function => Object, Constructor => Object, Array => Object, Promise => Object,
    Exception => Object, ArrayBuffer => Object, String => String, Symbol => Symbol, BigInt => BigInt,
}

// ─── The heap ────────────────────────────────────────────────────────────

/// One runtime's slots, instances and dead host data. Never freed, like the VM.
///
/// The runtime's thread is the only one that uses it, with two exceptions: the
/// collector reads it while that thread is stopped, and `dead` is atomic.
pub(crate) struct Heap {
    blocks: UnsafeCell<Vec<Box<SlotBlock>>>,
    free: Cell<RawValue>,
    /// The instances that hold values.
    instances: UnsafeCell<Vec<*const InstanceHeader>>,
    dead: AtomicPtr<HostData>,
    remains: Cell<Option<&'static Remains>>,
}

impl Heap {
    pub(crate) fn new() -> Self {
        Heap {
            blocks: UnsafeCell::new(Vec::new()),
            free: Cell::new(NO_SLOT),
            instances: UnsafeCell::new(Vec::new()),
            dead: AtomicPtr::new(ptr::null_mut()),
            remains: Cell::new(None),
        }
    }

    /// Have the collector of `global` read this heap.
    ///
    /// # Safety
    /// `global` belongs to a live VM of this thread, without such a heap so far.
    pub(crate) unsafe fn attach(&'static self, global: RawGlobal) {
        // SAFETY: `self` is never freed, and `visit` matches the data.
        unsafe { ffi::bun_embed_gc_set_visitor(global, ptr::from_ref(self).cast_mut().cast(), visit) };
        let mut exception = 0;
        // SAFETY: a live VM on its thread. Nothing here runs script.
        let remains = unsafe {
            Remains {
                object: self.root(ffi::JSObjectMake(global, ptr::null_mut(), ptr::null_mut())),
                string: self.root(ffi::bun_embed_atom_create(global, ptr::null(), 0)),
                symbol: self.root(ffi::bun_embed_symbol_create(global, ptr::null(), 0)),
                big_int: self.root(ffi::JSBigIntCreateWithInt64(global, 0, &mut exception)),
            }
        };
        self.remains.set(Some(Box::leak(Box::new(remains))));
    }

    /// Keep `raw` alive until the handle is released.
    #[inline]
    pub(crate) fn root(&self, raw: RawValue) -> Handle {
        if !encoding::is_cell(raw) {
            return Handle(raw);
        }
        if raw == 0 {
            // What a call gives back when the VM is stopping.
            return Handle(encoding::UNDEFINED);
        }
        if self.free.get() == NO_SLOT {
            self.grow();
        }
        let address = self.free.get() & !HIDDEN;
        // SAFETY: the free list holds addresses of slots, which are never freed.
        let slot = unsafe { &*(address as *const Slot) };
        self.free.set(slot.0.replace(raw));
        Handle(address)
    }

    #[inline]
    pub(crate) fn release(&self, handle: &Handle) {
        if let Some(slot) = handle.slot() {
            slot.0.set(self.free.replace(handle.0 | HIDDEN));
        }
    }

    #[cold]
    fn grow(&self) {
        let block: Box<SlotBlock> = Box::new([const { Slot(Cell::new(NO_SLOT)) }; SLOTS_PER_BLOCK]);
        // Backwards, so that the slots are used in the order of their addresses.
        for slot in block.iter().rev() {
            slot.0.set(self.free.replace(ptr::from_ref(slot) as RawValue | HIDDEN));
        }
        // SAFETY: only this thread changes the list, and the collector cannot
        // read it in the meantime: that takes a call into JavaScriptCore.
        unsafe { (*self.blocks.get()).push(block) };
    }

    /// Have the collector trace the values of `instance`, which `object` owns.
    ///
    /// # Safety
    /// `instance` lives until [`drop_instance`] has run for it.
    pub(crate) unsafe fn register(&self, instance: *const InstanceHeader, object: RawValue) {
        // SAFETY: as in `grow`, and the caller's contract.
        unsafe {
            let instances = &mut *self.instances.get();
            (*instance).object.set(object);
            (*instance).index.set(instances.len());
            instances.push(instance);
        }
    }

    /// Queue host data for [`free_dead`](Self::free_dead). Any thread.
    ///
    /// # Safety
    /// `data` is live host data that nothing else uses, and in no queue.
    unsafe fn bury(&self, data: *mut HostData) {
        let mut head = self.dead.load(Ordering::Relaxed);
        loop {
            // SAFETY: from the caller.
            unsafe { (*data).next.set(head) };
            match self.dead.compare_exchange_weak(head, data, Ordering::Release, Ordering::Relaxed) {
                Ok(_) => return,
                Err(current) => head = current,
            }
        }
    }

    /// Free the host data of the cells that the collector found dead. Runs
    /// destructors, so only where script could run as well.
    #[inline]
    pub(crate) fn free_dead(&self) {
        if !self.dead.load(Ordering::Relaxed).is_null() {
            self.free_dead_slow();
        }
    }

    #[cold]
    fn free_dead_slow(&self) {
        /// What is left to free. It goes back if a destructor panics.
        struct Rest<'a>(&'a Heap, *mut HostData);
        impl Drop for Rest<'_> {
            fn drop(&mut self) {
                while !self.1.is_null() {
                    let data = self.1;
                    // SAFETY: as below.
                    self.1 = unsafe { (*data).next.get() };
                    // SAFETY: as below, and it is in no queue now.
                    unsafe { self.0.bury(data) };
                }
            }
        }
        // A destructor can get here again, and then takes what is new.
        let mut rest = Rest(self, self.dead.swap(ptr::null_mut(), Ordering::Acquire));
        while !rest.1.is_null() {
            let data = rest.1;
            // SAFETY: the queue holds live host data that nothing else uses.
            unsafe {
                rest.1 = (*data).next.get();
                ((*data).free)(data);
            }
        }
    }

    fn unregister(&self, instance: &InstanceHeader) {
        if instance.object.get() == 0 {
            return;
        }
        // SAFETY: as in `grow`. The entry that moves is an instance too.
        unsafe {
            let instances = &mut *self.instances.get();
            let index = instance.index.get();
            instances.swap_remove(index);
            if let Some(moved) = instances.get(index) {
                (**moved).index.set(index);
            }
        }
        if let Some(remains) = self.remains.get() {
            // SAFETY: `trace` belongs to this instance.
            unsafe { (instance.trace)(instance, Mode::Bury(remains)) };
        }
    }

    /// How many handles are in use, for tests.
    #[doc(hidden)]
    pub(crate) fn handle_count(&self) -> usize {
        // SAFETY: as in `grow`.
        let blocks = unsafe { &*self.blocks.get() };
        blocks.iter().flat_map(|block| block.iter()).filter(|slot| encoding::is_cell(slot.0.get())).count()
    }
}

/// The [`ffi::VisitFn`] of a [`Heap`].
unsafe extern "C" fn visit(data: *mut c_void, visitor: *mut c_void, phase: c_int) {
    // SAFETY: `data` is the heap that was attached. Its thread is stopped inside
    // JavaScriptCore, so nothing changes it now.
    unsafe {
        let heap = &*data.cast::<Heap>();
        let instances = &*heap.instances.get();
        if phase == 0 {
            // Also for the dead ones: their values may be gone already.
            instances.iter().for_each(|&instance| ((*instance).trace)(instance, Mode::Hide));
            for block in &*heap.blocks.get() {
                ffi::bun_embed_gc_append(visitor, block.as_ptr().cast::<RawValue>(), SLOTS_PER_BLOCK);
            }
            instances.iter().for_each(|&instance| ((*instance).trace)(instance, Mode::Show));
        } else {
            for &instance in instances {
                if !(*instance).dead.load(Ordering::Relaxed) && ffi::bun_embed_gc_is_marked((*instance).object.get()) {
                    ((*instance).trace)(instance, Mode::Mark(visitor));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::encoding::*;

    #[test]
    fn numbers_survive_the_encoding() {
        for n in [0.0, -0.0, 1.0, -1.0, 0.5, f64::MAX, f64::MIN, f64::INFINITY, f64::NEG_INFINITY, 2147483647.0, -2147483648.0, 2147483648.0] {
            let bits = encode_number(n);
            assert!(is_number(bits) && !is_cell(bits));
            assert_eq!(number(bits).to_bits(), n.to_bits(), "{n}");
        }
        assert!(number(encode_number(f64::from_bits(0xffff_ffff_ffff_ffff))).is_nan());
        assert!(is_int32(encode_number(-2147483648.0)) && !is_int32(encode_number(-0.0)));
        for bits in [UNDEFINED, NULL, TRUE, FALSE] {
            assert!(!is_cell(bits) && !is_number(bits));
        }
    }
}
