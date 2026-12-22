//! [`Error`], and the exceptions that script throws.
//!
//! As in rquickjs, an [`Error`] does not contain what script threw, because it
//! has no `'js` lifetime. [`Error::Exception`] means that an exception is pending
//! on the runtime. [`Ctx::catch`] takes it, and so does
//! [`catch`](CatchResultExt::catch) on a result, which gives a [`CaughtError`].

use core::fmt;

use crate::ctx::Ctx;
use crate::value::{FromJs, IntoJs, Object, Value};

/// Why a Rust value that script can reach could not be borrowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BorrowError {
    AlreadyBorrowed,
    AlreadyUsed,
    /// The instance is being freed, together with the one that refers to it.
    Freed,
}

impl fmt::Display for BorrowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            BorrowError::AlreadyBorrowed => "can't borrow a value as it is already borrowed",
            BorrowError::AlreadyUsed => "tried to use a value, which can only be used once, again.",
            BorrowError::Freed => "can't borrow a value that is being freed",
        })
    }
}

impl std::error::Error for BorrowError {}

/// Why an `ArrayBuffer` or typed array could not be read as a slice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsSliceError {
    /// It was detached, for example by a transfer to a worker.
    Detached,
    /// Its start or length is not a multiple of the size of an item.
    InvalidAlignment,
}

impl fmt::Display for AsSliceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            AsSliceError::Detached => "the buffer is detached",
            AsSliceError::InvalidAlignment => "the buffer does not hold a whole number of aligned items",
        })
    }
}

impl std::error::Error for AsSliceError {}

/// The classes of errors that JavaScript has a constructor for. The order is that
/// of `bun_embed_error_create`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(i32)]
pub(crate) enum ErrorKind {
    Error = 0,
    Type,
    Range,
    Reference,
    Syntax,
}

/// Everything that can go wrong.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Script threw something, which is pending. [`Ctx::catch`] takes it.
    Exception,
    /// A value could not be converted from JavaScript.
    FromJs { from: &'static str, to: &'static str, message: Option<String> },
    /// A value could not be converted to JavaScript.
    IntoJs { from: &'static str, to: &'static str, message: Option<String> },
    /// Script called a Rust function without an argument that it needs.
    NumArgs { min: usize, max: Option<usize>, given: usize },
    /// Script called a Rust function with more arguments than it takes, and the
    /// function has an [`Exhaustive`](crate::Exhaustive) parameter.
    TooManyArgs,
    /// A [`Resolver`](crate::Resolver) does not know a module.
    Resolving { base: String, name: String, message: Option<String> },
    /// A [`Loader`](crate::Loader) could not load a module.
    Loading { name: String, message: Option<String> },
    /// A [`ModuleDef`](crate::ModuleDef) declared an export twice.
    DuplicateExports,
    /// A class instance is borrowed already.
    ClassBorrow(BorrowError),
    /// A [`MutFn`](crate::MutFn) called itself, or a [`OnceFn`](crate::OnceFn) was
    /// called twice.
    FunctionBorrow(BorrowError),
    /// User data is in use.
    UserDataBorrow,
    /// A [`Persistent`](crate::Persistent) belongs to another runtime.
    UnrelatedRuntime,
    /// An `ArrayBuffer` or typed array could not be read as a slice.
    AsSlice(AsSliceError),
    /// A promise that Rust waits for cannot settle: nothing is left in the event
    /// loop, or the wait is inside a function that script called.
    WouldBlock,
    /// Bun could not start, or could not run what it was given.
    Init(String),
    InvalidString(std::ffi::NulError),
    Utf8(core::str::Utf8Error),
    Io(std::io::Error),
    Json(serde_json::Error),
    /// Something without an error of its own.
    Unknown,
}

pub type Result<T> = core::result::Result<T, Error>;

