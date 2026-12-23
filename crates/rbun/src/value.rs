//! JavaScript values: [`Value`], and a type for each kind of value that has
//! something of its own to offer.
//!
//! A value stays alive for as long as Rust holds it, wherever that is: in a boxed
//! future, a `Vec` or a thread-local. See `heap.rs` for how, and
//! [`Trace`](crate::class::Trace) for values that a class instance holds.

use core::fmt;
use core::marker::PhantomData;
use core::mem::ManuallyDrop;
use core::ops::Deref;

use smallvec::SmallVec;

use crate::async_rt::PromiseFuture;
use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::ffi::{self, RawValue, kind};
use crate::heap::{Handle, encoding};

pub use crate::error::Exception;
pub use crate::object::{Accessor, AsProperty, Filter, Object, ObjectIter, ObjectKeysIter, Property};

/// The type of a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Type {
    Undefined,
    Null,
    Bool,
    Int,
    Float,
    String,
    Symbol,
    BigInt,
    Array,
    Constructor,
    Function,
    Promise,
    Exception,
    Object,
}

impl Type {
    pub const fn as_str(self) -> &'static str {
        match self {
            Type::Undefined => "undefined",
            Type::Null => "null",
            Type::Bool => "bool",
            Type::Int => "int",
            Type::Float => "float",
            Type::String => "string",
            Type::Symbol => "symbol",
            Type::BigInt => "big_int",
            Type::Array => "array",
            Type::Constructor => "constructor",
            Type::Function => "function",
            Type::Promise => "promise",
            Type::Exception => "exception",
            Type::Object => "object",
        }
    }

    /// Whether a value of this type is also one of type `other`: an array is an
    /// object, and an int is a float.
    pub const fn interpretable_as(self, other: Type) -> bool {
        match other {
            Type::Object => self.is_object(),
            Type::Function => matches!(self, Type::Function | Type::Constructor),
            Type::Float => matches!(self, Type::Float | Type::Int),
            _ => self as u8 == other as u8,
        }
    }

    pub const fn is_object(self) -> bool {
        matches!(
            self,
            Type::Array | Type::Constructor | Type::Function | Type::Promise | Type::Exception | Type::Object
        )
    }
}

impl fmt::Display for Type {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

// ─── Value ───────────────────────────────────────────────────────────────

/// Any JavaScript value.
pub struct Value<'js> {
    pub(crate) ctx: Ctx<'js>,
    pub(crate) handle: Handle,
}

impl<'js> Value<'js> {
    /// Hold a value from the [`ffi`] functions. Zero, which stands for
    /// no value there, becomes `undefined`.
    ///
    /// # Safety
    /// `raw` is a live value of the runtime of `ctx`, or zero.
    #[inline]
    pub unsafe fn from_raw(ctx: Ctx<'js>, raw: RawValue) -> Self {
        Value { ctx, handle: ctx.inner.heap.root(raw) }
    }

    /// The bits of the value. They stay valid for as long as something keeps the
    /// value alive, such as `self`.
    #[inline]
    pub fn raw(&self) -> RawValue {
        self.handle.raw()
    }

    /// Keep the value alive without a `Value`. The handle has to be released.
    #[inline]
    pub(crate) fn into_handle(self) -> Handle {
        let this = ManuallyDrop::new(self);
        // SAFETY: `this` is not dropped, so the handle moves out of it.
        unsafe { core::ptr::read(&this.handle) }
    }

    #[inline]
    const fn immediate(ctx: Ctx<'js>, bits: RawValue) -> Self {
        Value { ctx, handle: Handle::immediate(bits) }
    }

    #[inline]
    pub fn new_undefined(ctx: Ctx<'js>) -> Self {
        Value::immediate(ctx, encoding::UNDEFINED)
    }

    #[inline]
    pub fn new_null(ctx: Ctx<'js>) -> Self {
        Value::immediate(ctx, encoding::NULL)
    }

    #[inline]
    pub fn new_bool(ctx: Ctx<'js>, value: bool) -> Self {
        Value::immediate(ctx, if value { encoding::TRUE } else { encoding::FALSE })
    }

    #[inline]
    pub fn new_int(ctx: Ctx<'js>, value: i32) -> Self {
        Value::immediate(ctx, encoding::encode_int32(value))
    }

    #[inline]
    pub fn new_number(ctx: Ctx<'js>, value: f64) -> Self {
        Value::immediate(ctx, encoding::encode_number(value))
    }

    pub fn new_big_int(ctx: Ctx<'js>, value: i64) -> Result<Self> {
        BigInt::from_i64(ctx, value).map(BigInt::into_value)
    }

