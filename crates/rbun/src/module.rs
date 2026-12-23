//! ES modules.
//!
//! Bun loads and links every module, so a module declared from Rust can import
//! files, packages and `node:*`, and a file can import what Rust has declared. The
//! declared ones are in a registry of the runtime, which Bun asks through a plugin.
//! Their names are what script imports them by, in any module.
//!
//! See [`crate::loader`] for modules that are only made when script asks for them.

use core::cell::RefCell;
use core::marker::PhantomData;
use std::collections::HashMap;
use std::ffi::CStr;
use std::rc::Rc;

use smallvec::SmallVec;

use crate::ctx::{Ctx, change_lifetime};
use crate::error::{Error, Result};
use crate::ffi::{self, BunEmbedBytes, RawGlobal, RawValue};
use crate::function::{Function, call_host};
use crate::object::Filter;
use crate::runtime::current;
use crate::utils::{FastHasher, format_error};
use crate::value::{FromJs, IntoJs, Object, Promise, Value};

/// The state of a [`Module`] that is declared, and not evaluated yet.
pub struct Declared;
/// The state of a [`Module`] whose evaluation has started.
pub struct Evaluated;

type Evaluate = for<'js> fn(&Ctx<'js>, &Exports<'js>) -> Result<()>;

enum ModuleSource {
    /// Source, which Bun transpiles.
    Source { contents: Rc<str>, loader: SourceLoader },
    /// A [`ModuleDef`] that nothing has imported yet.
    Def { evaluate: Evaluate, declared: Rc<[String]> },
    /// What it exports.
    Exports(Object<'static>),
}

struct ModuleEntry {
    source: ModuleSource,
    /// Its `import.meta`, or what goes on that once there is one.
    meta: Option<Object<'static>>,
}

#[derive(Default)]
pub(crate) struct ModuleRegistry {
    entries: HashMap<Rc<str>, ModuleEntry, FastHasher>,
    /// How often a module was declared or evicted.
    changes: usize,
    evals: usize,
}

/// Bun's keys for the modules in the registry start with this.
const NAMESPACE: &str = "rbun:";

/// Store a value in the runtime, which outlives it.
fn store<'js>(object: Object<'js>) -> Object<'static> {
    // SAFETY: the same type but for the lifetime. The runtime is never freed.
    unsafe { change_lifetime(object) }
}

/// The value that [`store`] was given, or another handle to it.
fn stored<'js>(_ctx: &Ctx<'js>, object: Object<'static>) -> Object<'js> {
    // SAFETY: the same type but for the lifetime, and of the runtime of `_ctx`.
    unsafe { change_lifetime(object) }
}

// ─── Module ──────────────────────────────────────────────────────────────

/// A module that was declared from Rust.
pub struct Module<'js, T = Declared> {
    ctx: Ctx<'js>,
    name: Rc<str>,
    /// The source, and [`ModuleRegistry::changes`] when it was declared. Until that goes
    /// up, the registry does not have to be asked what the module is.
    source: Option<(Rc<str>, SourceLoader, usize)>,
    /// Known already if the module was done when `eval` returned.
    namespace: Option<Object<'js>>,
    state: PhantomData<T>,
}

impl<'js, T> Module<'js, T> {
    fn new(ctx: Ctx<'js>, name: Rc<str>) -> Self {
        Module { ctx, name, source: None, namespace: None, state: PhantomData }
    }

    pub fn ctx(&self) -> &Ctx<'js> {
        &self.ctx
    }

    pub fn name<N: FromJs<'js>>(&self) -> Result<N> {
        N::from_js(&self.ctx, self.ctx.string(&self.name)?)
    }

    pub fn name_str(&self) -> &str {
        &self.name
    }

    /// The module's `import.meta`. What is set on it before the module is evaluated
    /// is there for the module to see.
    ///
    /// Modules that use `import.meta` have one, and the object that this returns
    /// before the module is loaded is a stand-in, from which the properties are
    /// copied. So get it again rather than keep it.
    pub fn meta(&self) -> Result<Object<'js>> {
        let find = || self.ctx.inner.modules.borrow().entries.get(&self.name).map(|entry| entry.meta.clone());
        if let Some(meta) = find().ok_or_else(|| Error::new_loading_message(&*self.name, "it was evicted"))? {
            return Ok(stored(&self.ctx, meta));
        }
        let meta = Object::new(self.ctx)?;
        if let Some(entry) = self.ctx.inner.modules.borrow_mut().entries.get_mut(&self.name) {
            entry.meta = Some(store(meta.clone()));
        }
        Ok(meta)
    }
}

