//! Property keys. A key is a string, a symbol or an index. [`Object::get`] and the
//! like take anything that implements [`IntoAtom`].
//!
//! [`Object::get`]: crate::Object::get

use core::fmt;

use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::ffi::RawValue;
use crate::value::{FromJs, IntoJs, String as JsString, Symbol, Value};

/// A property key.
#[derive(Clone)]
pub struct Atom<'js>(pub(crate) Value<'js>);

impl<'js> Atom<'js> {
    pub fn from_str(ctx: Ctx<'js>, name: &str) -> Result<Self> {
        ctx.intern(name).map(Atom)
    }

    /// The key that `object[value]` uses.
    pub fn from_value(_ctx: Ctx<'js>, value: &Value<'js>) -> Result<Self> {
        if value.is_number() || value.is_string() || value.is_symbol() {
            return Ok(Atom(value.clone()));
        }
        value.coerce_to_string().map(|string| Atom(string.into_value()))
    }

    pub fn from_u32(ctx: Ctx<'js>, index: u32) -> Result<Self> {
        index.into_atom(&ctx)
    }

    pub fn from_predefined(ctx: Ctx<'js>, predefined: PredefinedAtom) -> Result<Self> {
        if predefined.is_symbol() {
            return Ok(Atom(ctx.well_known_symbol(predefined.as_str()).into_value()));
        }
        ctx.intern(predefined.as_str()).map(Atom)
    }

    pub fn ctx(&self) -> &Ctx<'js> {
        self.0.ctx()
    }
    pub fn is_symbol(&self) -> bool {
        self.0.is_symbol()
    }

    /// The key as a Rust string. For a symbol, that is `Symbol(description)`.
    #[allow(clippy::inherent_to_string)]
    pub fn to_string(&self) -> Result<std::string::String> {
        match self.0.as_symbol() {
            Some(symbol) => symbol.to_text(),
            None => self.0.coerce_to_string()?.to_string(),
        }
    }

    pub fn to_js_string(&self) -> Result<JsString<'js>> {
        match self.0.as_symbol() {
            Some(symbol) => JsString::from_str(*self.ctx(), &symbol.to_text()?),
            None => self.0.coerce_to_string(),
        }
    }

    pub(crate) fn raw(&self) -> RawValue {
        self.0.raw()
    }
    pub fn as_value(&self) -> &Value<'js> {
        &self.0
    }
    pub fn into_value(self) -> Value<'js> {
        self.0
    }
}

impl fmt::Debug for Atom<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Atom({:?})", self.0)
    }
}
impl PartialEq for Atom<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<'js> IntoJs<'js> for Atom<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.0)
    }
}
impl<'js> IntoJs<'js> for &Atom<'js> {
    fn into_js(self, _ctx: &Ctx<'js>) -> Result<Value<'js>> {
        Ok(self.0.clone())
    }
}
impl<'js> FromJs<'js> for Atom<'js> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        Atom::from_value(*ctx, &value)
    }
}