    #[inline]
    pub fn ctx(&self) -> &Ctx<'js> {
        &self.ctx
    }

    // ─── Kinds ───

    /// The bits of [`ffi::kind`] for a cell, and none for any other value.
    #[inline]
    fn kind(&self) -> u32 {
        let raw = self.raw();
        if !encoding::is_cell(raw) {
            return 0;
        }
        // SAFETY: a live context and value.
        unsafe { ffi::bun_embed_classify(self.ctx.global(), raw) }
    }

    pub fn type_of(&self) -> Type {
        let raw = self.raw();
        if encoding::is_int32(raw) {
            return Type::Int;
        }
        if encoding::is_number(raw) {
            return Type::Float;
        }
        match raw {
            encoding::UNDEFINED => return Type::Undefined,
            encoding::NULL => return Type::Null,
            encoding::TRUE | encoding::FALSE => return Type::Bool,
            _ => {}
        }
        let kind = self.kind();
        // The more specific ones first.
        const TYPES: &[(u32, Type)] = &[
            (kind::STRING, Type::String),
            (kind::SYMBOL, Type::Symbol),
            (kind::BIG_INT, Type::BigInt),
            (kind::CONSTRUCTOR, Type::Constructor),
            (kind::CALLABLE, Type::Function),
            (kind::ARRAY, Type::Array),
            (kind::PROMISE, Type::Promise),
            (kind::ERROR, Type::Exception),
        ];
        TYPES.iter().find(|(bit, _)| kind & bit != 0).map_or(Type::Object, |&(_, ty)| ty)
    }

    pub fn type_name(&self) -> &'static str {
        self.type_of().as_str()
    }

    #[inline]
    pub fn is_undefined(&self) -> bool {
        self.raw() == encoding::UNDEFINED
    }
    #[inline]
    pub fn is_null(&self) -> bool {
        self.raw() == encoding::NULL
    }
    #[inline]
    pub fn is_undefined_or_null(&self) -> bool {
        matches!(self.raw(), encoding::UNDEFINED | encoding::NULL)
    }
    #[inline]
    pub fn is_bool(&self) -> bool {
        self.as_bool().is_some()
    }
    #[inline]
    pub fn is_number(&self) -> bool {
        encoding::is_number(self.raw())
    }
    /// Whether this is a number that JavaScriptCore stores as a 32-bit integer.
    /// [`as_int`](Self::as_int) also takes others with the value of one.
    #[inline]
    pub fn is_int(&self) -> bool {
        encoding::is_int32(self.raw())
    }
    #[inline]
    pub fn is_float(&self) -> bool {
        self.is_number() && !self.is_int()
    }
    pub fn is_date(&self) -> bool {
        self.kind() & kind::DATE != 0
    }

    #[inline]
    pub fn as_bool(&self) -> Option<bool> {
        match self.raw() {
            encoding::TRUE => Some(true),
            encoding::FALSE => Some(false),
            _ => None,
        }
    }

    #[inline]
    pub fn as_number(&self) -> Option<f64> {
        let raw = self.raw();
        encoding::is_number(raw).then(|| encoding::number(raw))
    }

    /// A number that is a 32-bit integer.
    #[inline]
    pub fn as_int(&self) -> Option<i32> {
        let number = self.as_number()?;
        let int = number as i32;
        (f64::from(int) == number).then_some(int)
    }

    // ─── Conversions ───

    /// `String(value)` for a message or a log. A value whose conversion throws
    /// becomes the name of its type in brackets.
    pub fn to_string_lossy(&self) -> std::string::String {
        let text = self.ctx.quietly(|| match self.as_symbol() {
            Some(symbol) => symbol.to_text(),
            None => self.coerce_to_string()?.to_string(),
        });
        text.unwrap_or_else(|| format!("[{}]", self.type_name()))
    }

    /// `` `${value}` ``. Throws for a symbol, and what the `toString` of an object
    /// throws.
    pub(crate) fn coerce_to_string(&self) -> Result<String<'js>> {
        if let Some(string) = self.as_string() {
            return Ok(string.clone());
        }
        let ctx = self.ctx;
        // SAFETY: a live context and value.
        ctx.check_value(|exception| unsafe { ffi::bun_embed_to_string(ctx.global(), self.raw(), exception) }).map(String)
    }

    /// `JSON.stringify(value)`; `None` for a value that JSON cannot represent.
    pub fn to_json(&self) -> Result<Option<std::string::String>> {
        self.ctx.json_stringify(self)?.map(|json| json.to_string()).transpose()
    }

    /// Convert to a Rust type.
    pub fn get<T: FromJs<'js>>(&self) -> Result<T> {
        T::from_js(&self.ctx, self.clone())
    }

    /// `value instanceof class`.
    pub fn is_instance_of(&self, class: impl AsRef<Value<'js>>) -> Result<bool> {
        let class = class.as_ref();
        if !class.is_object() {
            return Err(Error::new_from_js(class.type_name(), "class"));
        }
        // SAFETY: a live context, value and object.
        self.ctx.check(|exception| unsafe {
            ffi::JSValueIsInstanceOfConstructor(self.ctx.global(), self.raw(), class.raw(), exception)
        })
    }

    // For the macros below, where a type may wrap a `Value` or another type.
    fn wrap(value: Value<'js>) -> Self {
        value
    }
    pub(crate) fn into_value(self) -> Value<'js> {
        self
    }
    pub(crate) fn as_value(&self) -> &Value<'js> {
        self
    }
}

