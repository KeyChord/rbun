//! Rust iterators for script ([`Iterable`]) and iterators of script for Rust
//! ([`JsIterator`]).

use core::marker::PhantomData;

use crate::convert::Coerced;
use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::function::{Function, MutFn, This};
use crate::value::{FromJs, IntoJs, Object, Value};

/// A Rust iterator that script can go through once, with `for…of` or `[...it]`.
pub struct Iterable<I>(I);

impl<I: IntoIterator> From<I> for Iterable<I> {
    fn from(iter: I) -> Self {
        Iterable(iter)
    }
}

impl<'js, I> IntoJs<'js> for Iterable<I>
where
    I: IntoIterator + 'js,
    I::Item: IntoJs<'js>,
{
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        let mut iter = Some(self.0.into_iter());
        let next = MutFn::new(move |ctx: Ctx<'js>| -> Result<Object<'js>> {
            let result = Object::new(ctx)?;
            let item = iter.as_mut().and_then(Iterator::next);
            result.set("done", item.is_none())?;
            match item {
                Some(item) => result.set("value", item)?,
                // It may own a lot, and must not start over.
                None => iter = None,
            }
            Ok(result)
        });
        ctx.helper("makeIterable")?.call((Function::new_named(*ctx, "next", next)?,))
    }
}

/// An iterator of script, or what `value[Symbol.iterator]()` returns, with its
/// items converted to `T`. It ends after the first error.
pub struct JsIterator<'js, T = Value<'js>> {
    iterator: Object<'js>,
    next: Function<'js>,
    /// No more items: the iterator of script is finished, or an item failed.
    done: bool,
    /// The iterator of script is finished, so there is nothing to close.
    finished: bool,
    item: PhantomData<T>,
}

impl<'js, T> JsIterator<'js, T> {
    /// Convert the items to another type.
    pub fn typed<U: FromJs<'js>>(self) -> JsIterator<'js, U> {
        JsIterator { iterator: self.iterator, next: self.next, done: self.done, finished: self.finished, item: PhantomData }
    }

    pub fn as_object(&self) -> &Object<'js> {
        &self.iterator
    }

    /// Tell the iterator that nothing more is needed from it, as `break` in a
    /// `for…of` loop does: a generator runs its `finally` blocks. Dropping the
    /// iterator does not, because that must not run script.
    pub fn close(self) -> Result<()> {
        if self.finished {
            return Ok(());
        }
        match self.iterator.get::<_, Option<Function<'js>>>("return")? {
            Some(function) => function.call((This(&self.iterator),)),
            None => Ok(()),
        }
    }

    fn step(&mut self) -> Result<Option<Value<'js>>> {
        let result: Value<'js> = self.next.call((This(&self.iterator),))?;
        let result = result.try_into_object().map_err(|value| Error::new_from_js(value.type_name(), "iterator result"))?;
        let Coerced(done) = result.get("done")?;
        if done { Ok(None) } else { result.get("value").map(Some) }
    }
}

impl<'js, T: FromJs<'js>> FromJs<'js> for JsIterator<'js, T> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let iterator: Object<'js> = ctx.helper("getIterator")?.call((value,))?;
        let next = iterator.get("next")?;
        Ok(JsIterator { iterator, next, done: false, finished: false, item: PhantomData })
    }
}

impl<'js, T: FromJs<'js>> Iterator for JsIterator<'js, T> {
    type Item = Result<T>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let step = self.step();
        self.finished = !matches!(step, Ok(Some(_)));
        let item = step.and_then(|item| item.map(|item| item.get()).transpose()).transpose();
        self.done = !matches!(item, Some(Ok(_)));
        item
    }
}
