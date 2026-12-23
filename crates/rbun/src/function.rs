//! Calling functions of script, and giving script functions written in Rust.
//!
//! [`Function::new`] takes any closure whose parameters implement [`FromParam`]
//! and whose result implements [`IntoJs`]:
//!
//! ```no_run
//! # use rbun::{Ctx, Function, Object, Opt, This};
//! # fn run(ctx: Ctx<'_>) -> rbun::Result<()> {
//! let greet = Function::new(ctx, |this: This<Object>, name: String, loud: Opt<bool>| -> rbun::Result<String> {
//!     let greeting: String = this.get("greeting")?;
//!     Ok(format!("{greeting} {name}{}", if loud.unwrap_or(false) { "!" } else { "" }))
//! })?;
//! # Ok(()) }
//! ```
//!
//! An `Err` is thrown in script. A panic is too, and then goes on in the Rust code
//! that called into script. The closure is dropped some time after script has let
//! go of the function.

use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use std::panic::{AssertUnwindSafe, catch_unwind};

use smallvec::SmallVec;

use crate::atom::PredefinedAtom;
use crate::ctx::Ctx;
use crate::error::{BorrowError, Error, Exception, Result};
use crate::ffi::{self, CallInfo, RawValue, property};
use crate::heap::{HostData, SMALL_DATA, drop_host_data, encoding};
use crate::runtime::{DeferredJob, RuntimeInner};
use crate::value::{FromJs, IntoJs, Object, Promise, Value};

pub use crate::value::{Constructor, Function};

// ─── Wrappers for parameters and functions ───────────────────────────────

/// `this`, as a parameter of a Rust function or in the arguments of a call.
#[derive(Debug, Clone, Copy)]
pub struct This<T>(pub T);
/// The rest of the arguments.
#[derive(Debug, Clone)]
pub struct Rest<T>(pub Vec<T>);
/// An argument that may be missing or `undefined`.
#[derive(Debug, Clone, Copy)]
pub struct Opt<T>(pub Option<T>);
/// As the last parameter: fail if there are more arguments. Without it a function
/// ignores them, as those of script do.
#[derive(Debug, Clone, Copy)]
pub struct Exhaustive;
/// A function that returns a future, which script sees as a promise. The runtime's
/// executor runs the future; see [`Ctx::spawn`].
pub struct Async<F>(pub F);
/// A Rust function that converts to a JavaScript one, for where [`IntoJs`] is
/// needed: `exports.export("add", Func::from(|a: f64, b: f64| a + b))`.
pub struct Func<F, P>(pub F, PhantomData<P>);
/// A `FnMut`. It is an error for it to call itself.
pub struct MutFn<F>(RefCell<F>);
/// A `FnOnce`. It is an error to call it twice.
pub struct OnceFn<F>(Cell<Option<F>>);

macro_rules! deref {
    ($($t:ident => $target:ty;)*) => {$(
        impl<T> Deref for $t<T> {
            type Target = $target;
            fn deref(&self) -> &$target {
                &self.0
            }
        }
        impl<T> DerefMut for $t<T> {
            fn deref_mut(&mut self) -> &mut $target {
                &mut self.0
            }
        }
        impl<T> From<$target> for $t<T> {
            fn from(value: $target) -> Self {
                $t(value)
            }
        }
    )*};
}
deref! {
    This => T;
    Rest => Vec<T>;
    Opt => Option<T>;
}

impl<F, P> Func<F, P> {
    pub fn new(f: F) -> Self {
        Func(f, PhantomData)
    }
}
impl<F, P> From<F> for Func<F, P> {
    fn from(f: F) -> Self {
        Func::new(f)
    }
}
impl<F> MutFn<F> {
    pub fn new(f: F) -> Self {
        MutFn(RefCell::new(f))
    }
}
impl<F> From<F> for MutFn<F> {
    fn from(f: F) -> Self {
        MutFn::new(f)
    }
}
impl<F> OnceFn<F> {
    pub fn new(f: F) -> Self {
        OnceFn(Cell::new(Some(f)))
    }
}
impl<F> From<F> for OnceFn<F> {
    fn from(f: F) -> Self {
        OnceFn::new(f)
    }
}