impl<'js> Module<'js, Declared> {
    /// Declare a module from source. The extension of the name tells Bun what it
    /// is: `.ts`, `.tsx`, `.jsx`, `.json` and so on, or else JavaScript.
    ///
    /// Bun's transpiler does not touch JavaScript that has nothing for it to do and imports
    /// nothing, so the text of its functions is that of the source.
    ///
    /// Declaring a name again replaces the module for the imports that come after.
    pub fn declare<N: Into<Vec<u8>>, S: Into<Vec<u8>>>(ctx: Ctx<'js>, name: N, source: S) -> Result<Self> {
        let name: Rc<str> = String::from_utf8(name.into())?.into();
        let contents: Rc<str> = String::from_utf8(source.into())?.into();
        let loader = loader_for(&name);
        let changes = register(ctx, &name, ModuleSource::Source { contents: contents.clone(), loader });
        Ok(Module { source: Some((contents, loader, changes)), ..Module::new(ctx, name) })
    }

    /// Declare a module written in Rust. It is evaluated when something imports it.
    pub fn declare_def<D: ModuleDef, N: Into<Vec<u8>>>(ctx: Ctx<'js>, name: N) -> Result<Self> {
        let name: Rc<str> = String::from_utf8(name.into())?.into();
        let declarations = Declarations { names: RefCell::default(), lifetime: PhantomData };
        D::declare(&declarations)?;
        let declared = declarations.names.into_inner().into();
        register(ctx, &name, ModuleSource::Def { evaluate: D::evaluate, declared });
        Ok(Module::new(ctx, name))
    }

    /// Evaluate the module. The promise is for its namespace.
    pub fn eval(self) -> Result<(Module<'js, Evaluated>, Promise<'js>)> {
        let source = {
            let modules = self.ctx.inner.modules.borrow();
            match self.source {
                Some((contents, loader, changes)) if changes == modules.changes => Some((contents, loader)),
                _ => match modules.entries.get(&self.name).map(|entry| &entry.source) {
                    Some(ModuleSource::Source { contents, loader }) => Some((contents.clone(), *loader)),
                    _ => None,
                },
            }
        };
        let (promise, namespace) = match source {
            // `bun:test` can put a mock in the place of any module.
            Some((contents, loader)) if !self.ctx.inner.test_mode => import_source(&self.ctx, &self.name, &contents, loader)?,
            _ => (Module::import(&self.ctx, &self.name)?, None),
        };
        Ok((Module { namespace, ..Module::new(self.ctx, self.name) }, promise))
    }
}

impl<'js> Module<'js, Evaluated> {
    /// The namespace: an object with the exports. This runs the event loop until the
    /// module is evaluated, as [`Promise::finish`] does.
    pub fn namespace(&self) -> Result<Object<'js>> {
        if let Some(namespace) = &self.namespace {
            return Ok(namespace.clone());
        }
        let ctx = self.ctx;
        let key = key_of(&self.name);
        // SAFETY: a live context, and a key that the call copies. What it returns is
        // an object or zero.
        let raw = unsafe { ffi::bun_embed_module_namespace(ctx.host(), key.as_ptr(), key.len()) };
        if raw != 0 {
            // SAFETY: the object that the call returned just now.
            return Ok(Object(unsafe { Value::from_raw(ctx, raw) }));
        }
        Module::import(&ctx, &self.name)?.finish()
    }

    /// One of the exports. See [`namespace`](Self::namespace).
    pub fn get<N: AsRef<str>, V: FromJs<'js>>(&self, name: N) -> Result<V> {
        match &self.namespace {
            Some(namespace) => namespace.get(name.as_ref()),
            None => self.namespace()?.get(name.as_ref()),
        }
    }
}