impl Error {
    pub fn new_resolving(base: impl Into<String>, name: impl Into<String>) -> Self {
        Error::Resolving { base: base.into(), name: name.into(), message: None }
    }
    pub fn new_resolving_message(base: impl Into<String>, name: impl Into<String>, message: impl Into<String>) -> Self {
        Error::Resolving { base: base.into(), name: name.into(), message: Some(message.into()) }
    }
    pub fn new_loading(name: impl Into<String>) -> Self {
        Error::Loading { name: name.into(), message: None }
    }
    pub fn new_loading_message(name: impl Into<String>, message: impl Into<String>) -> Self {
        Error::Loading { name: name.into(), message: Some(message.into()) }
    }
    pub fn new_from_js(from: &'static str, to: &'static str) -> Self {
        Error::FromJs { from, to, message: None }
    }
    pub fn new_from_js_message(from: &'static str, to: &'static str, message: impl Into<String>) -> Self {
        Error::FromJs { from, to, message: Some(message.into()) }
    }
    pub fn new_into_js(from: &'static str, to: &'static str) -> Self {
        Error::IntoJs { from, to, message: None }
    }
    pub fn new_into_js_message(from: &'static str, to: &'static str, message: impl Into<String>) -> Self {
        Error::IntoJs { from, to, message: Some(message.into()) }
    }

    pub fn is_exception(&self) -> bool {
        matches!(self, Error::Exception)
    }
    pub fn is_from_js(&self) -> bool {
        matches!(self, Error::FromJs { .. })
    }
    pub fn is_resolving(&self) -> bool {
        matches!(self, Error::Resolving { .. })
    }
    pub fn is_loading(&self) -> bool {
        matches!(self, Error::Loading { .. })
    }

    /// The value to throw for this error: the pending exception for
    /// [`Error::Exception`], which it takes, and otherwise a new `Error`.
    pub fn into_value<'js>(self, ctx: &Ctx<'js>) -> Value<'js> {
        let kind = match self {
            Error::Exception => return ctx.catch(),
            Error::FromJs { .. } | Error::IntoJs { .. } | Error::NumArgs { .. } | Error::TooManyArgs => ErrorKind::Type,
            _ => ErrorKind::Error,
        };
        ctx.error_of(kind, &self.to_string())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Error::Exception => return f.write_str("Exception generated by JavaScript"),
            Error::FromJs { from, to, message } => {
                write!(f, "Error converting from js '{from}' into type '{to}'")?;
                message
            }
            Error::IntoJs { from, to, message } => {
                write!(f, "Error converting from '{from}' into js '{to}'")?;
                message
            }
            Error::Resolving { base, name, message } => {
                write!(f, "Error resolving module '{name}' from '{base}'")?;
                message
            }
            Error::Loading { name, message } => {
                write!(f, "Error loading module '{name}'")?;
                message
            }
            Error::NumArgs { min, max, given } => {
                let at_least = if *max == Some(*min) { "" } else { "at least " };
                let s = if *min == 1 { "" } else { "s" };
                return write!(f, "Error calling function: expected {at_least}{min} argument{s}, but got {given}");
            }
            Error::TooManyArgs => return f.write_str("Error calling function: too many arguments"),
            Error::DuplicateExports => return f.write_str("Tried to export a duplicate export name"),
            Error::ClassBorrow(error) => return write!(f, "Error borrowing class: {error}"),
            Error::FunctionBorrow(error) => return write!(f, "Error borrowing function: {error}"),
            Error::UserDataBorrow => return f.write_str("Error borrowing userdata: it is still in use"),
            Error::UnrelatedRuntime => return f.write_str("Restoring Persistent in an unrelated runtime"),
            Error::AsSlice(error) => return write!(f, "Could not convert buffer to slice: {error}"),
            Error::WouldBlock => {
                return f.write_str(
                    "the promise cannot settle while Rust waits for it: nothing is left in the event loop, \
                     or the wait is inside a function that JavaScript called",
                );
            }
            Error::Init(message) => return write!(f, "Bun failed: {message}"),
            Error::InvalidString(error) => return write!(f, "String contained internal null bytes: {error}"),
            Error::Utf8(error) => return write!(f, "Conversion from string failed: {error}"),
            Error::Io(error) => return write!(f, "IO Error: {error}"),
            Error::Json(error) => return write!(f, "JSON Error: {error}"),
            Error::Unknown => return f.write_str("Unknown error"),
        };
        match message {
            Some(message) => write!(f, ": {message}"),
            None => Ok(()),
        }
    }
}

impl std::error::Error for Error {
    /// What caused the error inside. That one is part of the message already.
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(error) => error.source(),
            Error::Json(error) => error.source(),
            _ => None,
        }
    }
}

