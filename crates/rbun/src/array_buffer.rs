//! `ArrayBuffer`s and typed arrays.

use core::ffi::c_void;
use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;
use core::sync::atomic::{AtomicU8, Ordering};

use crate::ctx::Ctx;
use crate::error::{AsSliceError, Error, Exception, Result};
use crate::ffi::{self, BufferKind, typed_array};
use crate::heap::{Kind, Trace, Tracer};
use crate::runtime::JsLifetime;
use crate::value::{FromJs, IntoJs, Object, Value};

mod sealed {
    pub trait Sealed: Copy + Send + 'static {
        const ARRAY_TYPE: u32;
        const KIND: crate::ffi::BufferKind;
    }
}

/// The numbers that a typed array can hold.
pub trait TypedArrayItem: sealed::Sealed {
    /// The name of the class of arrays of these.
    const CLASS_NAME: &'static str;
}

macro_rules! typed_array_item {
    ($($t:ty => $name:literal, $ty:ident, $kind:ident;)*) => {$(
        impl sealed::Sealed for $t {
            const ARRAY_TYPE: u32 = typed_array::$ty;
            const KIND: BufferKind = BufferKind::$kind;
        }
        impl TypedArrayItem for $t {
            const CLASS_NAME: &'static str = $name;
        }
    )*};
}
typed_array_item! {
    i8 => "Int8Array", INT8, Int8;
    u8 => "Uint8Array", UINT8, Uint8;
    i16 => "Int16Array", INT16, Int16;
    u16 => "Uint16Array", UINT16, Uint16;
    i32 => "Int32Array", INT32, Int32;
    u32 => "Uint32Array", UINT32, Uint32;
    i64 => "BigInt64Array", BIG_INT64, BigInt64;
    u64 => "BigUint64Array", BIG_UINT64, BigUint64;
    f32 => "Float32Array", FLOAT32, Float32;
    f64 => "Float64Array", FLOAT64, Float64;
}

/// Where the bytes of a buffer or view are until script runs again.
fn buffer_bytes(value: &Value<'_>) -> ffi::BufferBytes {
    let mut bytes =
        ffi::BufferBytes { data: core::ptr::null_mut(), byte_length: 0, kind: BufferKind::None, detached: false, shared: false };
    // SAFETY: a live value and a valid out pointer.
    unsafe { ffi::bun_embed_buffer_bytes(value.raw(), &mut bytes) };
    bytes
}

fn copy_items<T: TypedArrayItem>(value: &Value<'_>) -> Result<Vec<T>> {
    let bytes = buffer_bytes(value);
    if bytes.detached {
        return Err(AsSliceError::Detached.into());
    }
    let length = bytes.byte_length / size_of::<T>();
    if length * size_of::<T>() != bytes.byte_length {
        return Err(AsSliceError::InvalidAlignment.into());
    }
    let mut items = Vec::<T>::with_capacity(length);
    if length == 0 {
        return Ok(items);
    }
    let (from, to) = (bytes.data.cast::<u8>(), items.as_mut_ptr().cast::<u8>());
    // SAFETY: `from` has that many bytes until script runs, which cannot be before the
    // end of this block, and `to` has room for them. Any bits are a valid `T`. Other
    // threads may write to a shared buffer, so each read of one is atomic.
    unsafe {
        if bytes.shared {
            for index in 0..bytes.byte_length {
                to.add(index).write(AtomicU8::from_ptr(from.add(index)).load(Ordering::Relaxed));
            }
        } else {
            to.copy_from_nonoverlapping(from, bytes.byte_length);
        }
        items.set_len(length);
    }
    Ok(items)
}