impl<'js, F, P> IntoJs<'js> for Func<F, P>
where
    F: IntoJsFunc<'js, P> + 'js,
{
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Function::new(*ctx, self.0).map(Function::into_value)
    }
}

// ─── Arguments for a call ────────────────────────────────────────────────

/// The arguments of a call, for when their number is not known in advance. Else
/// a tuple does: `function.call((1, "two"))`.
pub struct Args<'js> {
    ctx: Ctx<'js>,
    this: RawValue,
    /// As a call takes them.
    raw: SmallVec<[RawValue; 6]>,
    /// What keeps `this` and the arguments that are cells alive.
    cells: SmallVec<[Value<'js>; 4]>,
}

impl<'js> Args<'js> {
    #[inline]
    pub fn new(ctx: Ctx<'js>, capacity: usize) -> Self {
        Args { ctx, this: encoding::UNDEFINED, raw: SmallVec::with_capacity(capacity), cells: SmallVec::new() }
    }

    /// The bits of a value, which stays alive for as long as this does.
    #[inline]
    fn keep(&mut self, value: Value<'js>) -> RawValue {
        let raw = value.raw();
        if encoding::is_cell(raw) {
            self.cells.push(value);
        }
        raw
    }

    #[inline]
    pub fn push_arg<T: IntoJs<'js>>(&mut self, arg: T) -> Result<()> {
        let arg = arg.into_js(&self.ctx)?;
        let raw = self.keep(arg);
        self.raw.push(raw);
        Ok(())
    }

    pub fn push_args<T: IntoJs<'js>, I: IntoIterator<Item = T>>(&mut self, args: I) -> Result<()> {
        args.into_iter().try_for_each(|arg| self.push_arg(arg))
    }

    /// Set `this`, which is `undefined` otherwise.
    pub fn this<T: IntoJs<'js>>(&mut self, this: T) -> Result<()> {
        let this = this.into_js(&self.ctx)?;
        self.this = self.keep(this);
        Ok(())
    }

    pub fn len(&self) -> usize {
        self.raw.len()
    }
    pub fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    /// Call `function` with these arguments.
    pub fn apply<R: FromJs<'js>>(self, function: &Function<'js>) -> Result<R> {
        function.call_arg(self)
    }
}

/// One argument in a tuple: a value, [`This`], or [`Rest`] for any number of them.
pub trait IntoArg<'js> {
    fn into_arg(self, args: &mut Args<'js>) -> Result<()>;
}

impl<'js, T: IntoJs<'js>> IntoArg<'js> for T {
    #[inline]
    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        args.push_arg(self)
    }
}
impl<'js, T: IntoJs<'js>> IntoArg<'js> for This<T> {
    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        args.this(self.0)
    }
}
impl<'js, T: IntoJs<'js>> IntoArg<'js> for Rest<T> {
    fn into_arg(self, args: &mut Args<'js>) -> Result<()> {
        args.push_args(self.0)
    }
}

/// The arguments of a call: a tuple of [`IntoArg`], or [`Args`].
pub trait IntoArgs<'js>: Sized {
    /// Add them to `args`.
    fn into_args(self, args: &mut Args<'js>) -> Result<()>;

    /// Call `function` with these arguments.
    fn apply<R: FromJs<'js>>(self, function: &Function<'js>) -> Result<R> {
        function.call(self)
    }
}

impl<'js> IntoArgs<'js> for Args<'js> {
    fn into_args(self, args: &mut Args<'js>) -> Result<()> {
        args.this = self.this;
        args.raw.extend_from_slice(&self.raw);
        args.cells.extend(self.cells);
        Ok(())
    }
}

// ─── Parameters of a Rust function ───────────────────────────────────────