impl<'js> Module<'js> {
    /// `import(specifier)`: a promise for the namespace of a module. That is any
    /// module, and not only one that was declared from Rust. A relative path starts
    /// from [`Ctx::cwd`].
    pub fn import<S: AsRef<str>>(ctx: &Ctx<'js>, specifier: S) -> Result<Promise<'js>> {
        ctx.helper("import")?.call((specifier.as_ref(),))
    }

    /// Declare and evaluate a module from source.
    pub fn evaluate<N: Into<Vec<u8>>, S: Into<Vec<u8>>>(ctx: Ctx<'js>, name: N, source: S) -> Result<Promise<'js>> {
        Ok(Module::declare(ctx, name, source)?.eval()?.1)
    }

    /// Declare and evaluate a [`ModuleDef`].
    pub fn evaluate_def<D: ModuleDef, N: Into<Vec<u8>>>(ctx: Ctx<'js>, name: N) -> Result<Promise<'js>> {
        Ok(Module::declare_def::<D, _>(ctx, name)?.eval()?.1)
    }

    /// Evaluate a module that nothing else can import, and forget it afterwards.
    pub(crate) fn evaluate_once(ctx: Ctx<'js>, source: String) -> Result<Promise<'js>> {
        let name = {
            let mut modules = ctx.inner.modules.borrow_mut();
            modules.evals += 1;
            format!("[rbun-eval-{}].js", modules.evals)
        };
        register(ctx, &name.as_str().into(), ModuleSource::Source { contents: source.into(), loader: JS });
        ctx.helper("importOnce")?.call((name,))
    }
}

/// Bun's key for a module in the registry.
fn key_of(name: &str) -> SmallVec<[u8; 64]> {
    let mut key = SmallVec::from_slice(NAMESPACE.as_bytes());
    key.extend_from_slice(name.as_bytes());
    key
}

/// Import a module that was declared from source, without the plugin: Rust knows what
/// it is, so nothing has to be resolved. With the namespace, if the module is evaluated
/// already.
fn import_source<'js>(ctx: &Ctx<'js>, name: &str, contents: &str, loader: SourceLoader) -> Result<(Promise<'js>, Option<Object<'js>>)> {
    let key = key_of(name);
    let mut namespace = 0;
    // SAFETY: a live context, and strings that live during the call.
    let promise = ctx.check_script(|exception| unsafe {
        ffi::bun_embed_module_import(
            ctx.host(),
            key.as_ptr(),
            key.len(),
            contents.as_ptr(),
            contents.len(),
            loader.number,
            &mut namespace,
            exception,
        )
    })?;
    // SAFETY: an object that the call returned just now.
    let namespace = (namespace != 0).then(|| Object(unsafe { Value::from_raw(*ctx, namespace) }));
    Ok((Promise::from_value(promise)?, namespace))
}

/// What Bun should read a module as.
#[derive(Clone, Copy)]
struct SourceLoader {
    /// For a plugin.
    name: &'static str,
    /// `BunLoaderType` in Bun's `headers-handwritten.h`.
    number: u8,
}

const JS: SourceLoader = SourceLoader { name: "js", number: 2 };

/// What Bun should read a module of this name as.
fn loader_for(name: &str) -> SourceLoader {
    // `./a.ts?raw` is TypeScript. An absolute path may have a `#` or `?` in it, and
    // then what follows is hardly an extension.
    let path = name.split(['?', '#']).next().unwrap_or(name);
    let (name, number) = match path.rsplit_once('.').map_or("", |(_, extension)| extension) {
        "ts" | "mts" | "cts" => ("ts", 3),
        "tsx" => ("tsx", 4),
        "jsx" => ("jsx", 1),
        "json" => ("json", 7),
        "jsonc" => ("jsonc", 8),
        "json5" => ("json5", 20),
        "toml" => ("toml", 9),
        "yaml" | "yml" => ("yaml", 19),
        "txt" => ("text", 14),
        _ => return JS,
    };
    SourceLoader { name, number }
}

/// Returns [`ModuleRegistry::changes`].
fn register(ctx: Ctx<'_>, name: &Rc<str>, source: ModuleSource) -> usize {
    let (changes, previous) = {
        let mut modules = ctx.inner.modules.borrow_mut();
        modules.changes += 1;
        (modules.changes, modules.entries.insert(name.clone(), ModuleEntry { source, meta: None }))
    };
    if previous.is_some() {
        // So that the next import loads the new one.
        forget(ctx, &key_of(name));
    }
    changes
}

/// Have Bun load the module with this key again when it is next imported.
fn forget(ctx: Ctx<'_>, key: &[u8]) {
    // SAFETY: the runtime's VM, on its thread. The call reads the key.
    unsafe { ffi::bun_embed_vm_delete_module_registry_entry(ctx.inner.vm, BunEmbedBytes::new(key)) };
}

/// See [`Ctx::evict_module`].
pub(crate) fn evict(ctx: Ctx<'_>, name: &str) {
    let removed = {
        let mut modules = ctx.inner.modules.borrow_mut();
        modules.changes += 1;
        modules.entries.remove(name)
    };
    if removed.is_some() {
        forget(ctx, &key_of(name));
    }
    // The key of a file is its path.
    forget(ctx, name.as_bytes());
}

// ─── ModuleDef ───────────────────────────────────────────────────────────

/// A module written in Rust.
pub trait ModuleDef {
    /// Tell the names of the exports.
    fn declare(declare: &Declarations<'_>) -> Result<()>;
    /// Give each of them a value.
    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> Result<()>;
}

/// The names that a [`ModuleDef`] exports.
pub struct Declarations<'a> {
    names: RefCell<Vec<String>>,
    lifetime: PhantomData<&'a ()>,
}

impl Declarations<'_> {
    pub fn declare<N: Into<Vec<u8>>>(&self, name: N) -> Result<&Self> {
        let name = String::from_utf8(name.into())?;
        let mut names = self.names.borrow_mut();
        if names.contains(&name) {
            return Err(Error::DuplicateExports);
        }
        names.push(name);
        Ok(self)
    }

    pub fn declare_c_str(&self, name: &CStr) -> Result<&Self> {
        self.declare(name.to_str()?)
    }
}

/// The exports of a [`ModuleDef`].
pub struct Exports<'js> {
    object: Object<'js>,
    declared: Rc<[String]>,
}

impl<'js> Exports<'js> {
    /// Give an export its value. If the definition has declared names, this must be
    /// one of them.
    pub fn export<N: AsRef<str>, T: IntoJs<'js>>(&self, name: N, value: T) -> Result<&Self> {
        let name = name.as_ref();
        if !self.declared.is_empty() && !self.declared.iter().any(|declared| declared == name) {
            return Err(Error::new_into_js_message("export", "module", format!("`{name}` was not declared")));
        }
        self.object.set(name, value)?;
        Ok(self)
    }