/// `None` if the buffer is detached.
///
/// # Safety
/// See [`ArrayBuffer::as_bytes`].
unsafe fn borrow_bytes<'a>(value: &'a Value<'_>) -> Option<&'a [u8]> {
    let bytes = buffer_bytes(value);
    if bytes.detached {
        return None;
    }
    if bytes.byte_length == 0 {
        return Some(&[]);
    }
    // SAFETY: from the caller, and `value` keeps the buffer alive.
    Some(unsafe { core::slice::from_raw_parts(bytes.data.cast(), bytes.byte_length) })
}

fn slice_of<T: TypedArrayItem>(bytes: Option<&[u8]>) -> Result<&[T]> {
    let bytes = bytes.ok_or(AsSliceError::Detached)?;
    if bytes.is_empty() {
        return Ok(&[]);
    }
    // SAFETY: any bits are a valid `T`.
    let (before, items, after) = unsafe { bytes.align_to::<T>() };
    if before.is_empty() && after.is_empty() { Ok(items) } else { Err(AsSliceError::InvalidAlignment.into()) }
}

// ─── ArrayBuffer ─────────────────────────────────────────────────────────

/// `MAX_ARRAY_BUFFER_SIZE` of JavaScriptCore.
const MAX_BYTE_LENGTH: u64 = 1 << 32;

/// An `ArrayBuffer`.
#[repr(transparent)]
#[derive(Clone)]
pub struct ArrayBuffer<'js>(pub(crate) Object<'js>);

impl<'js> ArrayBuffer<'js> {
    /// An `ArrayBuffer` that takes over the memory of `items`, if that is a `Vec`.
    /// Slices and arrays are copied.
    pub fn new<T: TypedArrayItem>(ctx: Ctx<'js>, items: impl Into<Vec<T>>) -> Result<Self> {
        unsafe extern "C" fn free<T>(_bytes: *mut c_void, items: *mut c_void) {
            // SAFETY: the box from below, which the buffer owned.
            drop(unsafe { Box::from_raw(items.cast::<Vec<T>>()) });
        }
        let mut items: Box<Vec<T>> = Box::new(items.into());
        let (bytes, byte_length) = (items.as_mut_ptr(), size_of_val(items.as_slice()));
        // JavaScriptCore stops the process if it gets more.
        if byte_length as u64 > MAX_BYTE_LENGTH {
            return Err(Exception::throw_range(&ctx, "the ArrayBuffer would be longer than 4 GiB"));
        }
        // SAFETY: a live context. The buffer owns the memory from here on, also if
        // the call fails, and may free it on any thread: `T` is a number.
        ctx.check_value(|exception| unsafe {
            ffi::JSObjectMakeArrayBufferWithBytesNoCopy(
                ctx.global(),
                bytes.cast(),
                byte_length,
                Some(free::<T>),
                Box::into_raw(items).cast(),
                exception,
            )
        })
        .map(|value| ArrayBuffer(Object(value)))
    }

    /// An `ArrayBuffer` with a copy of `items`.
    pub fn new_copy<T: TypedArrayItem>(ctx: Ctx<'js>, items: impl AsRef<[T]>) -> Result<Self> {
        ArrayBuffer::new(ctx, items.as_ref())
    }

    pub fn from_object(object: Object<'js>) -> Option<Self> {
        object.is_array_buffer().then(|| ArrayBuffer(object))
    }