/// One call from script, and which of its arguments are taken already.
pub struct Params<'a, 'js> {
    ctx: Ctx<'js>,
    call: &'a CallInfo,
    requirement: ParamRequirement,
    index: usize,
}

impl<'js> Params<'_, 'js> {
    pub fn ctx(&self) -> &Ctx<'js> {
        &self.ctx
    }

    #[inline]
    fn value(&self, raw: RawValue) -> Value<'js> {
        // SAFETY: the values of a call live until it returns.
        unsafe { Value::from_raw(self.ctx, raw) }
    }

    pub fn this(&self) -> Value<'js> {
        self.value(self.call.this_value)
    }
    /// The function that script called.
    pub fn function(&self) -> Value<'js> {
        self.value(self.call.callee)
    }
    /// `new.target`, which is `undefined` in a call without `new`.
    pub fn new_target(&self) -> Value<'js> {
        self.value(self.call.new_target)
    }
    pub fn is_constructor(&self) -> bool {
        self.call.new_target != encoding::UNDEFINED
    }

    /// How many arguments the call has.
    pub fn len(&self) -> usize {
        self.call.argument_count
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// How many are not taken yet.
    pub fn remaining(&self) -> usize {
        self.len() - self.index
    }

    /// Take the next argument.
    #[inline]
    pub fn take(&mut self) -> Option<Value<'js>> {
        if self.remaining() == 0 {
            return None;
        }
        // SAFETY: the call has more arguments than `index`.
        let raw = unsafe { *self.call.arguments.add(self.index) };
        self.index += 1;
        Some(self.value(raw))
    }
}

/// How many arguments a function takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ParamRequirement {
    /// Also the `length` of the function.
    pub min: usize,
    /// `None` if there is no limit.
    pub max: Option<usize>,
}

impl ParamRequirement {
    pub const fn none() -> Self {
        ParamRequirement { min: 0, max: Some(0) }
    }
    pub const fn single() -> Self {
        ParamRequirement { min: 1, max: Some(1) }
    }
    pub const fn optional() -> Self {
        ParamRequirement { min: 0, max: Some(1) }
    }
    pub const fn any() -> Self {
        ParamRequirement { min: 0, max: None }
    }
    pub const fn combine(self, other: ParamRequirement) -> Self {
        ParamRequirement {
            min: self.min + other.min,
            max: match (self.max, other.max) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            },
        }
    }
}

/// What a Rust function can have as a parameter: every type that implements
/// [`FromJs`], [`Ctx`], and the wrappers in this module.
///
/// A missing argument converts from `undefined`, as in script. If that fails, the
/// error tells how many arguments the function needs.
pub trait FromParam<'js>: Sized {
    fn param_requirement() -> ParamRequirement;
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self>;
}

impl<'js> FromParam<'js> for Ctx<'js> {
    fn param_requirement() -> ParamRequirement {
        ParamRequirement::none()
    }
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self> {
        Ok(params.ctx)
    }
}
impl<'js, T: FromJs<'js>> FromParam<'js> for T {
    fn param_requirement() -> ParamRequirement {
        ParamRequirement::single()
    }
    #[inline]
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self> {
        let ctx = params.ctx;
        if let Some(value) = params.take() {
            return T::from_js(&ctx, value);
        }
        T::from_js(&ctx, Value::new_undefined(ctx)).map_err(|error| match error {
            Error::FromJs { .. } => {
                Error::NumArgs { min: params.requirement.min, max: params.requirement.max, given: params.len() }
            }
            error => error,
        })
    }
}
impl<'js, T: FromJs<'js>> FromParam<'js> for This<T> {
    fn param_requirement() -> ParamRequirement {
        ParamRequirement::none()
    }
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self> {
        T::from_js(&params.ctx, params.this()).map(This)
    }
}
impl<'js, T: FromJs<'js>> FromParam<'js> for Opt<T> {
    fn param_requirement() -> ParamRequirement {
        ParamRequirement::optional()
    }
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self> {
        match params.take() {
            Some(value) if !value.is_undefined() => T::from_js(&params.ctx, value).map(|value| Opt(Some(value))),
            _ => Ok(Opt(None)),
        }
    }
}
impl<'js, T: FromJs<'js>> FromParam<'js> for Rest<T> {
    fn param_requirement() -> ParamRequirement {
        ParamRequirement::any()
    }
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self> {
        let mut rest = Vec::with_capacity(params.remaining());
        while let Some(value) = params.take() {
            rest.push(T::from_js(&params.ctx, value)?);
        }
        Ok(Rest(rest))
    }
}
impl<'js> FromParam<'js> for Exhaustive {
    fn param_requirement() -> ParamRequirement {
        ParamRequirement::none()
    }
    fn from_param(params: &mut Params<'_, 'js>) -> Result<Self> {
        if params.remaining() > 0 { Err(Error::TooManyArgs) } else { Ok(Exhaustive) }
    }
}

