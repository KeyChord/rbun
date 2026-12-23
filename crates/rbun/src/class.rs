//! Rust types as JavaScript classes.
//!
//! [`macro@crate::class`] and [`macro@crate::methods`] implement [`JsClass`] for a
//! type. Then `Class::<T>::define(&ctx.globals())` gives script the constructor,
//! and [`Class::instance`] makes an instance from Rust.
//!
//! An instance is a JavaScript object that owns a Rust value, in a `RefCell`: a
//! `&mut self` method that gets to call the same instance again, through script,
//! throws an error. The Rust value is dropped some time after the object is
//! garbage. [`Trace`] tells the garbage collector what the value refers to.

use core::any::TypeId;
use core::cell::{Ref, RefCell, RefMut};
use core::ffi::c_void;
use core::fmt;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};

use crate::atom::IntoAtom;
use crate::ctx::Ctx;
use crate::error::{BorrowError, Error, Exception, Result};
use crate::ffi::{self, property};
use crate::function::{Function, IntoJsFunc};
use crate::heap::{Handle, Instance, InstanceHeader, Kind, SMALL_DATA, drop_instance};
use crate::object::Accessor;
use crate::runtime::JsLifetime;
use crate::value::{Constructor, FromJs, IntoJs, Object, Value};

pub use crate::heap::{Trace, Tracer};
pub use crate::object::{MaybeFunc, NoAccessor};

/// [`Readable`] or [`Writable`].
pub trait Mutability: sealed::Sealed + 'static {}
/// Instances can only be borrowed immutably: `#[rbun::class(frozen)]`.
pub enum Readable {}
/// Instances can be borrowed mutably.
pub enum Writable {}
impl Mutability for Readable {}
impl Mutability for Writable {}
mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Readable {}
    impl Sealed for super::Writable {}
}

/// A type that is a JavaScript class.
pub trait JsClass<'js>: Trace<'js> + JsLifetime<'js> + Sized {
    /// The name of the constructor.
    const NAME: &'static str;

    /// [`Readable`] or [`Writable`].
    type Mutable: Mutability;

    /// Make the prototype of the instances, which has the methods. `None` stands
    /// for `Object.prototype`. Called once for a runtime.
    fn prototype(ctx: &Ctx<'js>) -> Result<Option<Object<'js>>> {
        Object::new(*ctx).map(Some)
    }

    /// Make the constructor, normally with [`Constructor::new_class`]. `None` if
    /// script has no need for one. Called once for a runtime.
    fn constructor(_ctx: &Ctx<'js>) -> Result<Option<Constructor<'js>>> {
        Ok(None)
    }
}

/// The part of [`JsClass`] that `#[rbun::class]` writes, for `#[rbun::methods]`.
#[doc(hidden)]
pub trait ClassInfo {
    const NAME: &'static str;
    type Mutable: Mutability;
}

/// What a constructor in `#[rbun::methods]` can return.
#[doc(hidden)]
pub trait IntoClassResult<C> {
    fn into_class_result(self) -> Result<C>;
}
impl<C> IntoClassResult<C> for C {
    fn into_class_result(self) -> Result<C> {
        Ok(self)
    }
}
impl<C> IntoClassResult<C> for Result<C> {
    fn into_class_result(self) -> Result<C> {
        self
    }
}

/// What a runtime has made for a class so far.
#[derive(Default)]
pub(crate) struct ClassEntry {
    prototype: Option<Option<Handle>>,
    /// JavaScriptCore's shape of a new instance.
    structure: Option<Handle>,
    constructor: Option<Option<Handle>>,
}

fn type_id<'js, C: JsClass<'js>>() -> TypeId {
    TypeId::of::<C::Changed<'static>>()
}

/// The Rust side of `value` if it is an instance of `C`.
fn instance_of<'a, 'js, C: JsClass<'js>>(value: &'a Value<'js>) -> Option<&'a Instance<C>> {
    // SAFETY: a live value. If it is an instance, its data starts with the header.
    unsafe {
        let data = ffi::bun_embed_instance_data(value.raw());
        if data.is_null() || (*data.cast::<InstanceHeader>()).type_id != type_id::<'js, C>() {
            return None;
        }
        // The type is right up to its lifetime, and lives as long as the object.
        Some(&*data.cast::<Instance<C>>())
    }
}

// ─── Class ───────────────────────────────────────────────────────────────