    pub fn export_c_str<T: IntoJs<'js>>(&self, name: &CStr, value: T) -> Result<&Self> {
        self.export(name.to_str()?, value)
    }

    /// The object that has the exports as its properties.
    pub fn object(&self) -> &Object<'js> {
        &self.object
    }
}

// ─── What Bun calls ──────────────────────────────────────────────────────

/// Have Bun ask Rust for modules, as plugins that script passes to `Bun.plugin` are.
pub(crate) fn set_hooks<'js>(ctx: Ctx<'js>) -> Result<()> {
    let on_resolve = Function::new_named(ctx, "onResolve", |ctx: Ctx<'js>, import: Object<'js>| -> Result<_> {
        let importer: String = import.get("importer")?;
        let Some(name) = resolve(&ctx, importer_name(&importer), import.get("path")?)? else { return Ok(None) };
        let answer = Object::new(ctx)?;
        answer.set("path", name)?;
        answer.set("namespace", NAMESPACE.trim_end_matches(':'))?;
        Ok(Some(answer))
    })?;
    let on_load = Function::new_named(ctx, "onLoad", |ctx: Ctx<'js>, module: Object<'js>| load(ctx, module.get("path")?))?;
    let namespace = NAMESPACE.trim_end_matches(':');
    // SAFETY: a live context and functions, which the call keeps alive.
    unsafe {
        ffi::bun_embed_module_set_hooks(ctx.host(), on_resolve.raw(), on_load.raw(), namespace.as_ptr(), namespace.len());
    }
    Ok(())
}

/// The name of the module that Bun calls `importer`, or "" for an import made from Rust.
fn importer_name(importer: &str) -> &str {
    let script = importer.strip_suffix("].js").and_then(|importer| importer.rsplit_once("[rbun-"));
    let is_of_rust = script.is_some_and(|(_, script)| {
        let number = script.strip_prefix("eval-");
        matches!(script, "host" | "eval")
            || number.is_some_and(|number| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit()))
    });
    if is_of_rust { "" } else { importer.strip_prefix(NAMESPACE).unwrap_or(importer) }
}