/// What [`Function::new`] takes: any `Fn` whose parameters implement [`FromParam`]
/// and whose result implements [`IntoJs`], such as a `Result`. Also a [`MutFn`],
/// [`OnceFn`] or [`Async`] around one.
///
/// `P` is the tuple of the parameters. It tells the implementations for different
/// numbers of parameters apart.
pub trait IntoJsFunc<'js, P> {
    fn param_requirements() -> ParamRequirement;
    fn call(&self, params: Params<'_, 'js>) -> Result<Value<'js>>;
}

macro_rules! for_tuples {
    ($($t:ident)*) => {
        impl<'js, $($t: IntoArg<'js>),*> IntoArgs<'js> for ($($t,)*) {
            #[allow(non_snake_case, unused_variables)]
            #[inline]
            fn into_args(self, args: &mut Args<'js>) -> Result<()> {
                let ($($t,)*) = self;
                $($t.into_arg(args)?;)*
                Ok(())
            }
        }

        into_js_func! { [$($t)*] Fun, [R: IntoJs<'js>,] [Fun: Fn($($t),*) -> R]:
            this, params => { {} ($($t),*) => this($($t),*).into_js(&params.ctx) }
        }
        into_js_func! { [$($t)*] MutFn<Fun>, [R: IntoJs<'js>,] [Fun: FnMut($($t),*) -> R]:
            this, params => {
                { let mut f = this.0.try_borrow_mut().map_err(|_| Error::FunctionBorrow(BorrowError::AlreadyBorrowed))?; }
                ($($t),*) => f($($t),*).into_js(&params.ctx)
            }
        }
        into_js_func! { [$($t)*] OnceFn<Fun>, [R: IntoJs<'js>,] [Fun: FnOnce($($t),*) -> R]:
            this, params => {
                { let f = this.0.take().ok_or(Error::FunctionBorrow(BorrowError::AlreadyUsed))?; }
                ($($t),*) => f($($t),*).into_js(&params.ctx)
            }
        }
        into_js_func! { [$($t)*] Async<Fun>, [Fut: Future<Output = R> + 'js, R: IntoJs<'js> + 'js,] [Fun: Fn($($t),*) -> Fut]:
            this, params => {
                {} ($($t),*) => Promise::from_future(params.ctx, (this.0)($($t),*)).map(Promise::into_value)
            }
        }
    };
}
macro_rules! into_js_func {
    ([$($p:ident)*] $fun:ty, [$($generics:tt)*] [$($bound:tt)*]:
        $this:ident, $params:ident => { { $($before:tt)* } ($($arg:ident),*) => $body:expr }) => {
        impl<'js, Fun, $($p: FromParam<'js>,)* $($generics)*> IntoJsFunc<'js, ($($p,)*)> for $fun
        where
            $($bound)*
        {
            fn param_requirements() -> ParamRequirement {
                const { ParamRequirement::none() }$(.combine($p::param_requirement()))*
            }

            #[allow(non_snake_case, unused_mut)]
            #[inline]
            fn call(&self, mut $params: Params<'_, 'js>) -> Result<Value<'js>> {
                let $this = self;
                $($before)*
                $(let $arg = $p::from_param(&mut $params)?;)*
                $body
            }
        }
    };
}
for_tuples!();
for_tuples!(A);
for_tuples!(A B);
for_tuples!(A B C);
for_tuples!(A B C D);
for_tuples!(A B C D E);
for_tuples!(A B C D E F);
for_tuples!(A B C D E F G);
for_tuples!(A B C D E F G H);
for_tuples!(A B C D E F G H I);
for_tuples!(A B C D E F G H I J);