impl Clone for Value<'_> {
    #[inline]
    fn clone(&self) -> Self {
        Value { ctx: self.ctx, handle: self.ctx.inner.heap.root(self.raw()) }
    }
}

impl Drop for Value<'_> {
    #[inline]
    fn drop(&mut self) {
        self.ctx.inner.heap.release(&self.handle);
    }
}

impl<'js> AsRef<Value<'js>> for Value<'js> {
    fn as_ref(&self) -> &Value<'js> {
        self
    }
}

/// `===`.
impl PartialEq for Value<'_> {
    fn eq(&self, other: &Self) -> bool {
        // SAFETY: a live context and values.
        unsafe { ffi::JSValueIsStrictEqual(self.ctx.global(), self.raw(), other.raw()) }
    }
}

impl fmt::Debug for Value<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.type_of() {
            Type::String => write!(f, "{:?}", self.to_string_lossy()),
            Type::BigInt => write!(f, "{}n", self.to_string_lossy()),
            Type::Object | Type::Array => match self.ctx.quietly(|| self.to_json()) {
                Some(Some(json)) if json.len() <= 512 => f.write_str(&json),
                _ => write!(f, "[{}]", self.to_string_lossy()),
            },
            Type::Function | Type::Constructor | Type::Exception | Type::Promise => {
                write!(f, "[{}]", self.to_string_lossy())
            }
            _ => f.write_str(&self.to_string_lossy()),
        }
    }
}

/// The raw values of `values`, which keep them alive.
pub(crate) fn raw_values(values: &[Value<'_>]) -> SmallVec<[RawValue; 8]> {
    values.iter().map(Value::raw).collect()
}

// ─── The types of values ─────────────────────────────────────────────────

macro_rules! value_types {
    ($($(#[$doc:meta])* $t:ident($inner:ident) $name:literal, $kind:expr, $is:ident $as:ident $into:ident $try_into:ident;)*) => {
        impl<'js> Value<'js> {$(
            #[inline]
            pub fn $is(&self) -> bool {
                self.kind() & $kind != 0
            }
            #[inline]
            pub fn $as(&self) -> Option<&$t<'js>> {
                // SAFETY: the types are transparent wrappers around a `Value`,
                // and it is of the right kind.
                self.$is().then(|| unsafe { &*core::ptr::from_ref(self).cast::<$t<'js>>() })
            }
            #[inline]
            pub fn $into(self) -> Option<$t<'js>> {
                self.$try_into().ok()
            }
            #[inline]
            pub fn $try_into(self) -> core::result::Result<$t<'js>, Self> {
                if self.$is() { Ok($t::wrap(self)) } else { Err(self) }
            }
        )*}
        $(
            $(#[$doc])*
            #[repr(transparent)]
            #[derive(Clone)]
            pub struct $t<'js>(pub(crate) $inner<'js>);

            impl<'js> $t<'js> {
                pub(crate) fn wrap(value: Value<'js>) -> Self {
                    $t($inner::wrap(value))
                }
                pub fn from_value(value: Value<'js>) -> Result<Self> {
                    value.$try_into().map_err(|value| Error::new_from_js(value.type_name(), $name))
                }
                pub fn as_value(&self) -> &Value<'js> {
                    self.0.as_value()
                }
                pub fn into_value(self) -> Value<'js> {
                    self.0.into_value()
                }
                pub fn as_inner(&self) -> &$inner<'js> {
                    &self.0
                }
                pub fn into_inner(self) -> $inner<'js> {
                    self.0
                }
            }

            impl<'js> Deref for $t<'js> {
                type Target = $inner<'js>;
                fn deref(&self) -> &$inner<'js> {
                    &self.0
                }
            }
            impl<'js> AsRef<Value<'js>> for $t<'js> {
                fn as_ref(&self) -> &Value<'js> {
                    self.as_value()
                }
            }
            impl PartialEq for $t<'_> {
                fn eq(&self, other: &Self) -> bool {
                    self.as_value() == other.as_value()
                }
            }
            impl<'js> From<$t<'js>> for Value<'js> {
                fn from(value: $t<'js>) -> Self {
                    value.into_value()
                }
            }
            impl<'js> IntoJs<'js> for $t<'js> {
                #[inline]
                fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
                    Ok(self.into_value())
                }
            }
            impl<'js> IntoJs<'js> for &$t<'js> {
                #[inline]
                fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
                    Ok(self.as_value().clone())
                }
            }
            impl<'js> FromJs<'js> for $t<'js> {
                #[inline]
                fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                    $t::from_value(value)
                }
            }
        )*
    };
}