    /// The number of bytes. Zero for a buffer that is detached.
    pub fn len(&self) -> usize {
        buffer_bytes(self).byte_length
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// A copy of the contents, as numbers. For the bytes that is `to_vec::<u8>()`.
    ///
    /// Fails if the buffer is detached, or is not a whole number of items long. If
    /// other threads write to a shared buffer in the meantime, this gives some mix of
    /// old and new bytes.
    pub fn to_vec<T: TypedArrayItem>(&self) -> Result<Vec<T>> {
        copy_items(self)
    }

    /// The bytes without a copy, or `None` if the buffer is detached.
    ///
    /// # Safety
    /// While the slice is in use:
    /// - no script runs, which could write to the buffer, resize it, detach it, or
    ///   grow the WebAssembly memory it belongs to. Most calls into the runtime can
    ///   run script, such as `Object::get`, and so can any `await`;
    /// - no other thread writes to it. One can if it is a `SharedArrayBuffer`, or
    ///   shared WebAssembly memory;
    /// - nothing asks a typed array for its buffer, as [`TypedArray::arraybuffer`]
    ///   does. The items of a small one may move when it first gets one.
    pub unsafe fn as_bytes(&self) -> Option<&[u8]> {
        // SAFETY: from the caller.
        unsafe { borrow_bytes(self) }
    }

    /// The bytes as numbers, without a copy.
    ///
    /// # Safety
    /// That of [`as_bytes`](Self::as_bytes).
    pub unsafe fn as_slice<T: TypedArrayItem>(&self) -> Result<&[T]> {
        // SAFETY: from the caller.
        slice_of(unsafe { self.as_bytes() })
    }

    pub fn as_object(&self) -> &Object<'js> {
        &self.0
    }
    pub fn into_object(self) -> Object<'js> {
        self.0
    }
    pub fn as_value(&self) -> &Value<'js> {
        self.0.as_value()
    }
    pub fn into_value(self) -> Value<'js> {
        self.0.into_value()
    }
}

impl<'js> Deref for ArrayBuffer<'js> {
    type Target = Object<'js>;
    fn deref(&self) -> &Object<'js> {
        &self.0
    }
}
impl<'js> IntoJs<'js> for ArrayBuffer<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.into_value())
    }
}
impl<'js> FromJs<'js> for ArrayBuffer<'js> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if buffer_bytes(&value).kind != BufferKind::ArrayBuffer {
            return Err(Error::new_from_js(value.type_name(), "ArrayBuffer"));
        }
        Ok(ArrayBuffer(Object(value)))
    }
}
impl fmt::Debug for ArrayBuffer<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ArrayBuffer({} bytes)", self.len())
    }
}

// ─── TypedArray ──────────────────────────────────────────────────────────

/// A typed array, such as a `Uint8Array` for `TypedArray<u8>`. Node's `Buffer` is
/// one of those too.
#[repr(transparent)]
pub struct TypedArray<'js, T>(pub(crate) Object<'js>, PhantomData<T>);

impl<'js, T: TypedArrayItem> TypedArray<'js, T> {
    /// A typed array that takes over the memory of `items`, if that is a `Vec`.
    /// Slices and arrays are copied.
    pub fn new(ctx: Ctx<'js>, items: impl Into<Vec<T>>) -> Result<Self> {
        Self::from_arraybuffer(ArrayBuffer::new(ctx, items)?)
    }

    /// A typed array over a whole buffer, whose length has to be a multiple of the
    /// size of an item.
    pub fn from_arraybuffer(buffer: ArrayBuffer<'js>) -> Result<Self> {
        let ctx = *buffer.ctx();
        if !buffer.len().is_multiple_of(size_of::<T>()) {
            return Err(AsSliceError::InvalidAlignment.into());
        }
        // SAFETY: a live context and buffer.
        ctx.check_value(|exception| unsafe {
            ffi::JSObjectMakeTypedArrayWithArrayBuffer(ctx.global(), T::ARRAY_TYPE, buffer.raw(), exception)
        })
        .map(|value| TypedArray(Object(value), PhantomData))
    }

    pub fn from_object(object: Object<'js>) -> Option<Self> {
        object.is_typed_array::<T>().then(|| TypedArray(object, PhantomData))
    }

    /// The number of items. Zero for an array whose buffer is detached.
    pub fn len(&self) -> usize {
        buffer_bytes(self).byte_length / size_of::<T>()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `array.buffer`. The array may be a view of only a part of it.
    pub fn arraybuffer(&self) -> Result<ArrayBuffer<'js>> {
        let ctx = *self.ctx();
        // The array of a dead instance is some other object by now.
        if !self.is_typed_array::<T>() {
            return Err(Error::new_from_js(self.type_name(), T::CLASS_NAME));
        }
        // SAFETY: a live context and typed array.
        ctx.check_value(|exception| unsafe { ffi::JSObjectGetTypedArrayBuffer(ctx.global(), self.raw(), exception) })
            .map(|value| ArrayBuffer(Object(value)))
    }

