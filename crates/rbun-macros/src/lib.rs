//! The macros of [`rbun`](https://docs.rs/rbun), which exports them. Use them
//! through that crate.

mod class;
mod derive;
mod methods;

use proc_macro::TokenStream;
use syn::{DeriveInput, ItemImpl, ItemStruct, parse_macro_input};

/// Makes a struct a JavaScript class. The struct also needs `Trace` and
/// `JsLifetime`, which can be derived, and [`macro@methods`].
///
/// ```ignore
/// use rbun::{Class, Ctx, Function};
///
/// #[rbun::class]
/// #[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
/// struct Counter<'js> {
///     count: i64,
///     on_change: Option<Function<'js>>,
/// }
///
/// #[rbun::methods(rename_all = "camelCase")]
/// impl<'js> Counter<'js> {
///     #[qjs(constructor)]
///     fn new(count: rbun::Opt<i64>) -> Self {
///         Counter { count: count.unwrap_or(0), on_change: None }
///     }
///
///     fn increment_by(&mut self, by: i64) -> i64 {
///         self.count += by;
///         self.count
///     }
///
///     #[qjs(get)]
///     fn count(&self) -> i64 {
///         self.count
///     }
///     #[qjs(set, rename = "count")]
///     fn set_count(&mut self, count: i64) {
///         self.count = count;
///     }
///
///     #[qjs(static)]
///     fn zero() -> Self {
///         Counter { count: 0, on_change: None }
///     }
/// }
///
/// Class::<Counter>::define(&ctx.globals())?;
/// ```
///
/// Options:
/// - `rename = "Name"`: the name in JavaScript, instead of that of the struct.
/// - `frozen`: instances can only be borrowed immutably.
#[proc_macro_attribute]
pub fn class(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemStruct);
    class::expand(attr.into(), item).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Gives a [`macro@class`] its constructor, methods and accessors: all functions in
/// the `impl` block.
///
/// Parameters and results convert as for `rbun::Function::new`: a parameter can be a
/// `Ctx`, `Opt`, `Rest` and so on. If a type needs the lifetime of the context, call
/// that `'js`. Methods take `&self`, or `&mut self` for a class that is not
/// `frozen`. The instance is borrowed during the call, and a call that would borrow
/// it in conflict with that throws.
///
/// `rename_all = "camelCase"` changes the names of all functions that have no
/// `rename`. It can also be `PascalCase`, `snake_case` or `SCREAMING_SNAKE_CASE`.
///
/// Options of a function, in `#[qjs(..)]`:
/// - `constructor`: `new Class(..)` calls it. It returns the struct, or a `Result`.
/// - `static`: a property of the constructor. So is a function without `self`.
/// - `get`, `set`: an accessor. The two with the same name in JavaScript belong
///   together. With `enumerable`, it shows up in `for..in` loops.
/// - `rename = "name"`, or an expression such as `PredefinedAtom::SymbolIterator`.
/// - `skip`: not for JavaScript.
#[proc_macro_attribute]
pub fn methods(attr: TokenStream, item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as ItemImpl);
    methods::expand(attr.into(), item).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Tells the garbage collector about the JavaScript values in the fields of a struct
/// or enum. Every field has to implement `Trace`. For one that does not, because it
/// has nothing to do with JavaScript, there is `#[qjs(skip_trace)]`. That is always
/// safe, but if there are values in such a field, a cycle through them is never
/// collected.
#[proc_macro_derive(Trace, attributes(qjs))]
pub fn derive_trace(item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as DeriveInput);
    derive::trace(&item).unwrap_or_else(syn::Error::into_compile_error).into()
}

/// Implements `JsLifetime`, for a type with one lifetime, that of the context, or
/// with none. Type parameters have to be `'static`.
#[proc_macro_derive(JsLifetime)]
pub fn derive_js_lifetime(item: TokenStream) -> TokenStream {
    let item = parse_macro_input!(item as DeriveInput);
    derive::js_lifetime(&item).unwrap_or_else(syn::Error::into_compile_error).into()
}