macro_rules! object_types {
    ($($t:ident)*) => {$(
        impl<'js> $t<'js> {
            pub fn as_object(&self) -> &crate::Object<'js> {
                self
            }
            pub fn into_object(self) -> crate::Object<'js> {
                crate::Object(self.into_value())
            }
        }
    )*};
}

value_types! {
    /// A string.
    String(Value) "string", kind::STRING, is_string as_string into_string try_into_string;
    /// A symbol.
    Symbol(Value) "symbol", kind::SYMBOL, is_symbol as_symbol into_symbol try_into_symbol;
    /// A `BigInt`.
    BigInt(Value) "big_int", kind::BIG_INT, is_big_int as_big_int into_big_int try_into_big_int;
    /// A function. `function.rs` has how to make and call one.
    Function(Object) "function", kind::CALLABLE, is_function as_function into_function try_into_function;
    /// A function to call with `new`.
    Constructor(Function) "constructor", kind::CONSTRUCTOR, is_constructor as_constructor into_constructor try_into_constructor;
    /// An array.
    Array(Object) "array", kind::ARRAY, is_array as_array into_array try_into_array;
    /// A promise.
    Promise(Object) "promise", kind::PROMISE, is_promise as_promise into_promise try_into_promise;
}
object_types!(Function Constructor Array Promise);

impl<'js> Value<'js> {
    pub fn is_object(&self) -> bool {
        self.kind() & kind::OBJECT != 0
    }
    pub fn as_object(&self) -> Option<&Object<'js>> {
        // SAFETY: `Object` is a transparent wrapper around a `Value`.
        self.is_object().then(|| unsafe { &*core::ptr::from_ref(self).cast::<Object<'js>>() })
    }
    pub fn into_object(self) -> Option<Object<'js>> {
        self.try_into_object().ok()
    }
    pub fn try_into_object(self) -> core::result::Result<Object<'js>, Self> {
        if self.is_object() { Ok(Object(self)) } else { Err(self) }
    }

    /// Whether this is an `Error`, by its class or by its prototypes.
    pub fn is_exception(&self) -> bool {
        self.kind() & kind::ERROR != 0
    }
    pub fn as_exception(&self) -> Option<&Exception<'js>> {
        // SAFETY: `Exception` is a transparent wrapper around an `Object`.
        self.is_exception().then(|| unsafe { &*core::ptr::from_ref(self).cast::<Exception<'js>>() })
    }
    pub fn into_exception(self) -> Option<Exception<'js>> {
        self.try_into_exception().ok()
    }
    pub fn try_into_exception(self) -> core::result::Result<Exception<'js>, Self> {
        if self.is_exception() { Ok(Exception(Object(self))) } else { Err(self) }
    }
}

// ─── String ──────────────────────────────────────────────────────────────

impl<'js> String<'js> {
    pub fn from_str(ctx: Ctx<'js>, value: &str) -> Result<Self> {
        ctx.string(value).map(String)
    }

    /// Copy the string to Rust. A surrogate without its other half becomes
    /// U+FFFD, because Rust strings cannot hold one.
    #[allow(clippy::inherent_to_string)]
    pub fn to_string(&self) -> Result<std::string::String> {
        let ctx = self.ctx;
        let mut text = ffi::StringCharacters { characters: core::ptr::null(), length: 0, is_8bit: true };
        // SAFETY: a live context and string, and a valid out pointer.
        ctx.check(|exception| unsafe {
            ffi::bun_embed_string_characters(ctx.global(), self.raw(), &mut text, exception)
        })?;
        if text.characters.is_null() {
            return Ok(std::string::String::new());
        }
        // SAFETY: the characters live as long as the string, and no script runs
        // while they are copied.
        unsafe {
            if text.is_8bit {
                Ok(from_latin1(core::slice::from_raw_parts(text.characters.cast(), text.length)))
            } else {
                let characters = core::slice::from_raw_parts(text.characters.cast(), text.length);
                Ok(std::string::String::from_utf16_lossy(characters))
            }
        }
    }
}

fn from_latin1(characters: &[u8]) -> std::string::String {
    if characters.is_ascii() {
        // SAFETY: ASCII is UTF-8.
        return unsafe { std::string::String::from_utf8_unchecked(characters.to_vec()) };
    }
    // At most two bytes for each character.
    let mut text = std::string::String::with_capacity(characters.len() * 2);
    text.extend(characters.iter().map(|&character| char::from(character)));
    text
}