macro_rules! error_from {
    ($($from:ty => $variant:ident),* $(,)?) => {$(
        impl From<$from> for Error {
            fn from(error: $from) -> Self {
                Error::$variant(error)
            }
        }
    )*};
}
error_from! {
    core::str::Utf8Error => Utf8,
    std::ffi::NulError => InvalidString,
    std::io::Error => Io,
    serde_json::Error => Json,
    BorrowError => ClassBorrow,
    AsSliceError => AsSlice,
}
impl From<std::string::FromUtf8Error> for Error {
    fn from(error: std::string::FromUtf8Error) -> Self {
        Error::Utf8(error.utf8_error())
    }
}

// ─── Exception ───────────────────────────────────────────────────────────

/// A JavaScript `Error`.
#[repr(transparent)]
#[derive(Clone)]
pub struct Exception<'js>(pub(crate) Object<'js>);

impl<'js> Exception<'js> {
    /// The object, if it is an `Error`.
    pub fn from_object(object: Object<'js>) -> Option<Self> {
        object.is_exception().then(|| Exception(object))
    }
    pub fn from_value(value: Value<'js>) -> Result<Self> {
        value.try_into_exception().map_err(|value| Error::new_from_js(value.type_name(), "exception"))
    }
    /// `new Error(message)`.
    pub fn from_message(ctx: Ctx<'js>, message: &str) -> Result<Self> {
        Exception::from_value(ctx.new_error(message))
    }

    pub fn as_value(&self) -> &Value<'js> {
        self.0.as_value()
    }
    pub fn into_value(self) -> Value<'js> {
        self.0.into_value()
    }
    pub fn as_object(&self) -> &Object<'js> {
        &self.0
    }
    pub fn into_object(self) -> Object<'js> {
        self.0
    }
    pub fn ctx(&self) -> &Ctx<'js> {
        self.0.ctx()
    }

    fn text(&self, key: &str) -> Option<String> {
        let value: Value<'js> = self.ctx().quietly(|| self.0.get(key))?;
        (!value.is_undefined_or_null()).then(|| value.to_string_lossy())
    }
    pub fn name(&self) -> Option<String> {
        self.text("name")
    }
    pub fn message(&self) -> Option<String> {
        self.text("message")
    }
    pub fn stack(&self) -> Option<String> {
        self.text("stack")
    }

    /// Throw `new Error(message)`: make it the pending exception, and return the
    /// error to return.
    pub fn throw_message(ctx: &Ctx<'js>, message: &str) -> Error {
        Exception::throw_kind(ctx, ErrorKind::Error, message)
    }
    /// Throw `new TypeError(message)`.
    pub fn throw_type(ctx: &Ctx<'js>, message: &str) -> Error {
        Exception::throw_kind(ctx, ErrorKind::Type, message)
    }
    /// Throw `new RangeError(message)`.
    pub fn throw_range(ctx: &Ctx<'js>, message: &str) -> Error {
        Exception::throw_kind(ctx, ErrorKind::Range, message)
    }
    /// Throw `new ReferenceError(message)`.
    pub fn throw_reference(ctx: &Ctx<'js>, message: &str) -> Error {
        Exception::throw_kind(ctx, ErrorKind::Reference, message)
    }
    /// Throw `new SyntaxError(message)`.
    pub fn throw_syntax(ctx: &Ctx<'js>, message: &str) -> Error {
        Exception::throw_kind(ctx, ErrorKind::Syntax, message)
    }
    pub(crate) fn throw_kind(ctx: &Ctx<'js>, kind: ErrorKind, message: &str) -> Error {
        ctx.throw(ctx.error_of(kind, message))
    }

    /// Throw this one.
    pub fn throw(self) -> Error {
        let ctx = *self.ctx();
        ctx.throw(self.into_value())
    }
}

impl<'js> FromJs<'js> for Exception<'js> {
    fn from_js(_ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Exception::from_value(value)
    }
}
impl<'js> IntoJs<'js> for Exception<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.into_value())
    }
}
impl<'js> AsRef<Value<'js>> for Exception<'js> {
    fn as_ref(&self) -> &Value<'js> {
        self.as_value()
    }
}

