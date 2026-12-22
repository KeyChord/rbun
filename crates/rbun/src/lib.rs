//! Embed [Bun](https://bun.com) in Rust: JavaScriptCore, Bun's event loop, its module
//! loader with TypeScript and npm packages, and all of its APIs. The API is shaped
//! after [`rquickjs`](https://docs.rs/rquickjs).
//!
//! ```no_run
//! use rbun::{AsyncContext, AsyncRuntime, Module, Object, async_with};
//! # async fn run() -> rbun::Result<()> {
//! let runtime = AsyncRuntime::new()?;
//! let context = AsyncContext::full(&runtime).await?;
//! let port = async_with!(context => |ctx| {
//!     let module: Object = Module::import(&ctx, "./main.ts")?.into_future().await?;
//!     module.get::<_, u16>("port")
//! })
//! .await?;
//! # Ok(()) }
//! ```
//!
//! Bun is linked as `libbun_embed.dylib`, which this repository builds from Bun's
//! source with a few patches. The README tells how to get it.
//!
//! # How it differs from rquickjs
//!
//! - A thread has one VM with one global object, which lives as long as the process.
//!   Every [`Runtime`] and [`Context`] that is made on a thread refers to that one.
//! - Imports that Rust does not resolve go to Bun, which finds files, packages and
//!   its own modules. See [`loader`].
//! - [`async_with!`] runs Bun's event loop too. See [`async_rt`] for how that shares
//!   a thread with tokio.
//! - Values may be kept anywhere in Rust. Those in a class instance need [`Trace`], or
//!   a cycle through them is never collected.
//! - The messages of exceptions are those of JavaScriptCore.

#[doc(hidden)]
pub mod ffi;

pub mod array_buffer;
pub mod async_rt;
pub mod atom;
pub mod class;
pub mod convert;
mod ctx;
pub mod error;
pub mod function;
mod heap;
pub mod iterable;
pub mod loader;
pub mod module;
pub mod object;
pub mod persistent;
pub mod prelude;
pub mod runtime;
pub mod serde;
pub mod utils;
pub mod value;

/// Call this first in `main` of a program that uses rbun.
///
/// Bun runs some things, such as the host of a [`Bun.WebView`](https://bun.com/docs/runtime/webview)
/// on macOS, in a child process that it starts from the current executable, with a
/// mark in the environment. In such a child this does not return. In any other
/// process it does nothing.
pub fn run_internal_process_mode() {
    // SAFETY: takes no arguments, and checks what it inherited before it uses it.
    unsafe { ffi::bun_embed_run_internal_process_mode() }
}

/// `rquickjs::context`.
pub mod context {
    pub use crate::runtime::{Context, Ctx, EvalOptions};
}
/// `rquickjs::promise`.
pub mod promise {
    pub use crate::async_rt::{PromiseFuture, Promised};
    pub use crate::value::{Promise, PromiseState};
}
/// `rquickjs::typed_array`.
pub mod typed_array {
    pub use crate::array_buffer::{TypedArray, TypedArrayItem};
}

pub use array_buffer::{ArrayBuffer, TypedArray, TypedArrayItem};
pub use async_rt::{AsyncContext, AsyncRuntime, Drive, Idle, PromiseFuture, Promised};
pub use atom::{Atom, FromAtom, IntoAtom, PredefinedAtom};
pub use class::{Class, JsClass, PrototypeBuilder, Readable, Trace, Tracer, Writable};
pub use convert::{Coerced, FromIteratorJs, IteratorJs, Null, Undefined};
pub use error::{AsSliceError, BorrowError, CatchResultExt, CaughtError, CaughtResult, Error, Exception, Result, ThrowResultExt};
pub use function::{
    Args, Async, Exhaustive, FromParam, Func, IntoArg, IntoArgs, IntoJsFunc, MutFn, OnceFn, Opt, Params, Rest, This,
};
pub use iterable::{Iterable, JsIterator};
pub use loader::{Loader, Resolver};
pub use module::{Declarations, Evaluated, Exports, Module, ModuleDef};
pub use object::{Accessor, AsProperty, Filter, Property};
pub use persistent::Persistent;
pub use runtime::{
    Context, Ctx, ErrorHook, EvalOptions, EventLoopKeepAlive, ImportMetaHook, JsLifetime, Runtime, RuntimeOptions, TestResult,
    UserDataGuard,
};
pub use utils::{ResultExt, format_error};
pub use value::{Array, BigInt, Constructor, FromJs, Function, IntoJs, Object, Promise, PromiseState, String, Symbol, Type, Value};

#[cfg(feature = "macro")]
pub use rbun_macros::{class, methods};

/// The derive macros: `#[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]`.
#[cfg(feature = "macro")]
pub mod derive {
    pub use rbun_macros::{JsLifetime, Trace};
}
