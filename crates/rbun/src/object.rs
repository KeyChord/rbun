//! [`Object`], its properties and their descriptors.

use core::fmt;
use core::marker::PhantomData;
use core::ops::Deref;

use crate::atom::{Atom, FromAtom, IntoAtom};
use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::ffi::{self, property};
use crate::function::{Function, IntoJsFunc};
use crate::value::{Array, ArrayIter, FromJs, IntoJs, Value};

/// An object. Arrays, functions, promises and errors are objects as well.
#[repr(transparent)]
#[derive(Clone)]
pub struct Object<'js>(pub(crate) Value<'js>);

impl<'js> Object<'js> {
    /// `{}`.
    pub fn new(ctx: Ctx<'js>) -> Result<Self> {
        // SAFETY: a live context. Without a class, the object is a plain one.
        ctx.check_value(|_| unsafe { ffi::JSObjectMake(ctx.global(), core::ptr::null_mut(), core::ptr::null_mut()) })
            .map(Object)
    }

    pub(crate) fn wrap(value: Value<'js>) -> Self {
        Object(value)
    }
    pub fn from_value(value: Value<'js>) -> Result<Self> {
        value.try_into_object().map_err(|value| Error::new_from_js(value.type_name(), "object"))
    }
    pub fn as_value(&self) -> &Value<'js> {
        &self.0
    }
    pub fn into_value(self) -> Value<'js> {
        self.0
    }
    pub fn as_inner(&self) -> &Value<'js> {
        &self.0
    }
    pub fn into_inner(self) -> Value<'js> {
        self.0
    }

    /// `object[key]`.
    pub fn get<K: IntoAtom<'js>, V: FromJs<'js>>(&self, key: K) -> Result<V> {
        let ctx = self.ctx;
        let value = key.with_raw_key(&ctx, |key| {
            // SAFETY: a live context, object and key.
            ctx.check_value(|exception| unsafe { ffi::bun_embed_get(ctx.host(), self.raw(), key, exception) })
        })??;
        V::from_js(&ctx, value)
    }

    /// `object[key] = value`, as in strict mode: fails if the property is
    /// read-only.
    pub fn set<K: IntoAtom<'js>, V: IntoJs<'js>>(&self, key: K, value: V) -> Result<()> {
        let ctx = self.ctx;
        let value = value.into_js(&ctx)?;
        key.with_raw_key(&ctx, |key| {
            // SAFETY: a live context, object, key and value.
            ctx.check(|exception| unsafe { ffi::bun_embed_set(ctx.host(), self.raw(), key, value.raw(), exception) })
        })?
    }

    /// `key in object`.
    pub fn contains_key<K: IntoAtom<'js>>(&self, key: K) -> Result<bool> {
        let ctx = self.ctx;
        let key = key.into_atom(&ctx)?;
        // SAFETY: a live context, object and key.
        ctx.check(|exception| unsafe { ffi::JSObjectHasPropertyForKey(ctx.global(), self.raw(), key.raw(), exception) })
    }

    /// `delete object[key]`, as in strict mode: fails if the property cannot be
    /// deleted.
    pub fn remove<K: IntoAtom<'js>>(&self, key: K) -> Result<()> {
        let ctx = self.ctx;
        let key = key.into_atom(&ctx)?;
        // SAFETY: a live context, object and key.
        let deleted = ctx
            .check(|exception| unsafe { ffi::JSObjectDeletePropertyForKey(ctx.global(), self.raw(), key.raw(), exception) })?;
        if deleted {
            return Ok(());
        }
        Err(crate::Exception::throw_type(&ctx, "Unable to delete property."))
    }

    /// `Object.keys(object)`.
    pub fn keys<K: FromAtom<'js>>(&self) -> ObjectKeysIter<'js, K> {
        self.own_keys(Filter::new().string().enum_only())
    }

    /// `Object.entries(object)`. Reads each property when the iterator gets to it.
    pub fn props<K: FromAtom<'js>, V: FromJs<'js>>(&self) -> ObjectIter<'js, K, V> {
        self.own_props(Filter::new().string().enum_only())
    }

    /// The object's own keys that `filter` lets through.
    pub fn own_keys<K: FromAtom<'js>>(&self, filter: Filter) -> ObjectKeysIter<'js, K> {
        ObjectKeysIter { keys: Keys::of(self, filter), key: PhantomData }
    }

    /// The object's own properties whose keys `filter` lets through.
    pub fn own_props<K: FromAtom<'js>, V: FromJs<'js>>(&self, filter: Filter) -> ObjectIter<'js, K, V> {
        ObjectIter { object: self.clone(), keys: Keys::of(self, filter), property: PhantomData }
    }

    /// `Object.defineProperty`, with a value, a [`Property`] or an [`Accessor`].
    pub fn prop<K: IntoAtom<'js>, P: AsProperty<'js>>(&self, key: K, property: P) -> Result<()> {
        let key = key.into_atom(&self.ctx)?;
        property.define(&self.ctx, self, &key)
    }

    pub(crate) fn define_value(&self, key: &Atom<'js>, value: &Value<'js>, flags: u32) -> Result<()> {
        let ctx = self.ctx;
        // SAFETY: a live context, object, key and value.
        ctx.check(|exception| unsafe {
            ffi::bun_embed_define_value(ctx.global(), self.raw(), key.raw(), value.raw(), flags, exception)
        })
    }

    /// `getter` and `setter` are functions, or `undefined` for none.
    pub(crate) fn define_accessor(&self, key: &Atom<'js>, getter: &Value<'js>, setter: &Value<'js>, flags: u32) -> Result<()> {
        let ctx = self.ctx;
        // SAFETY: a live context, object, key and functions.
        ctx.check(|exception| unsafe {
            ffi::bun_embed_define_accessor(ctx.global(), self.raw(), key.raw(), getter.raw(), setter.raw(), flags, exception)
        })
    }

    /// `Object.getPrototypeOf(object)`; `None` for `null`.
    pub fn prototype(&self) -> Result<Option<Object<'js>>> {
        let ctx = self.ctx;
        // SAFETY: a live context and object.
        let prototype =
            ctx.check_value(|exception| unsafe { ffi::bun_embed_get_prototype(ctx.global(), self.raw(), exception) })?;
        Ok(prototype.into_object())
    }

    /// `Object.setPrototypeOf(object, prototype)`; `None` for `null`.
    pub fn set_prototype(&self, prototype: Option<&Object<'js>>) -> Result<()> {
        let ctx = self.ctx;
        let prototype = prototype.map_or_else(|| Value::new_null(ctx), |prototype| prototype.0.clone());
        // SAFETY: a live context, object and prototype.
        ctx.check(|exception| unsafe { ffi::bun_embed_set_prototype(ctx.global(), self.raw(), prototype.raw(), exception) })
    }
}