// ─── Calls from script ───────────────────────────────────────────────────

/// Run Rust code that script or Bun called through a C function. Its panic goes
/// into [`RuntimeInner::panic`], because it cannot unwind through their frames.
pub(crate) fn call_host<'js, R>(inner: &'static RuntimeInner, run: impl FnOnce(Ctx<'js>) -> R) -> Option<R> {
    let _entered = inner.enter();
    match catch_unwind(AssertUnwindSafe(|| run(Ctx::from_inner(inner)))) {
        Ok(result) => Some(result),
        Err(panic) => {
            // The first one is the cause.
            let first = inner.panic.take().unwrap_or(panic);
            inner.panic.set(Some(first));
            None
        }
    }
}

/// What the cell of a function owns.
#[repr(C)]
struct HostFunction<F> {
    host: HostData,
    inner: &'static RuntimeInner,
    f: F,
}

/// The [`ffi::CallFn`] of a [`HostFunction`].
unsafe extern "C" fn call_function<'js, F, P>(data: *mut c_void, call: *const CallInfo, exception: *mut RawValue) -> RawValue
where
    F: IntoJsFunc<'js, P> + 'js,
{
    // SAFETY: the data of the function that script called, which is alive.
    let function = unsafe { &*data.cast::<HostFunction<F>>() };
    // SAFETY: from the caller.
    unsafe { answer_call(function.inner, call, exception, F::param_requirements(), &|params| function.f.call(params)) }
}

/// The part of a call that is the same for every function.
///
/// # Safety
/// `call` and `exception` are those of an [`ffi::CallFn`].
unsafe fn answer_call<'js>(
    inner: &'static RuntimeInner,
    call: *const CallInfo,
    exception: *mut RawValue,
    requirement: ParamRequirement,
    f: &dyn Fn(Params<'_, 'js>) -> Result<Value<'js>>,
) -> RawValue {
    let answer = call_host(inner, |ctx: Ctx<'js>| {
        // Script that makes many instances or functions in one go gets here
        // without a turn of the event loop in between.
        inner.heap.free_dead();
        // SAFETY: valid during the call.
        let call = unsafe { &*call };
        f(Params { ctx, call, requirement, index: 0 }).map_err(|error| error.into_value(&ctx))
    });
    let ctx = Ctx::<'js>::from_inner(inner);
    // The handles are released here, but the values stay alive: the collector
    // also finds what is on the stack and in registers.
    match answer {
        Some(Ok(value)) => value.raw(),
        Some(Err(error)) => {
            // SAFETY: a valid out pointer.
            unsafe { *exception = error.raw() };
            encoding::UNDEFINED
        }
        None => {
            // SAFETY: a valid out pointer.
            unsafe { *exception = ctx.new_error("a Rust function panicked").raw() };
            encoding::UNDEFINED
        }
    }
}