/// The name of a module in the registry, or `None` to let Bun resolve it.
fn resolve<'js>(ctx: &Ctx<'js>, importer: &str, specifier: String) -> Result<Option<String>> {
    let inner = ctx.inner;
    let is_declared = |name: &str| inner.modules.borrow().entries.contains_key(name);
    if is_declared(&specifier) {
        return Ok(Some(specifier));
    }
    let answer = (|| {
        // A resolver or loader that imports something itself gets here again. That
        // import is for Bun.
        let Ok(mut resolver) = inner.resolver.try_borrow_mut() else { return Ok(None) };
        let Some(resolver) = resolver.as_mut() else { return Ok(None) };
        let name = resolver.resolve(ctx, importer, &specifier)?;
        if is_declared(&name) {
            return Ok(Some(name));
        }
        // Resolvers that accept every name are common, so ask the loader before
        // keeping the name from Bun.
        let Ok(mut loader) = inner.loader.try_borrow_mut() else { return Ok(None) };
        let Some(loader) = loader.as_mut() else { return Ok(None) };
        loader.load(ctx, &name).map(|module| Some(module.name.to_string()))
    })();
    if inner.debug {
        match &answer {
            Ok(Some(name)) => eprintln!("[rbun] {specifier:?} from {importer:?} is the module {name:?}"),
            Ok(None) => eprintln!("[rbun] {specifier:?} from {importer:?} is for Bun"),
            Err(Error::Exception) => eprintln!("[rbun] {specifier:?} from {importer:?} threw an exception"),
            Err(error) => eprintln!("[rbun] {specifier:?} from {importer:?} is for Bun: {error}"),
        }
    }
    match answer {
        Err(Error::Resolving { .. } | Error::Loading { .. }) => Ok(None),
        answer => answer,
    }
}

/// What an `onLoad` of a plugin returns for a module in the registry.
fn load<'js>(ctx: Ctx<'js>, name: String) -> Result<Object<'js>> {
    enum Load<'js> {
        Source(Rc<str>, &'static str),
        Def(Evaluate, Rc<[String]>),
        Exports(Object<'js>),
    }
    let load = match ctx.inner.modules.borrow().entries.get(name.as_str()).map(|entry| &entry.source) {
        Some(ModuleSource::Source { contents, loader }) => Load::Source(contents.clone(), loader.name),
        Some(ModuleSource::Def { evaluate, declared }) => Load::Def(*evaluate, declared.clone()),
        Some(ModuleSource::Exports(exports)) => Load::Exports(stored(&ctx, exports.clone())),
        None => return Err(Error::new_loading_message(name, "no such module is declared")),
    };
    let result = Object::new(ctx)?;
    let exports = match load {
        Load::Source(contents, loader) => {
            result.set("contents", &*contents)?;
            result.set("loader", loader)?;
            return Ok(result);
        }
        Load::Exports(exports) => exports,
        Load::Def(evaluate, declared) => {
            let exports = Exports { object: Object::new(ctx)?, declared: declared.clone() };
            evaluate(&ctx, &exports)?;
            // Unless `evaluate` has declared the name anew.
            if let Some(entry) = ctx.inner.modules.borrow_mut().entries.get_mut(name.as_str())
                && matches!(&entry.source, ModuleSource::Def { declared: current, .. } if Rc::ptr_eq(current, &declared))
            {
                entry.source = ModuleSource::Exports(store(exports.object.clone()));
            }
            exports.object
        }
    };
    result.set("exports", exports)?;
    result.set("loader", "object")?;
    Ok(result)
}

/// Bun calls this with each new `import.meta`, on any thread that runs script.
pub(crate) unsafe extern "C" fn import_meta_callback(_global: RawGlobal, key: RawValue, meta: RawValue) {
    // Bun runs `new Worker()` on a thread of its own, without an rbun runtime.
    let Some(inner) = current() else { return };
    call_host(inner, |ctx| {
        // SAFETY: Bun keeps both alive during the call.
        let (key, meta) = unsafe { (Value::from_raw(ctx, key), Value::from_raw(ctx, meta)) };
        let Ok(meta) = meta.try_into_object() else { return };
        if let Err(error) = declared_meta(&ctx, &key, &meta) {
            eprintln!("rbun: could not set up import.meta: {}", format_error(&ctx, error));
        }
        let hook = inner.import_meta_hook.borrow().clone();
        if let Some(hook) = hook {
            hook(ctx, key, meta);
        }
    });
}

/// Make the real `import.meta` of a declared module the one that [`Module::meta`]
/// returns, with what was set on that so far.
fn declared_meta<'js>(ctx: &Ctx<'js>, key: &Value<'js>, meta: &Object<'js>) -> Result<()> {
    let Some(key) = key.as_string() else { return Ok(()) };
    let key = key.to_string()?;
    let Some(name) = key.strip_prefix(NAMESPACE) else { return Ok(()) };
    let stand_in = match ctx.inner.modules.borrow_mut().entries.get_mut(name) {
        Some(entry) => entry.meta.replace(store(meta.clone())),
        None => return Ok(()),
    };
    let Some(stand_in) = stand_in.map(|object| stored(ctx, object)) else { return Ok(()) };
    for property in stand_in.own_props::<Value<'js>, Value<'js>>(Filter::default()) {
        let (key, value) = property?;
        meta.set(key, value)?;
    }
    Ok(())
}