/// An instance of the class `C`.
#[repr(transparent)]
pub struct Class<'js, C>(Object<'js>, Marker<C>);

/// Invariant, because [`Class::borrow_mut`] hands out a `&mut C`.
type Marker<C> = PhantomData<fn(C) -> C>;

impl<'js, C: JsClass<'js> + 'js> Class<'js, C> {
    /// Make an instance.
    pub fn instance(ctx: Ctx<'js>, value: C) -> Result<Self> {
        // A loop that makes instances may never call into script, which is where
        // dead ones are otherwise freed.
        ctx.inner.heap.free_dead();
        let structure = Self::structure(&ctx)?;
        let heap = &ctx.inner.heap;
        let data: *mut Instance<C> = Box::into_raw(Box::new(Instance::new(heap, type_id::<C>(), value)));
        // SAFETY: a live context and structure. The object owns `data` from here on.
        let object = ctx.check_value(|_| unsafe {
            ffi::bun_embed_instance_create(ctx.global(), structure.raw(), data.cast::<c_void>(), drop_instance)
        })?;
        if C::TRACES {
            // SAFETY: `data` lives until `drop_instance` has run for it.
            unsafe { heap.register(&raw const (*data).header, object.raw()) };
        }
        if size_of::<Instance<C>>() > SMALL_DATA {
            ctx.report_memory(size_of::<Instance<C>>());
        }
        Ok(Class(Object(object), PhantomData))
    }

    /// Make an instance with a prototype of its own.
    pub fn instance_proto(value: C, prototype: Object<'js>) -> Result<Self> {
        let instance = Self::instance(*prototype.ctx(), value)?;
        instance.set_prototype(Some(&prototype))?;
        Ok(instance)
    }

    /// Something that is made once for the class: `find` it in the entry, or else
    /// `make` it and `keep` it there.
    fn once(
        ctx: &Ctx<'js>,
        field: fn(&mut ClassEntry) -> &mut Option<Option<Handle>>,
        make: impl FnOnce() -> Result<Option<Value<'js>>>,
    ) -> Result<Option<Value<'js>>> {
        let classes = &ctx.inner.classes;
        if let Some(made) = field(classes.borrow_mut().entry(type_id::<C>()).or_default()) {
            // SAFETY: the entry keeps it alive.
            return Ok(made.as_ref().map(|handle| unsafe { Value::from_raw(*ctx, handle.raw()) }));
        }
        let made = make()?;
        let handle = made.clone().map(Value::into_handle);
        let previous = field(classes.borrow_mut().entry(type_id::<C>()).or_default()).replace(handle);
        // `make` can get here again, and then the one that was made last stays.
        if let Some(Some(previous)) = previous {
            ctx.inner.heap.release(&previous);
        }
        Ok(made)
    }

    /// The prototype of the instances, or `None` if that is `Object.prototype`.
    pub fn prototype(ctx: &Ctx<'js>) -> Result<Option<Object<'js>>> {
        let prototype = Self::once(ctx, |entry| &mut entry.prototype, || Ok(C::prototype(ctx)?.map(Object::into_value)))?;
        Ok(prototype.map(Object))
    }

    /// The constructor, or `None` if the class has none.
    pub fn constructor(ctx: &Ctx<'js>) -> Result<Option<Constructor<'js>>> {
        let constructor =
            Self::once(ctx, |entry| &mut entry.constructor, || Ok(C::constructor(ctx)?.map(Constructor::into_value)))?;
        Ok(constructor.map(|value| Constructor(Function(Object(value)))))
    }

    /// Not a value for script to see, but one that the collector has to know.
    fn structure(ctx: &Ctx<'js>) -> Result<Value<'js>> {
        let classes = &ctx.inner.classes;
        if let Some(handle) = classes.borrow().get(&type_id::<C>()).and_then(|entry| entry.structure.as_ref()) {
            // SAFETY: the entry keeps it alive.
            return Ok(unsafe { Value::from_raw(*ctx, handle.raw()) });
        }
        let prototype = match Self::prototype(ctx)? {
            Some(prototype) => prototype.into_value(),
            None => Object::new(*ctx)?.prototype()?.map_or_else(|| Value::new_null(*ctx), Object::into_value),
        };
        // SAFETY: a live context and prototype.
        let structure = ctx.check_value(|_| unsafe { ffi::bun_embed_instance_structure(ctx.global(), prototype.raw()) })?;
        let mut classes = classes.borrow_mut();
        let previous = classes.entry(type_id::<C>()).or_default().structure.replace(structure.clone().into_handle());
        if let Some(previous) = previous {
            ctx.inner.heap.release(&previous);
        }
        Ok(structure)
    }

    /// Set the constructor as a property of `object`, normally `ctx.globals()`,
    /// under the name of the class.
    pub fn define(object: &Object<'js>) -> Result<()> {
        match Self::constructor(object.ctx())? {
            Some(constructor) => object.set(C::NAME, constructor),
            None => Ok(()),
        }
    }

    pub fn from_value(value: Value<'js>) -> Option<Self> {
        instance_of::<C>(&value).is_some().then(|| Class(Object(value), PhantomData))
    }
    pub fn from_object(object: Object<'js>) -> Option<Self> {
        Self::from_value(object.into_value())
    }

    fn cell(&self) -> Result<&RefCell<C>> {
        match instance_of::<C>(self) {
            Some(instance) => Ok(&instance.value),
            // In a destructor; see `heap.rs`.
            None => Err(Error::ClassBorrow(BorrowError::Freed)),
        }
    }

    /// Borrow the Rust value. Panics if it is mutably borrowed.
    #[track_caller]
    pub fn borrow<'a>(&'a self) -> Borrow<'a, 'js, C> {
        self.try_borrow().unwrap_or_else(|error| panic!("{error}"))
    }

    /// Borrow the Rust value, if it is not mutably borrowed.
    pub fn try_borrow<'a>(&'a self) -> Result<Borrow<'a, 'js, C>> {
        let borrow = self.cell()?.try_borrow().map_err(|_| BorrowError::AlreadyBorrowed)?;
        Ok(Borrow(borrow, PhantomData))
    }

    /// Whether the object is an instance of the class `D`.
    pub fn instance_of<D: JsClass<'js> + 'js>(&self) -> bool {
        self.0.instance_of::<D>()
    }
}