    /// A copy of the items. Fails if the buffer is detached. See
    /// [`ArrayBuffer::to_vec`].
    pub fn to_vec(&self) -> Result<Vec<T>> {
        copy_items(self)
    }

    /// The bytes of the array without a copy, or `None` if its buffer is detached.
    ///
    /// # Safety
    /// That of [`ArrayBuffer::as_bytes`].
    pub unsafe fn as_bytes(&self) -> Option<&[u8]> {
        // SAFETY: from the caller.
        unsafe { borrow_bytes(self) }
    }

    /// The items without a copy.
    ///
    /// # Safety
    /// That of [`ArrayBuffer::as_bytes`].
    pub unsafe fn as_slice(&self) -> Result<&[T]> {
        // SAFETY: from the caller.
        slice_of(unsafe { self.as_bytes() })
    }
}

impl<'js, T> TypedArray<'js, T> {
    pub fn as_object(&self) -> &Object<'js> {
        &self.0
    }
    pub fn into_object(self) -> Object<'js> {
        self.0
    }
    pub fn as_value(&self) -> &Value<'js> {
        self.0.as_value()
    }
    pub fn into_value(self) -> Value<'js> {
        self.0.into_value()
    }
}

impl<T> Clone for TypedArray<'_, T> {
    fn clone(&self) -> Self {
        TypedArray(self.0.clone(), PhantomData)
    }
}
impl<'js, T> Deref for TypedArray<'js, T> {
    type Target = Object<'js>;
    fn deref(&self) -> &Object<'js> {
        &self.0
    }
}
impl<'js, T> IntoJs<'js> for TypedArray<'js, T> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.into_value())
    }
}
impl<'js, T: TypedArrayItem> FromJs<'js> for TypedArray<'js, T> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if buffer_bytes(&value).kind != T::KIND {
            return Err(Error::new_from_js(value.type_name(), T::CLASS_NAME));
        }
        Ok(TypedArray(Object(value), PhantomData))
    }
}
impl<T: TypedArrayItem> fmt::Debug for TypedArray<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}({})", T::CLASS_NAME, self.len())
    }
}
// SAFETY: a handle is its own root, and nothing else uses its slot.
unsafe impl<'js, T> Trace<'js> for TypedArray<'js, T> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.visit(self.as_value(), Kind::Object);
    }
}
// SAFETY: replaces the lifetime.
unsafe impl<'js, T: 'static> JsLifetime<'js> for TypedArray<'js, T> {
    type Changed<'to> = TypedArray<'to, T>;
}

impl<'js> Object<'js> {
    pub fn is_typed_array<T: TypedArrayItem>(&self) -> bool {
        buffer_bytes(self).kind == T::KIND
    }
    pub fn as_typed_array<T: TypedArrayItem>(&self) -> Option<&TypedArray<'js, T>> {
        // SAFETY: `TypedArray` is a transparent wrapper around an `Object`.
        self.is_typed_array::<T>().then(|| unsafe { &*core::ptr::from_ref(self).cast::<TypedArray<'js, T>>() })
    }
    pub fn is_array_buffer(&self) -> bool {
        buffer_bytes(self).kind == BufferKind::ArrayBuffer
    }
    pub fn as_array_buffer(&self) -> Option<&ArrayBuffer<'js>> {
        // SAFETY: `ArrayBuffer` is a transparent wrapper around an `Object`.
        self.is_array_buffer().then(|| unsafe { &*core::ptr::from_ref(self).cast::<ArrayBuffer<'js>>() })
    }
}
