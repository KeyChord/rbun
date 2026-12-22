//! Conversions of collections, tuples, dates and smart pointers, and conversions
//! with coercion ([`Coerced`]).

use core::ops::Deref;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, LinkedList, VecDeque};
use std::hash::{BuildHasher, Hash};
use std::rc::Rc;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

use crate::atom::{FromAtom, IntoAtom};
use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::ffi;
use crate::value::{Array, FromJs, IntoJs, Object, Value};

/// `undefined`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Undefined;

impl<'js> IntoJs<'js> for Undefined {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Value::new_undefined(*ctx))
    }
}
impl<'js> FromJs<'js> for Undefined {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if value.is_undefined() { Ok(Undefined) } else { Err(Error::new_from_js(value.type_name(), "undefined")) }
    }
}

/// `null`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Null;

impl<'js> IntoJs<'js> for Null {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Value::new_null(*ctx))
    }
}
impl<'js> FromJs<'js> for Null {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if value.is_null() { Ok(Null) } else { Err(Error::new_from_js(value.type_name(), "null")) }
    }
}

// ─── Coercion ────────────────────────────────────────────────────────────

/// Converts any value the way JavaScript does: `String(value)`, `Number(value)` or
/// `Boolean(value)`. That can run script, and what the script throws is an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Coerced<T>(pub T);

impl<T> Deref for Coerced<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}
impl<T> AsRef<T> for Coerced<T> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}
impl<T> From<T> for Coerced<T> {
    fn from(value: T) -> Self {
        Coerced(value)
    }
}
impl<'js, T: IntoJs<'js>> IntoJs<'js> for Coerced<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.0.into_js(ctx)
    }
}
impl<'js> FromJs<'js> for Coerced<crate::String<'js>> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        value.coerce_to_string().map(Coerced)
    }
}
impl<'js> FromJs<'js> for Coerced<std::string::String> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        value.coerce_to_string()?.to_string().map(Coerced)
    }
}
impl<'js> FromJs<'js> for Coerced<bool> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        // SAFETY: a live context and value.
        Ok(Coerced(unsafe { ffi::JSValueToBoolean(ctx.global(), value.raw()) }))
    }
}
macro_rules! coerce_number {
    ($($t:ty => $convert:ident,)*) => {$(
        impl<'js> FromJs<'js> for Coerced<$t> {
            fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                // SAFETY: a live context and value.
                ctx.check(|exception| unsafe { ffi::$convert(ctx.global(), value.raw(), exception) }).map(Coerced)
            }
        }
    )*};
}
coerce_number! {
    f64 => JSValueToNumber,
    i32 => JSValueToInt32,
    i64 => JSValueToInt64,
    u64 => JSValueToUInt64,
}

// ─── Dates ───────────────────────────────────────────────────────────────

/// A `Date`, which has a precision of one millisecond.
impl<'js> IntoJs<'js> for SystemTime {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        let millis = match self.duration_since(SystemTime::UNIX_EPOCH) {
            Ok(after) => after.as_millis() as f64,
            Err(before) => -(before.duration().as_millis() as f64),
        };
        let millis = Value::new_number(*ctx, millis).raw();
        // SAFETY: a live context and one argument.
        ctx.check_value(|exception| unsafe { ffi::JSObjectMakeDate(ctx.global(), 1, &millis, exception) })
    }
}

impl<'js> FromJs<'js> for SystemTime {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if !value.is_date() {
            return Err(Error::new_from_js(value.type_name(), "SystemTime"));
        }
        let Coerced(millis) = Coerced::<f64>::from_js(ctx, value)?;
        if millis.is_nan() {
            return Err(Error::new_from_js_message("Date", "SystemTime", "the date is invalid"));
        }
        let distance = Duration::from_millis(millis.abs() as u64);
        let time = if millis >= 0.0 {
            SystemTime::UNIX_EPOCH.checked_add(distance)
        } else {
            SystemTime::UNIX_EPOCH.checked_sub(distance)
        };
        time.ok_or_else(|| Error::new_from_js_message("Date", "SystemTime", "the date is out of range"))
    }
}

// ─── Smart pointers ──────────────────────────────────────────────────────

impl<'js, T: IntoJs<'js>> IntoJs<'js> for Box<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        (*self).into_js(ctx)
    }
}
impl<'js, T: IntoJs<'js> + Clone> IntoJs<'js> for Rc<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Rc::unwrap_or_clone(self).into_js(ctx)
    }
}
impl<'js, T: IntoJs<'js> + Clone> IntoJs<'js> for Arc<T> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Arc::unwrap_or_clone(self).into_js(ctx)
    }
}

macro_rules! from_js_wrapped {
    ($($t:ident)*) => {$(
        impl<'js, T: FromJs<'js>> FromJs<'js> for $t<T> {
            fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                T::from_js(ctx, value).map($t::new)
            }
        }
    )*};
}
from_js_wrapped!(Box Rc Arc Mutex RwLock);

// ─── Collections ─────────────────────────────────────────────────────────