impl<'js> Deref for Object<'js> {
    type Target = Value<'js>;
    fn deref(&self) -> &Value<'js> {
        &self.0
    }
}
impl<'js> AsRef<Value<'js>> for Object<'js> {
    fn as_ref(&self) -> &Value<'js> {
        &self.0
    }
}
impl PartialEq for Object<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<'js> From<Object<'js>> for Value<'js> {
    fn from(object: Object<'js>) -> Self {
        object.0
    }
}
impl<'js> IntoJs<'js> for Object<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.0)
    }
}
impl<'js> IntoJs<'js> for &Object<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.0.clone())
    }
}
impl<'js> FromJs<'js> for Object<'js> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Object::from_value(value)
    }
}
impl fmt::Debug for Object<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl<'js> IntoIterator for Object<'js> {
    type Item = Result<(Atom<'js>, Value<'js>)>;
    type IntoIter = ObjectIter<'js, Atom<'js>, Value<'js>>;
    fn into_iter(self) -> Self::IntoIter {
        self.props()
    }
}

// ─── Keys ────────────────────────────────────────────────────────────────

/// Which keys [`Object::own_keys`] returns.
#[derive(Debug, Clone, Copy)]
pub struct Filter {
    string: bool,
    symbol: bool,
    enum_only: bool,
}