impl fmt::Debug for String<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

// ─── Symbol ──────────────────────────────────────────────────────────────

macro_rules! well_known_symbols {
    ($($method:ident $name:literal)*) => {$(
        #[doc = concat!("`Symbol.", $name, "`.")]
        pub fn $method(ctx: Ctx<'js>) -> Symbol<'js> {
            ctx.well_known_symbol($name)
        }
    )*};
}

impl<'js> Symbol<'js> {
    /// `Symbol(description)`.
    pub fn new(ctx: Ctx<'js>, description: &str) -> Result<Self> {
        // SAFETY: a live context. The call copies the description.
        ctx.check_value(|_| unsafe {
            ffi::bun_embed_symbol_create(ctx.global(), description.as_ptr(), description.len())
        })
        .map(Symbol)
    }

    well_known_symbols! {
        async_iterator "asyncIterator"
        has_instance "hasInstance"
        is_concat_spreadable "isConcatSpreadable"
        iterator "iterator"
        match_ "match"
        match_all "matchAll"
        replace "replace"
        search "search"
        species "species"
        split "split"
        to_primitive "toPrimitive"
        to_string_tag "toStringTag"
        unscopables "unscopables"
    }

    /// `symbol.description`, which is `undefined` if there is none.
    pub fn description(&self) -> Result<Value<'js>> {
        let ctx = self.ctx;
        // SAFETY: a live context and symbol.
        ctx.check_value(|_| unsafe { ffi::bun_embed_symbol_description(ctx.global(), self.raw()) })
    }

    /// `String(symbol)`.
    pub(crate) fn to_text(&self) -> Result<std::string::String> {
        let description = self.description()?.into_string().map(|text| text.to_string()).transpose()?;
        Ok(format!("Symbol({})", description.unwrap_or_default()))
    }
}

impl fmt::Debug for Symbol<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

// ─── BigInt ──────────────────────────────────────────────────────────────

impl<'js> BigInt<'js> {
    pub fn from_i64(ctx: Ctx<'js>, value: i64) -> Result<Self> {
        // SAFETY: a live context.
        ctx.check_value(|exception| unsafe { ffi::JSBigIntCreateWithInt64(ctx.global(), value, exception) }).map(BigInt)
    }

    pub fn from_u64(ctx: Ctx<'js>, value: u64) -> Result<Self> {
        // SAFETY: a live context.
        ctx.check_value(|exception| unsafe { ffi::JSBigIntCreateWithUInt64(ctx.global(), value, exception) }).map(BigInt)
    }

    /// The value as an `i64`. An error if it does not fit.
    pub fn to_i64(&self) -> Result<i64> {
        self.exact_i64()?.ok_or_else(|| Error::new_from_js_message("big_int", "i64", OUT_OF_RANGE))
    }

    /// The value as a `u64`. An error if it does not fit.
    pub fn to_u64(&self) -> Result<u64> {
        self.exact_u64()?.ok_or_else(|| Error::new_from_js_message("big_int", "u64", OUT_OF_RANGE))
    }

    // The C API's conversions drop the high bits, so these compare the result.
    fn exact_i64(&self) -> Result<Option<i64>> {
        let (ctx, raw) = (self.ctx, self.raw());
        // SAFETY: a live context and value, here and below.
        let n = ctx.check(|exception| unsafe { ffi::JSValueToInt64(ctx.global(), raw, exception) })?;
        let order = ctx.check(|exception| unsafe { ffi::JSValueCompareInt64(ctx.global(), raw, n, exception) })?;
        Ok((order == ffi::RELATION_EQUAL).then_some(n))
    }

    fn exact_u64(&self) -> Result<Option<u64>> {
        let (ctx, raw) = (self.ctx, self.raw());
        // SAFETY: a live context and value, here and below.
        let n = ctx.check(|exception| unsafe { ffi::JSValueToUInt64(ctx.global(), raw, exception) })?;
        let order = ctx.check(|exception| unsafe { ffi::JSValueCompareUInt64(ctx.global(), raw, n, exception) })?;
        Ok((order == ffi::RELATION_EQUAL).then_some(n))
    }

    /// The value, if it fits in 64 bits with or without a sign.
    fn to_i128(&self) -> Result<Option<i128>> {
        Ok(match self.exact_i64()? {
            Some(n) => Some(n.into()),
            None => self.exact_u64()?.map(i128::from),
        })
    }

    /// The nearest `f64`.
    pub fn to_f64(&self) -> Result<f64> {
        let digits = self.coerce_to_string()?.to_string()?;
        digits.parse().map_err(|_| Error::new_from_js("big_int", "f64"))
    }
}

