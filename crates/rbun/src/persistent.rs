//! [`Persistent`]: a value without its `'js` lifetime.

use core::fmt;

use crate::ctx::{Ctx, change_lifetime};
use crate::error::{Error, Result};
use crate::heap::{Trace, Tracer};
use crate::runtime::{JsLifetime, RuntimeInner};
use crate::value::{FromJs, IntoJs, Value};

/// Keeps a value outside of the closure it came from, for example in a
/// thread-local or a struct, until [`restore`](Self::restore) gives it back.
///
/// `T` is the type of the value with `'static` in the place of `'js`:
/// `Persistent<Function<'static>>`.
#[derive(Clone)]
pub struct Persistent<T> {
    value: T,
    runtime: &'static RuntimeInner,
}

impl<T> Persistent<T> {
    pub fn save<'js, V>(ctx: &Ctx<'js>, value: V) -> Persistent<T>
    where
        V: JsLifetime<'js, Changed<'static> = T>,
    {
        // SAFETY: the same type up to its lifetime. The runtime is never freed, and
        // it is only safe to use the value again with a `Ctx`.
        Persistent { value: unsafe { change_lifetime(value) }, runtime: ctx.inner }
    }

    /// The value, for as long as `ctx` lives.
    pub fn restore<'js>(self, ctx: &Ctx<'js>) -> Result<T::Changed<'js>>
    where
        T: JsLifetime<'static>,
    {
        if !core::ptr::eq(self.runtime, ctx.inner) {
            return Err(Error::UnrelatedRuntime);
        }
        // SAFETY: as in `save`.
        Ok(unsafe { change_lifetime(self.value) })
    }
}

impl<T> fmt::Debug for Persistent<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Persistent(..)")
    }
}

impl<'js, T> IntoJs<'js> for Persistent<T>
where
    T: JsLifetime<'static>,
    T::Changed<'js>: IntoJs<'js>,
{
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        self.restore(ctx)?.into_js(ctx)
    }
}

impl<'js, T> FromJs<'js> for Persistent<T>
where
    T: JsLifetime<'static>,
    T::Changed<'js>: FromJs<'js> + JsLifetime<'js, Changed<'static> = T>,
{
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Ok(Persistent::save(ctx, <T::Changed<'js>>::from_js(ctx, value)?))
    }
}

// SAFETY: it passes on nothing, so its value is a root.
unsafe impl<'js, T> Trace<'js> for Persistent<T> {
    const TRACES: bool = false;
    fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
}
// SAFETY: its lifetime is `'static` already.
unsafe impl<'js, T: 'static> JsLifetime<'js> for Persistent<T> {
    type Changed<'to> = Persistent<T>;
}