impl<'js> Function<'js> {
    /// Make a function from a Rust one. Its `length` is the number of arguments it
    /// needs. [`with_name`](Self::with_name) gives it a name.
    pub fn new<P, F>(ctx: Ctx<'js>, f: F) -> Result<Function<'js>>
    where
        F: IntoJsFunc<'js, P> + 'js,
    {
        Function::new_named(ctx, "", f)
    }

    pub(crate) fn new_named<P, F>(ctx: Ctx<'js>, name: &str, f: F) -> Result<Function<'js>>
    where
        F: IntoJsFunc<'js, P> + 'js,
    {
        Function::create(ctx, name, false, f)
    }

    fn create<P, F>(ctx: Ctx<'js>, name: &str, constructible: bool, f: F) -> Result<Function<'js>>
    where
        F: IntoJsFunc<'js, P> + 'js,
    {
        // As in `Class::instance`.
        ctx.inner.heap.free_dead();
        let host = HostData::new::<HostFunction<F>>(&ctx.inner.heap);
        let data = Box::into_raw(Box::new(HostFunction { host, inner: ctx.inner, f }));
        let length = u32::try_from(F::param_requirements().min).unwrap_or(u32::MAX);
        // SAFETY: a live context. The function owns `data` from here on, whose type
        // is that of `call_function`. What `f` borrows for `'js` outlives it, because
        // the runtime is never freed.
        ctx.check_value(|_| unsafe {
            ffi::bun_embed_function_create(
                ctx.global(),
                name.as_ptr(),
                name.len(),
                length,
                constructible,
                data.cast(),
                call_function::<'js, F, P>,
                drop_host_data,
            )
        })
        .map(|value| {
            if size_of::<HostFunction<F>>() > SMALL_DATA {
                ctx.report_memory(size_of::<HostFunction<F>>());
            }
            Function(Object(value))
        })
    }

    /// Set `function.name`.
    pub fn set_name<N: AsRef<str>>(&self, name: N) -> Result<()> {
        let name = self.ctx().string(name.as_ref())?;
        self.define_value(&crate::Atom::from_str(*self.ctx(), "name")?, &name, property::CONFIGURABLE)
    }
    pub fn with_name<N: AsRef<str>>(self, name: N) -> Result<Self> {
        self.set_name(name)?;
        Ok(self)
    }

    /// Set `function.length`.
    pub fn set_length(&self, length: usize) -> Result<()> {
        let length = length.into_js(self.ctx())?;
        self.define_value(&crate::Atom::from_str(*self.ctx(), "length")?, &length, property::CONFIGURABLE)
    }
    pub fn with_length(self, length: usize) -> Result<Self> {
        self.set_length(length)?;
        Ok(self)
    }

    /// `function.name`.
    pub fn name(&self) -> Result<std::string::String> {
        self.get("name")
    }

    /// Call the function with a tuple of arguments, `(a, b)` or `(This(this), a, b)`.
    ///
    /// The promise reactions that the call leaves behind run before this returns,
    /// unless this is inside a function that script called.
    pub fn call<A: IntoArgs<'js>, R: FromJs<'js>>(&self, args: A) -> Result<R> {
        let mut all = Args::new(*self.ctx(), 0);
        args.into_args(&mut all)?;
        R::from_js(self.ctx(), self.call_with(&all)?)
    }

    /// Call the function with [`Args`].
    pub fn call_arg<R: FromJs<'js>>(&self, args: Args<'js>) -> Result<R> {
        R::from_js(self.ctx(), self.call_with(&args)?)
    }

    #[inline]
    fn call_with(&self, args: &Args<'js>) -> Result<Value<'js>> {
        let ctx = self.ctx();
        // SAFETY: a live context, function and arguments.
        ctx.check_script(|exception| unsafe {
            ffi::bun_embed_call(ctx.host(), self.raw(), args.this, args.raw.as_ptr(), args.raw.len(), exception)
        })
    }

    /// `new function(...args)`.
    pub fn construct<A: IntoArgs<'js>, R: FromJs<'js>>(&self, args: A) -> Result<R> {
        let ctx = *self.ctx();
        let mut all = Args::new(ctx, 0);
        args.into_args(&mut all)?;
        // SAFETY: a live context, function and arguments.
        let result = ctx.check_script(|exception| unsafe {
            ffi::bun_embed_construct(ctx.host(), self.raw(), all.raw.as_ptr(), all.raw.len(), exception)
        })?;
        R::from_js(&ctx, result)
    }

    /// Call the function later, when Rust next runs the event loop.
    pub fn defer<A: IntoArgs<'js>>(&self, args: A) -> Result<()> {
        let mut all = Args::new(*self.ctx(), 0);
        args.into_args(&mut all)?;
        let function = self.clone();
        let job: Box<dyn FnOnce() -> Result<()> + 'js> = Box::new(move || function.call_arg(all));
        // SAFETY: only the lifetime differs. The queue is part of the runtime, which
        // is never freed.
        let job: DeferredJob = unsafe { crate::ctx::change_lifetime(job) };
        self.ctx().inner.deferred.borrow_mut().push_back(job);
        // A driver may be waiting.
        self.ctx().inner.executor.notify();
        Ok(())
    }
}

// ─── Constructors ────────────────────────────────────────────────────────

/// A function that makes an object, called with `new`.
struct ConstructorFn<F>(F);

impl<'js, F: IntoJsFunc<'js, P>, P> IntoJsFunc<'js, P> for ConstructorFn<F> {
    fn param_requirements() -> ParamRequirement {
        F::param_requirements()
    }

    fn call(&self, params: Params<'_, 'js>) -> Result<Value<'js>> {
        let ctx = params.ctx;
        let (constructor, new_target) = (params.function(), params.new_target());
        if new_target.is_undefined() {
            let name = constructor.as_function().and_then(|constructor| ctx.quietly(|| constructor.name()));
            let message = format!("Class constructor {} cannot be invoked without 'new'", name.unwrap_or_default());
            return Err(Exception::throw_type(&ctx, &message));
        }
        let object = self.0.call(params)?.try_into_object().map_err(|value| {
            Exception::throw_type(&ctx, &format!("A class constructor returned a value of type {}", value.type_name()))
        })?;
        // `class B extends A` calls `A` with `B` as the target.
        if new_target.raw() != constructor.raw()
            && let Some(new_target) = new_target.as_object()
            && let Some(prototype) = new_target.get::<_, Value<'js>>(PredefinedAtom::Prototype)?.as_object()
        {
            object.set_prototype(Some(prototype))?;
        }
        Ok(object.into_value())
    }
}