/// What can be a property key.
pub trait IntoAtom<'js> {
    fn into_atom(self, ctx: &Ctx<'js>) -> Result<Atom<'js>>;

    /// Call `use_key` with the bits of the key, which are good for one call into
    /// JavaScriptCore.
    #[doc(hidden)]
    #[inline]
    fn with_raw_key<R>(self, ctx: &Ctx<'js>, use_key: impl FnOnce(RawValue) -> R) -> Result<R>
    where
        Self: Sized,
    {
        self.into_atom(ctx).map(|key| use_key(key.raw()))
    }
}

macro_rules! into_atom {
    ($($t:ty: $this:ident, $ctx:ident => $atom:expr;)*) => {$(
        impl<'js> IntoAtom<'js> for $t {
            fn into_atom(self, $ctx: &Ctx<'js>) -> Result<Atom<'js>> {
                let $this = self;
                $atom
            }
        }
    )*};
}
into_atom! {
    Atom<'js>: this, _ctx => Ok(this);
    &Atom<'js>: this, _ctx => Ok(this.clone());
    Value<'js>: this, ctx => Atom::from_value(*ctx, &this);
    &Value<'js>: this, ctx => Atom::from_value(*ctx, this);
    Symbol<'js>: this, _ctx => Ok(Atom(this.into_value()));
    &Symbol<'js>: this, _ctx => Ok(Atom(this.as_value().clone()));
    JsString<'js>: this, _ctx => Ok(Atom(this.into_value()));
    &JsString<'js>: this, _ctx => Ok(Atom(this.as_value().clone()));
    std::string::String: this, ctx => Atom::from_str(*ctx, &this);
    &std::string::String: this, ctx => Atom::from_str(*ctx, this);
    std::borrow::Cow<'_, str>: this, ctx => Atom::from_str(*ctx, &this);
    &std::ffi::CStr: this, ctx => Atom::from_str(*ctx, &this.to_string_lossy());
    PredefinedAtom: this, ctx => Atom::from_predefined(*ctx, this);
    f64: this, ctx => Ok(Atom(Value::new_number(*ctx, this)));
}

impl<'js> IntoAtom<'js> for &str {
    fn into_atom(self, ctx: &Ctx<'js>) -> Result<Atom<'js>> {
        Atom::from_str(*ctx, self)
    }

    #[inline]
    fn with_raw_key<R>(self, ctx: &Ctx<'js>, use_key: impl FnOnce(RawValue) -> R) -> Result<R> {
        ctx.with_interned(self, use_key)
    }
}

macro_rules! into_atom_int {
    ($($t:ty)*) => {$(
        impl<'js> IntoAtom<'js> for $t {
            #[inline]
            fn into_atom(self, ctx: &Ctx<'js>) -> Result<Atom<'js>> {
                match i32::try_from(self) {
                    Ok(index) => Ok(Atom(Value::new_int(*ctx, index))),
                    // In digits, because not every wider integer is a number.
                    Err(_) => ctx.string(&self.to_string()).map(Atom),
                }
            }
        }
    )*};
}
into_atom_int!(i8 i16 i32 i64 isize u8 u16 u32 u64 usize);

/// What a property key converts to.
pub trait FromAtom<'js>: Sized {
    fn from_atom(atom: Atom<'js>) -> Result<Self>;
}

impl<'js> FromAtom<'js> for Atom<'js> {
    fn from_atom(atom: Atom<'js>) -> Result<Self> {
        Ok(atom)
    }
}
impl<'js> FromAtom<'js> for Value<'js> {
    fn from_atom(atom: Atom<'js>) -> Result<Self> {
        Ok(atom.0)
    }
}
impl<'js> FromAtom<'js> for std::string::String {
    fn from_atom(atom: Atom<'js>) -> Result<Self> {
        atom.to_string()
    }
}
impl<'js> FromAtom<'js> for JsString<'js> {
    fn from_atom(atom: Atom<'js>) -> Result<Self> {
        atom.to_js_string()
    }
}
impl<'js> FromAtom<'js> for Symbol<'js> {
    fn from_atom(atom: Atom<'js>) -> Result<Self> {
        Symbol::from_value(atom.0)
    }
}
macro_rules! from_atom_number {
    ($($t:ty)*) => {$(
        /// Object keys are strings, also the ones that are numbers.
        impl<'js> FromAtom<'js> for $t {
            fn from_atom(atom: Atom<'js>) -> Result<Self> {
                let Some(string) = atom.0.as_string() else {
                    return atom.0.get();
                };
                string.to_string()?.parse().map_err(|_| Error::new_from_js("string", stringify!($t)))
            }
        }
    )*};
}
from_atom_number!(i8 i16 i32 i64 isize u8 u16 u32 u64 usize f64);

/// Common property names, and the well-known symbols. The variants that
/// [`is_symbol`](Self::is_symbol) is true for stand for `Symbol.iterator` and so on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[allow(missing_docs)]
pub enum PredefinedAtom {
    Null, False, True, If, Else, Return, Var, This, Delete, Void, Typeof, New, In, Instanceof,
    Do, While, For, Break, Continue, Switch, Case, Default, Throw, Try, Catch, Finally,
    FunctionKw, Debugger, With, Class, Const, Enum, Export, Extends, Import, Super, Implements,
    Interface, Let, Package, Private, Protected, Public, Static, Yield, Await, Empty, Length,
    Message, Errors, Stack, Name, ToString, ToLocaleString, ValueOf, Eval, Prototype,
    Constructor, Configurable, Writable, Enumerable, Value, Get, Set, Of, Symbol, SymbolIterator,
    SymbolAsyncIterator, SymbolHasInstance, SymbolToPrimitive, SymbolToStringTag, Then, Resolve, Reject, Promise,
    Proxy, Revoke, Async, Exec, Groups, Status, Reason, GlobalThis, Done, Next, Values,
    Keys, Entries, Source, Flags, Global, Unicode, Raw, Callee, Caller, Arguments, Target,
    Apply, Call, Bind, Undefined, Object, Function, Array, Number, Boolean, String, Error,
    TypeError, RangeError, ReferenceError, SyntaxError, EvalError, URIError, InternalError,
    Map, Set_, WeakMap, WeakSet, JSON, Math, Reflect, Date, RegExp, BigInt, SymbolSpecies, SymbolMatch,
    SymbolMatchAll, SymbolReplace, SymbolSearch, SymbolSplit, SymbolIsConcatSpreadable, SymbolUnscopables,
}