impl<'js, C: JsClass<'js, Mutable = Writable> + 'js> Class<'js, C> {
    /// Borrow the Rust value mutably. Panics if it is borrowed.
    #[track_caller]
    pub fn borrow_mut<'a>(&'a self) -> BorrowMut<'a, 'js, C> {
        self.try_borrow_mut().unwrap_or_else(|error| panic!("{error}"))
    }

    /// Borrow the Rust value mutably, if it is not borrowed.
    pub fn try_borrow_mut<'a>(&'a self) -> Result<BorrowMut<'a, 'js, C>> {
        let borrow = self.cell()?.try_borrow_mut().map_err(|_| BorrowError::AlreadyBorrowed)?;
        Ok(BorrowMut(borrow, PhantomData))
    }
}

impl<'js, C> Class<'js, C> {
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

impl<C> Clone for Class<'_, C> {
    fn clone(&self) -> Self {
        Class(self.0.clone(), PhantomData)
    }
}
impl<C> PartialEq for Class<'_, C> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<C> fmt::Debug for Class<'_, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Class({:?})", self.0)
    }
}
impl<'js, C> Deref for Class<'js, C> {
    type Target = Object<'js>;
    fn deref(&self) -> &Object<'js> {
        &self.0
    }
}
impl<'js, C> AsRef<Value<'js>> for Class<'js, C> {
    fn as_ref(&self) -> &Value<'js> {
        self.as_value()
    }
}
impl<'js, C> IntoJs<'js> for Class<'js, C> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.into_value())
    }
}
impl<'js, C: JsClass<'js> + 'js> FromJs<'js> for Class<'js, C> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        if instance_of::<C>(&value).is_none() {
            return Err(Error::new_from_js(value.type_name(), C::NAME));
        }
        Ok(Class(Object(value), PhantomData))
    }
}
// SAFETY: a handle is its own root, and nothing else uses its slot.
unsafe impl<'js, C> Trace<'js> for Class<'js, C> {
    fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
        tracer.visit(self.as_value(), Kind::Object);
    }
}

/// A borrow of the Rust value of an instance.
pub struct Borrow<'a, 'js, C>(Ref<'a, C>, PhantomData<&'js ()>);

impl<C> Deref for Borrow<'_, '_, C> {
    type Target = C;
    fn deref(&self) -> &C {
        &self.0
    }
}

/// A mutable borrow of the Rust value of an instance.
pub struct BorrowMut<'a, 'js, C>(RefMut<'a, C>, PhantomData<&'js ()>);