impl<'js> Constructor<'js> {
    /// A constructor for the class `C`. `f` gets the arguments and returns the
    /// instance, for example as a [`Class<C>`](crate::Class). Classes of script can
    /// extend it.
    pub fn new_class<C, F, P>(ctx: Ctx<'js>, f: F) -> Result<Self>
    where
        C: crate::class::JsClass<'js> + 'js,
        F: IntoJsFunc<'js, P> + 'js,
    {
        let prototype = match crate::Class::<C>::prototype(&ctx)? {
            Some(prototype) => prototype,
            None => Object::new(ctx)?,
        };
        let constructor = Constructor::new_prototype(ctx, prototype, f)?;
        constructor.set_name(C::NAME)?;
        Ok(constructor)
    }

    /// A constructor with this `prototype`. `f` gets the arguments and returns the
    /// object, which should have the same prototype.
    pub fn new_prototype<F, P>(ctx: Ctx<'js>, prototype: Object<'js>, f: F) -> Result<Self>
    where
        F: IntoJsFunc<'js, P> + 'js,
    {
        let constructor = Function::create(ctx, "", true, ConstructorFn(f))?;
        let key = |name| crate::Atom::from_predefined(ctx, name);
        constructor.define_value(&key(PredefinedAtom::Prototype)?, &prototype, 0)?;
        prototype.define_value(
            &key(PredefinedAtom::Constructor)?,
            &constructor,
            property::WRITABLE | property::CONFIGURABLE,
        )?;
        Ok(Constructor(constructor))
    }
}

impl core::fmt::Debug for Function<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.as_value().fmt(f)
    }
}
impl core::fmt::Debug for Constructor<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.as_value().fmt(f)
    }
}