impl PredefinedAtom {
    /// The name. For a symbol, what follows `Symbol.`.
    pub const fn as_str(self) -> &'static str {
        use PredefinedAtom::*;
        match self {
            Null => "null", False => "false", True => "true", If => "if", Else => "else", Return => "return",
            Var => "var", This => "this", Delete => "delete", Void => "void", Typeof => "typeof", New => "new",
            In => "in", Instanceof => "instanceof", Do => "do", While => "while", For => "for", Break => "break",
            Continue => "continue", Switch => "switch", Case => "case", Default => "default", Throw => "throw",
            Try => "try", Catch => "catch", Finally => "finally", FunctionKw => "function", Debugger => "debugger",
            With => "with", Class => "class", Const => "const", Enum => "enum", Export => "export",
            Extends => "extends", Import => "import", Super => "super", Implements => "implements",
            Interface => "interface", Let => "let", Package => "package", Private => "private",
            Protected => "protected", Public => "public", Static => "static", Yield => "yield", Await => "await",
            Empty => "", Length => "length", Message => "message", Errors => "errors", Stack => "stack",
            Name => "name", ToString => "toString", ToLocaleString => "toLocaleString", ValueOf => "valueOf",
            Eval => "eval", Prototype => "prototype", Constructor => "constructor", Configurable => "configurable",
            Writable => "writable", Enumerable => "enumerable", Value => "value", Get => "get", Set => "set",
            Of => "of", Symbol => "Symbol", SymbolIterator => "iterator", SymbolAsyncIterator => "asyncIterator",
            SymbolHasInstance => "hasInstance", SymbolToPrimitive => "toPrimitive", SymbolToStringTag => "toStringTag",
            Then => "then", Resolve => "resolve", Reject => "reject", Promise => "Promise", Proxy => "Proxy",
            Revoke => "revoke", Async => "async", Exec => "exec", Groups => "groups", Status => "status",
            Reason => "reason", GlobalThis => "globalThis", Done => "done", Next => "next", Values => "values",
            Keys => "keys", Entries => "entries", Source => "source", Flags => "flags", Global => "global",
            Unicode => "unicode", Raw => "raw", Callee => "callee", Caller => "caller", Arguments => "arguments",
            Target => "target", Apply => "apply", Call => "call", Bind => "bind", Undefined => "undefined",
            Object => "Object", Function => "Function", Array => "Array", Number => "Number", Boolean => "Boolean",
            String => "String", Error => "Error", TypeError => "TypeError", RangeError => "RangeError",
            ReferenceError => "ReferenceError", SyntaxError => "SyntaxError", EvalError => "EvalError",
            URIError => "URIError", InternalError => "InternalError", Map => "Map", Set_ => "Set",
            WeakMap => "WeakMap", WeakSet => "WeakSet", JSON => "JSON", Math => "Math", Reflect => "Reflect",
            Date => "Date", RegExp => "RegExp", BigInt => "BigInt", SymbolSpecies => "species", SymbolMatch => "match",
            SymbolMatchAll => "matchAll", SymbolReplace => "replace", SymbolSearch => "search", SymbolSplit => "split",
            SymbolIsConcatSpreadable => "isConcatSpreadable", SymbolUnscopables => "unscopables",
        }
    }

    /// Whether this is a well-known symbol rather than a string.
    pub const fn is_symbol(self) -> bool {
        use PredefinedAtom::*;
        matches!(self, SymbolIterator | SymbolAsyncIterator | SymbolHasInstance | SymbolToPrimitive | SymbolToStringTag | SymbolSpecies | SymbolMatch | SymbolMatchAll | SymbolReplace | SymbolSearch | SymbolSplit | SymbolIsConcatSpreadable | SymbolUnscopables)
    }
}