impl<'js, T: IntoJs<'js> + Clone> IntoJs<'js> for &[T] {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.iter().cloned().collect_js(ctx)
    }
}
impl<'js, T: IntoJs<'js>, const N: usize> IntoJs<'js> for [T; N] {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.into_iter().collect_js(ctx)
    }
}

macro_rules! array_collection {
    ($([$($into:tt)*] [$($from:tt)*] $t:ty;)*) => {$(
        impl<'js, T: IntoJs<'js>, $($into)*> IntoJs<'js> for $t {
            fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                self.into_iter().collect_js(ctx)
            }
        }
        impl<'js, T: FromJs<'js> $($from)*> FromJs<'js> for $t {
            fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                Array::from_js(ctx, value)?.iter().collect()
            }
        }
    )*};
}
array_collection! {
    [] [] Vec<T>;
    [] [] VecDeque<T>;
    [] [] LinkedList<T>;
    [] [+ Ord] BTreeSet<T>;
    [S] [+ Eq + Hash, S: BuildHasher + Default] HashSet<T, S>;
}

macro_rules! object_collection {
    ($([$($into:tt)*] [$($from:tt)*] $t:ty;)*) => {$(
        impl<'js, K: IntoAtom<'js>, V: IntoJs<'js>, $($into)*> IntoJs<'js> for $t {
            fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                self.into_iter().collect_js::<Object<'js>>(ctx).map(Object::into_value)
            }
        }
        impl<'js, V: FromJs<'js>, K: FromAtom<'js> $($from)*> FromJs<'js> for $t {
            fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                Object::from_js(ctx, value)?.props().collect()
            }
        }
    )*};
}
object_collection! {
    [] [+ Ord] BTreeMap<K, V>;
    [S] [+ Eq + Hash, S: BuildHasher + Default] HashMap<K, V, S>;
}

/// A tuple is an array. From an array with fewer items, the missing ones are
/// `undefined`.
macro_rules! tuple_conversions {
    ($($t:ident $i:tt),+) => {
        impl<'js, $($t: IntoJs<'js>),+> IntoJs<'js> for ($($t,)+) {
            fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
                Array::from_values(*ctx, &[$(self.$i.into_js(ctx)?),+]).map(Array::into_value)
            }
        }
        impl<'js, $($t: FromJs<'js>),+> FromJs<'js> for ($($t,)+) {
            fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
                let array = Array::from_js(ctx, value)?;
                Ok(($(array.get::<$t>($i)?,)+))
            }
        }
    };
}
tuple_conversions!(A 0);
tuple_conversions!(A 0, B 1);
tuple_conversions!(A 0, B 1, C 2);
tuple_conversions!(A 0, B 1, C 2, D 3);
tuple_conversions!(A 0, B 1, C 2, D 3, E 4);
tuple_conversions!(A 0, B 1, C 2, D 3, E 4, F 5);
tuple_conversions!(A 0, B 1, C 2, D 3, E 4, F 5, G 6);
tuple_conversions!(A 0, B 1, C 2, D 3, E 4, F 5, G 6, H 7);

// ─── collect_js ──────────────────────────────────────────────────────────

/// What [`IteratorJs::collect_js`] can make from items of type `A`.
pub trait FromIteratorJs<'js, A>: Sized {
    fn from_iter_js<T>(ctx: &Ctx<'js>, iter: T) -> Result<Self>
    where
        T: IntoIterator<Item = A>;
}

impl<'js, A: IntoJs<'js>> FromIteratorJs<'js, A> for Array<'js> {
    fn from_iter_js<T>(ctx: &Ctx<'js>, iter: T) -> Result<Self>
    where
        T: IntoIterator<Item = A>,
    {
        let values = iter.into_iter().map(|item| item.into_js(ctx)).collect::<Result<Vec<_>>>()?;
        Array::from_values(*ctx, &values)
    }
}

/// The array.
impl<'js, A: IntoJs<'js>> FromIteratorJs<'js, A> for Value<'js> {
    fn from_iter_js<T>(ctx: &Ctx<'js>, iter: T) -> Result<Self>
    where
        T: IntoIterator<Item = A>,
    {
        Array::from_iter_js(ctx, iter).map(Array::into_value)
    }
}

/// From pairs of a key and a value.
impl<'js, K: IntoAtom<'js>, V: IntoJs<'js>> FromIteratorJs<'js, (K, V)> for Object<'js> {
    fn from_iter_js<T>(ctx: &Ctx<'js>, iter: T) -> Result<Self>
    where
        T: IntoIterator<Item = (K, V)>,
    {
        let object = Object::new(*ctx)?;
        for (key, value) in iter {
            object.set(key, value)?;
        }
        Ok(object)
    }
}

/// Collects an iterator into an [`Array`], or one of pairs into an [`Object`].
pub trait IteratorJs<'js, A>: Iterator<Item = A> + Sized {
    fn collect_js<B: FromIteratorJs<'js, A>>(self, ctx: &Ctx<'js>) -> Result<B> {
        B::from_iter_js(ctx, self)
    }
}

impl<'js, A, T: Iterator<Item = A>> IteratorJs<'js, A> for T {}