const OUT_OF_RANGE: &str = "the number is out of range";

impl fmt::Debug for BigInt<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

// ─── Array ───────────────────────────────────────────────────────────────

impl<'js> Array<'js> {
    pub fn new(ctx: Ctx<'js>) -> Result<Self> {
        Array::from_values(ctx, &[])
    }

    pub(crate) fn from_values(ctx: Ctx<'js>, values: &[Value<'js>]) -> Result<Self> {
        let raw = raw_values(values);
        // SAFETY: a live context and live values, which the call copies.
        ctx.check_value(|exception| unsafe { ffi::JSObjectMakeArray(ctx.global(), raw.len(), raw.as_ptr(), exception) })
            .map(Array::wrap)
    }

    pub fn len(&self) -> usize {
        self.0.get::<_, f64>("length").unwrap_or(0.0) as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get<V: FromJs<'js>>(&self, index: usize) -> Result<V> {
        self.0.get(index)
    }

    pub fn set<V: IntoJs<'js>>(&self, index: usize, value: V) -> Result<()> {
        self.0.set(index, value)
    }

    pub fn iter<V: FromJs<'js>>(&self) -> ArrayIter<'js, V> {
        ArrayIter { len: self.len(), array: self.clone(), index: 0, item: PhantomData }
    }
}

impl fmt::Debug for Array<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_value().fmt(f)
    }
}

/// Goes through the items of an array; see [`Array::iter`]. The number of items is
/// the length at the start.
pub struct ArrayIter<'js, V> {
    array: Array<'js>,
    index: usize,
    len: usize,
    item: PhantomData<V>,
}

impl<'js, V: FromJs<'js>> Iterator for ArrayIter<'js, V> {
    type Item = Result<V>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        self.index += 1;
        Some(self.array.get(self.index - 1))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.len - self.index, Some(self.len - self.index))
    }
}

impl<'js, V: FromJs<'js>> DoubleEndedIterator for ArrayIter<'js, V> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        self.len -= 1;
        Some(self.array.get(self.len))
    }
}

impl<'js, V: FromJs<'js>> ExactSizeIterator for ArrayIter<'js, V> {}

impl<'js> IntoIterator for Array<'js> {
    type Item = Result<Value<'js>>;
    type IntoIter = ArrayIter<'js, Value<'js>>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

// ─── Promise ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromiseState {
    Pending,
    Resolved,
    Rejected,
}

impl<'js> Promise<'js> {
    /// `Promise.withResolvers()`: a promise, and the functions that resolve and
    /// reject it.
    pub fn new(ctx: &Ctx<'js>) -> Result<(Promise<'js>, Function<'js>, Function<'js>)> {
        let ctx = *ctx;
        let (mut resolve, mut reject) = (0, 0);
        // SAFETY: a live context and valid out pointers.
        let promise = ctx.check_value(|exception| unsafe {
            ffi::JSObjectMakeDeferredPromise(ctx.global(), &mut resolve, &mut reject, exception)
        })?;
        // SAFETY: the call made both functions, and `promise` was rooted without
        // another allocation in between.
        let (resolve, reject) = unsafe { (Value::from_raw(ctx, resolve), Value::from_raw(ctx, reject)) };
        Ok((Promise::wrap(promise), Function::wrap(resolve), Function::wrap(reject)))
    }

    /// A promise for the output of `future`, which the runtime's executor runs.
    pub(crate) fn from_future<R>(ctx: Ctx<'js>, future: impl Future<Output = R> + 'js) -> Result<Self>
    where
        R: IntoJs<'js> + 'js,
    {
        // SAFETY: a live context.
        let promise = ctx.check_value(|_| unsafe { ffi::bun_embed_promise_create(ctx.global()) })?;
        let settled = promise.clone();
        ctx.spawn(async move {
            let (value, rejected) = match future.await.into_js(&ctx) {
                Ok(value) => (value, false),
                Err(error) => (error.into_value(&ctx), true),
            };
            // SAFETY: a live context, promise and value.
            unsafe { ffi::bun_embed_promise_settle(ctx.global(), settled.raw(), value.raw(), rejected) };
        });
        Ok(Promise::wrap(promise))
    }

    pub fn state(&self) -> PromiseState {
        // SAFETY: a live value.
        match unsafe { ffi::bun_embed_promise_status(self.raw()) } {
            1 => PromiseState::Resolved,
            2 => PromiseState::Rejected,
            _ => PromiseState::Pending,
        }
    }