/// All keys.
impl Default for Filter {
    fn default() -> Self {
        Filter { string: true, symbol: true, enum_only: false }
    }
}

impl Filter {
    /// No keys. Add some with the methods below.
    pub const fn new() -> Self {
        Filter { string: false, symbol: false, enum_only: false }
    }
    pub const fn string(mut self) -> Self {
        self.string = true;
        self
    }
    pub const fn symbol(mut self) -> Self {
        self.symbol = true;
        self
    }
    /// Leave out properties that are not enumerable.
    pub const fn enum_only(mut self) -> Self {
        self.enum_only = true;
        self
    }
}

/// The keys, or the exception from the `ownKeys` trap of a proxy.
enum Keys<'js> {
    Read(ArrayIter<'js, Value<'js>>),
    Failed(Option<Error>),
}

impl<'js> Keys<'js> {
    fn of(object: &Object<'js>, filter: Filter) -> Self {
        let ctx = object.ctx;
        // SAFETY: a live context and object.
        let keys = ctx.check_value(|exception| unsafe {
            ffi::bun_embed_own_keys(ctx.global(), object.raw(), filter.string, filter.symbol, filter.enum_only, exception)
        });
        match keys {
            Ok(keys) => Keys::Read(Array::wrap(keys).iter()),
            Err(error) => Keys::Failed(Some(error)),
        }
    }

    fn next(&mut self) -> Option<Result<Atom<'js>>> {
        match self {
            Keys::Read(keys) => keys.next().map(|key| key.map(Atom)),
            Keys::Failed(error) => error.take().map(Err),
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Keys::Read(keys) => keys.size_hint(),
            Keys::Failed(error) => (error.iter().len(), Some(error.iter().len())),
        }
    }
}

/// Iterator over the keys of an object; see [`Object::keys`].
pub struct ObjectKeysIter<'js, K> {
    keys: Keys<'js>,
    key: PhantomData<K>,
}

impl<'js, K: FromAtom<'js>> Iterator for ObjectKeysIter<'js, K> {
    type Item = Result<K>;
    fn next(&mut self) -> Option<Self::Item> {
        self.keys.next().map(|key| key.and_then(K::from_atom))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.keys.size_hint()
    }
}

/// Iterator over the properties of an object; see [`Object::props`].
pub struct ObjectIter<'js, K, V> {
    object: Object<'js>,
    keys: Keys<'js>,
    property: PhantomData<(K, V)>,
}

impl<'js, K: FromAtom<'js>, V: FromJs<'js>> Iterator for ObjectIter<'js, K, V> {
    type Item = Result<(K, V)>;
    fn next(&mut self) -> Option<Self::Item> {
        let key = self.keys.next()?;
        Some(key.and_then(|key| {
            let value = self.object.get(&key)?;
            Ok((K::from_atom(key)?, value))
        }))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.keys.size_hint()
    }
}

// ─── Descriptors ─────────────────────────────────────────────────────────

/// What [`Object::prop`] can define.
pub trait AsProperty<'js> {
    fn define(self, ctx: &Ctx<'js>, object: &Object<'js>, key: &Atom<'js>) -> Result<()>;
}

/// A property with a value. As with `Object.defineProperty`, it is read-only, not
/// enumerable and not configurable unless it is made so.
pub struct Property<T> {
    value: T,
    flags: u32,
}

impl<T> From<T> for Property<T> {
    fn from(value: T) -> Self {
        Property { value, flags: 0 }
    }
}