impl<C> Deref for BorrowMut<'_, '_, C> {
    type Target = C;
    fn deref(&self) -> &C {
        &self.0
    }
}
impl<C> DerefMut for BorrowMut<'_, '_, C> {
    fn deref_mut(&mut self) -> &mut C {
        &mut self.0
    }
}

impl<'js> Object<'js> {
    pub fn instance_of<C: JsClass<'js> + 'js>(&self) -> bool {
        instance_of::<C>(self).is_some()
    }
    pub fn as_class<C: JsClass<'js> + 'js>(&self) -> Option<&Class<'js, C>> {
        // SAFETY: `Class` is a transparent wrapper around an `Object`.
        self.instance_of::<C>().then(|| unsafe { &*core::ptr::from_ref(self).cast::<Class<'js, C>>() })
    }
    pub fn into_class<C: JsClass<'js> + 'js>(self) -> core::result::Result<Class<'js, C>, Self> {
        if self.instance_of::<C>() { Ok(Class(self, PhantomData)) } else { Err(self) }
    }
}

// ─── For `#[rbun::methods]` ──────────────────────────────────────────────

fn this_class<'a, 'js, C: JsClass<'js> + 'js>(this: &'a Value<'js>) -> Result<&'a Class<'js, C>> {
    this.as_object().and_then(Object::as_class).ok_or_else(|| {
        let message = format!("Expected `this` to be an instance of {}, but got {}", C::NAME, this.type_name());
        Exception::throw_type(this.ctx(), &message)
    })
}

#[doc(hidden)]
pub fn with_ref<'js, C, R>(this: &Value<'js>, f: impl FnOnce(&C) -> R) -> Result<R>
where
    C: JsClass<'js> + 'js,
{
    Ok(f(&*this_class::<C>(this)?.try_borrow()?))
}

#[doc(hidden)]
pub fn with_mut<'js, C, R>(this: &Value<'js>, f: impl FnOnce(&mut C) -> R) -> Result<R>
where
    C: JsClass<'js, Mutable = Writable> + 'js,
{
    Ok(f(&mut *this_class::<C>(this)?.try_borrow_mut()?))
}

/// Adds methods and accessors to the prototype of a class, with the attributes
/// they have in a `class` of script: writable, configurable and not enumerable.
pub struct PrototypeBuilder<'js>(Object<'js>);

impl<'js> PrototypeBuilder<'js> {
    pub fn new(ctx: &Ctx<'js>) -> Result<Self> {
        Object::new(*ctx).map(PrototypeBuilder)
    }

    /// Add to an object, for example a constructor.
    pub fn extend(object: Object<'js>) -> Self {
        PrototypeBuilder(object)
    }

    pub fn method<P, F>(self, name: impl IntoAtom<'js>, f: F) -> Result<Self>
    where
        F: IntoJsFunc<'js, P> + 'js,
    {
        let ctx = *self.0.ctx();
        let key = name.into_atom(&ctx)?;
        let name = match key.as_value().as_symbol() {
            Some(symbol) => format!("[{}]", symbol.description()?.to_string_lossy()),
            None => key.to_string()?,
        };
        let function = Function::new_named(ctx, &name, f)?;
        self.0.define_value(&key, &function, property::WRITABLE | property::CONFIGURABLE)?;
        Ok(self)
    }

    /// Add an accessor. [`NoAccessor`] in the place of the getter or the setter
    /// leaves it out.
    pub fn accessor<G, S, PG, PS>(self, name: impl IntoAtom<'js>, getter: G, setter: S, enumerable: bool) -> Result<Self>
    where
        G: MaybeFunc<'js, PG>,
        S: MaybeFunc<'js, PS>,
    {
        let accessor = Accessor::new(getter).set(setter).configurable();
        self.0.prop(name, if enumerable { accessor.enumerable() } else { accessor })?;
        Ok(self)
    }

    pub fn build(self) -> Object<'js> {
        self.0
    }
}

#[doc(hidden)]
pub fn not_constructible<'js, C: JsClass<'js> + 'js>(ctx: &Ctx<'js>) -> Result<Constructor<'js>> {
    Constructor::new_class::<C, _, _>(*ctx, |ctx: Ctx<'js>| -> Result<Value<'js>> {
        Err(Exception::throw_type(&ctx, &format!("{} has no constructor for JavaScript", C::NAME)))
    })
}