    /// The outcome, or `None` while the promise is pending. If it was rejected,
    /// this is `Error::Exception`, with the reason as the pending exception.
    pub fn result<V: FromJs<'js>>(&self) -> Option<Result<V>> {
        let state = self.state();
        if state == PromiseState::Pending {
            return None;
        }
        // SAFETY: a live promise of the runtime's VM.
        let value = unsafe { Value::from_raw(self.ctx, ffi::bun_embed_promise_result(self.ctx.inner.vm, self.raw())) };
        Some(if state == PromiseState::Resolved {
            V::from_js(&self.ctx, value)
        } else {
            self.set_handled();
            Err(self.ctx.throw(value))
        })
    }

    /// Rust deals with a rejection, so it is not an unhandled one.
    pub(crate) fn set_handled(&self) {
        // SAFETY: a live promise of the runtime's VM.
        unsafe { ffi::bun_embed_promise_set_handled(self.ctx.inner.vm, self.raw()) }
    }

    /// Call `f` once the promise is settled, or soon if it already is.
    pub(crate) fn on_settled(&self, f: impl FnOnce() + 'js) -> Result<()> {
        let callback = Function::new(self.ctx, crate::function::OnceFn::new(f))?;
        // SAFETY: a live context, promise and function.
        unsafe { ffi::bun_embed_promise_on_settled(self.ctx.global(), self.raw(), callback.raw()) };
        Ok(())
    }

    /// The promise's `then` function.
    pub fn then(&self) -> Result<Function<'js>> {
        self.0.get("then")
    }

    /// Run the event loop until the promise is settled, and return the outcome.
    /// This blocks the thread.
    ///
    /// Fails with [`Error::WouldBlock`] if the promise cannot settle: nothing is
    /// left in the event loop, or this is called inside a function that script
    /// called, where the event loop cannot run.
    pub fn finish<V: FromJs<'js>>(&self) -> Result<V> {
        self.set_handled();
        self.run_until_settled();
        self.result().unwrap_or(Err(Error::WouldBlock))
    }

    pub(crate) fn run_until_settled(&self) {
        self.ctx.run_until(|| self.state() != PromiseState::Pending, || self.ctx.has_work_left());
    }

    /// Await the promise in Rust, in the future given to
    /// [`AsyncContext::async_with`](crate::AsyncContext::async_with) or
    /// [`Ctx::spawn`].
    ///
    /// A rejection is the pending exception, of which there is one. When several
    /// promises are awaited together, take each with
    /// [`catch`](crate::CatchResultExt::catch) as its own future completes, or a
    /// later rejection replaces it.
    pub fn into_future<V: FromJs<'js>>(self) -> PromiseFuture<'js, V> {
        self.set_handled();
        PromiseFuture::new(self)
    }
}

impl fmt::Debug for Promise<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[promise {:?}]", self.state())
    }
}

// ─── Conversions ─────────────────────────────────────────────────────────

/// A type that converts to a JavaScript value.
pub trait IntoJs<'js> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>>;
}

/// A type that a JavaScript value converts to. There is no coercion: a string is
/// not a number. For that there is [`Coerced`](crate::Coerced).
pub trait FromJs<'js>: Sized {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self>;
}

impl<'js> IntoJs<'js> for Value<'js> {
    #[inline]
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self)
    }
}
impl<'js> IntoJs<'js> for &Value<'js> {
    #[inline]
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.clone())
    }
}
impl<'js> IntoJs<'js> for () {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Value::new_undefined(*ctx))
    }
}
impl<'js> IntoJs<'js> for bool {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Value::new_bool(*ctx, self))
    }
}

macro_rules! into_js_number {
    ($($t:ty)*) => {$(
        impl<'js> IntoJs<'js> for $t {
            #[inline]
            fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                Ok(Value::new_number(*ctx, self.into()))
            }
        }
    )*};
}
into_js_number!(f64 f32 u32);

macro_rules! into_js_small_int {
    ($($t:ty)*) => {$(
        impl<'js> IntoJs<'js> for $t {
            #[inline]
            fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                Ok(Value::new_int(*ctx, self.into()))
            }
        }
    )*};
}
into_js_small_int!(i8 i16 i32 u8 u16);

macro_rules! into_js_big_int {
    ($($t:ty => $wide:ty, $from:ident;)*) => {$(
        /// A number if that is exact and safe (`Number.isSafeInteger`), and
        /// otherwise a `BigInt`.
        impl<'js> IntoJs<'js> for $t {
            fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                if let Ok(int) = i32::try_from(self) {
                    return Ok(Value::new_int(*ctx, int));
                }
                const MAX_SAFE: i128 = (1 << 53) - 1;
                if (self as i128).abs() <= MAX_SAFE {
                    Ok(Value::new_number(*ctx, self as f64))
                } else {
                    BigInt::$from(*ctx, self as $wide).map(BigInt::into_value)
                }
            }
        }
    )*};
}
into_js_big_int! {
    i64 => i64, from_i64;
    isize => i64, from_i64;
    u64 => u64, from_u64;
    usize => u64, from_u64;
}