impl<T> Property<T> {
    pub fn writable(mut self) -> Self {
        self.flags |= property::WRITABLE;
        self
    }
    pub fn configurable(mut self) -> Self {
        self.flags |= property::CONFIGURABLE;
        self
    }
    pub fn enumerable(mut self) -> Self {
        self.flags |= property::ENUMERABLE;
        self
    }
}

impl<'js, T: IntoJs<'js>> AsProperty<'js> for Property<T> {
    fn define(self, ctx: &Ctx<'js>, object: &Object<'js>, key: &Atom<'js>) -> Result<()> {
        object.define_value(key, &self.value.into_js(ctx)?, self.flags)
    }
}

macro_rules! as_property_value {
    ($($t:ty)*) => {$(
        /// The same as [`Property::from`].
        impl<'js> AsProperty<'js> for $t {
            fn define(self, ctx: &Ctx<'js>, object: &Object<'js>, key: &Atom<'js>) -> Result<()> {
                Property::from(self).define(ctx, object, key)
            }
        }
    )*};
}
as_property_value!(
    () bool char i8 i16 i32 i64 isize u8 u16 u32 u64 usize f32 f64 &str std::string::String
    Value<'js> Object<'js> Function<'js> Array<'js> crate::Constructor<'js> crate::String<'js>
);

/// In the place of the getter or setter that an [`Accessor`] lacks.
pub struct NoAccessor;

/// A getter or setter: a Rust function, or [`NoAccessor`].
pub trait MaybeFunc<'js, P> {
    /// The function, or `undefined`.
    fn into_function(self, ctx: &Ctx<'js>) -> Result<Value<'js>>;
}
impl<'js> MaybeFunc<'js, ()> for NoAccessor {
    fn into_function(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(Value::new_undefined(*ctx))
    }
}
impl<'js, F: IntoJsFunc<'js, P> + 'js, P: 'js> MaybeFunc<'js, P> for F {
    fn into_function(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Function::new(*ctx, self).map(Function::into_value)
    }
}

/// A property with a getter, a setter or both. Not enumerable and not configurable
/// unless it is made so.
pub struct Accessor<G, S = NoAccessor, PG = (), PS = ()> {
    getter: G,
    setter: S,
    flags: u32,
    params: PhantomData<(PG, PS)>,
}

impl<G, PG> From<G> for Accessor<G, NoAccessor, PG, ()> {
    fn from(getter: G) -> Self {
        Accessor { getter, setter: NoAccessor, flags: 0, params: PhantomData }
    }
}

impl<G, PG> Accessor<G, NoAccessor, PG, ()> {
    /// With a getter.
    pub fn new(getter: G) -> Self {
        Accessor::from(getter)
    }

    /// Add a setter.
    pub fn set<S, PS>(self, setter: S) -> Accessor<G, S, PG, PS> {
        Accessor { getter: self.getter, setter, flags: self.flags, params: PhantomData }
    }
}

impl<S, PS> Accessor<NoAccessor, S, (), PS> {
    /// With a setter only.
    pub fn new_set(setter: S) -> Self {
        Accessor { getter: NoAccessor, setter, flags: 0, params: PhantomData }
    }
}

impl<G, S, PG, PS> Accessor<G, S, PG, PS> {
    pub fn configurable(mut self) -> Self {
        self.flags |= property::CONFIGURABLE;
        self
    }
    pub fn enumerable(mut self) -> Self {
        self.flags |= property::ENUMERABLE;
        self
    }
}

impl<'js, G, S, PG, PS> AsProperty<'js> for Accessor<G, S, PG, PS>
where
    G: MaybeFunc<'js, PG>,
    S: MaybeFunc<'js, PS>,
{
    fn define(self, ctx: &Ctx<'js>, object: &Object<'js>, key: &Atom<'js>) -> Result<()> {
        let getter = self.getter.into_function(ctx)?;
        let setter = self.setter.into_function(ctx)?;
        object.define_accessor(key, &getter, &setter, self.flags)
    }
}