impl fmt::Debug for Exception<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Exception")
            .field("name", &self.name())
            .field("message", &self.message())
            .field("stack", &self.stack())
            .finish()
    }
}

/// `Name: message`, and below that the stack.
impl fmt::Display for Exception<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = |text: Option<String>| text.map(|text| text.trim().to_owned()).filter(|text| !text.is_empty());
        let (message, stack) = (text(self.message()), text(self.stack()));
        let name = || text(self.name()).unwrap_or_else(|| "Error".into());
        match (message, stack) {
            // Bun's stacks start with the message, but those of JavaScriptCore do not.
            (Some(message), Some(stack)) if stack.lines().next().is_some_and(|line| message.starts_with(line) || line.contains(first_line(&message))) => {
                f.write_str(&stack)
            }
            (Some(message), Some(stack)) => write!(f, "{}: {message}\n{stack}", name()),
            (Some(message), None) => write!(f, "{}: {message}", name()),
            (None, Some(stack)) if stack.starts_with(&name()) => f.write_str(&stack),
            (None, Some(stack)) => write!(f, "{}\n{stack}", name()),
            (None, None) => f.write_str(&self.as_value().to_string_lossy()),
        }
    }
}

fn first_line(text: &str) -> &str {
    text.lines().next().unwrap_or_default()
}

// ─── CaughtError ─────────────────────────────────────────────────────────

/// An [`Error`] together with what script threw, if that is what it was.
pub enum CaughtError<'js> {
    /// An error from Rust.
    Error(Error),
    /// Script threw an `Error`.
    Exception(Exception<'js>),
    /// Script threw something else.
    Value(Value<'js>),
}

impl<'js> CaughtError<'js> {
    /// Takes the pending exception if `error` is [`Error::Exception`].
    pub fn from_error(ctx: &Ctx<'js>, error: Error) -> Self {
        if !error.is_exception() {
            return CaughtError::Error(error);
        }
        match ctx.catch().try_into_exception() {
            Ok(exception) => CaughtError::Exception(exception),
            Err(value) => CaughtError::Value(value),
        }
    }

    pub fn is_exception(&self) -> bool {
        matches!(self, CaughtError::Exception(_))
    }

    /// Throw it again.
    pub fn throw(self, ctx: &Ctx<'js>) -> Error {
        match self {
            CaughtError::Error(error) => error,
            CaughtError::Exception(exception) => ctx.throw(exception.into_value()),
            CaughtError::Value(value) => ctx.throw(value),
        }
    }
}

impl fmt::Debug for CaughtError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaughtError::Error(error) => f.debug_tuple("Error").field(error).finish(),
            CaughtError::Exception(exception) => f.debug_tuple("Exception").field(exception).finish(),
            CaughtError::Value(value) => f.debug_tuple("Value").field(value).finish(),
        }
    }
}

impl fmt::Display for CaughtError<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CaughtError::Error(error) => error.fmt(f),
            CaughtError::Exception(exception) => exception.fmt(f),
            CaughtError::Value(value) => write!(f, "Exception generated by JavaScript: {}", value.to_string_lossy()),
        }
    }
}

impl std::error::Error for CaughtError<'_> {}

pub type CaughtResult<'js, T> = core::result::Result<T, CaughtError<'js>>;

/// `.catch(&ctx)` on a [`Result`].
pub trait CatchResultExt<'js, T> {
    /// Take the pending exception, if that is what the error is.
    fn catch(self, ctx: &Ctx<'js>) -> CaughtResult<'js, T>;
}

impl<'js, T> CatchResultExt<'js, T> for Result<T> {
    fn catch(self, ctx: &Ctx<'js>) -> CaughtResult<'js, T> {
        self.map_err(|error| CaughtError::from_error(ctx, error))
    }
}

/// `.throw(&ctx)` on a [`CaughtResult`].
pub trait ThrowResultExt<'js, T> {
    /// Undo [`CatchResultExt::catch`].
    fn throw(self, ctx: &Ctx<'js>) -> Result<T>;
}

impl<'js, T> ThrowResultExt<'js, T> for CaughtResult<'js, T> {
    fn throw(self, ctx: &Ctx<'js>) -> Result<T> {
        self.map_err(|error| error.throw(ctx))
    }
}