impl<'js> IntoJs<'js> for &str {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        ctx.string(self)
    }
}
impl<'js> IntoJs<'js> for std::string::String {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        ctx.string(&self)
    }
}
impl<'js> IntoJs<'js> for &std::string::String {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        ctx.string(self)
    }
}
impl<'js> IntoJs<'js> for std::borrow::Cow<'_, str> {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        ctx.string(&self)
    }
}
impl<'js> IntoJs<'js> for &core::ffi::CStr {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        ctx.string(&self.to_string_lossy())
    }
}
impl<'js> IntoJs<'js> for std::ffi::CString {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.as_c_str().into_js(ctx)
    }
}
impl<'js> IntoJs<'js> for char {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        ctx.string(self.encode_utf8(&mut [0; 4]))
    }
}
impl<'js, T: IntoJs<'js>> IntoJs<'js> for Result<T> {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.and_then(|value| value.into_js(ctx))
    }
}
impl<'js, T: IntoJs<'js>> IntoJs<'js> for Option<T> {
    #[inline]
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.map_or_else(|| Ok(Value::new_undefined(*ctx)), |value| value.into_js(ctx))
    }
}

impl<'js> FromJs<'js> for Value<'js> {
    #[inline]
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Ok(value)
    }
}
impl<'js> FromJs<'js> for () {
    #[inline]
    fn from_js(_ctx: &Ctx<'js>, _value: Value<'js>) -> Result<Self> {
        Ok(())
    }
}
impl<'js> FromJs<'js> for bool {
    #[inline]
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        value.as_bool().ok_or_else(|| Error::new_from_js(value.type_name(), "bool"))
    }
}
impl<'js> FromJs<'js> for f64 {
    #[inline]
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if let Some(number) = value.as_number() {
            return Ok(number);
        }
        value.as_big_int().ok_or_else(|| Error::new_from_js(value.type_name(), "f64"))?.to_f64()
    }
}
impl<'js> FromJs<'js> for f32 {
    #[inline]
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        f64::from_js(ctx, value).map(|number| number as f32)
    }
}

/// A number or `BigInt` as an integer, without rounding or wrapping.
#[inline]
fn integer_from_js<T: TryFrom<i32> + TryFrom<i128>>(value: &Value<'_>, to: &'static str) -> Result<T> {
    let raw = value.raw();
    if encoding::is_int32(raw)
        && let Ok(integer) = T::try_from(raw as u32 as i32)
    {
        return Ok(integer);
    }
    any_integer_from_js(value, to)
}

#[inline(never)]
fn any_integer_from_js<T: TryFrom<i128>>(value: &Value<'_>, to: &'static str) -> Result<T> {
    let message = if let Some(number) = value.as_number() {
        // Saturates, which the comparison notices.
        let integer = number as i128;
        if integer as f64 != number {
            "the number is not an integer"
        } else if let Ok(integer) = T::try_from(integer) {
            return Ok(integer);
        } else {
            OUT_OF_RANGE
        }
    } else if let Some(big_int) = value.as_big_int() {
        match big_int.to_i128()?.map(T::try_from) {
            Some(Ok(integer)) => return Ok(integer),
            _ => OUT_OF_RANGE,
        }
    } else {
        return Err(Error::new_from_js(value.type_name(), to));
    };
    Err(Error::new_from_js_message(value.type_name(), to, message))
}

macro_rules! from_js_int {
    ($($t:ty)*) => {$(
        impl<'js> FromJs<'js> for $t {
            #[inline]
            fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                integer_from_js(&value, stringify!($t))
            }
        }
    )*};
}
from_js_int!(i8 i16 i32 i64 isize u8 u16 u32 u64 usize);

impl<'js> FromJs<'js> for std::string::String {
    #[inline]
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        String::from_value(value)?.to_string()
    }
}
impl<'js> FromJs<'js> for char {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let string = std::string::String::from_js(ctx, value)?;
        let mut chars = string.chars();
        match (chars.next(), chars.next()) {
            (Some(char), None) => Ok(char),
            _ => Err(Error::new_from_js_message("string", "char", "the string is not a single character")),
        }
    }
}
/// The outcome of the conversion, so that a function can deal with a failure.
impl<'js, T: FromJs<'js>> FromJs<'js> for Result<T> {
    #[inline]
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Ok(T::from_js(ctx, value))
    }
}
/// `None` for `undefined` and `null`.
impl<'js, T: FromJs<'js>> FromJs<'js> for Option<T> {
    #[inline]
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if value.is_undefined_or_null() { Ok(None) } else { T::from_js(ctx, value).map(Some) }
    }
}
