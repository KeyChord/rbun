//! Modules that Rust provides. [`Runtime::set_loader`](crate::Runtime::set_loader)
//! takes a [`Resolver`] and a [`Loader`].
//!
//! For each import, script or Rust, the runtime first looks among the modules that
//! were [declared](crate::Module::declare). Then it asks the resolver for a name,
//! and the loader to declare the module of that name. If either does not know the
//! module, which it says with [`Error::Resolving`] or [`Error::Loading`], Bun
//! resolves the import as usual: `node:*`, `bun:*`, files and packages. Any other
//! error is thrown at the import.
//!
//! Bun's own modules, like `fs`, come first and never get here.
//!
//! With the environment variable `RBUN_DEBUG` set, the runtime prints what the two
//! are asked and what they answer.

use std::collections::HashMap;

use crate::ctx::Ctx;
use crate::error::{Error, Result};
use crate::module::{Module, ModuleDef};
use crate::utils::FastHasher;

pub trait Resolver {
    /// The name of the module that `name` stands for in the module `base`. `base`
    /// is empty for an import from Rust.
    fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str) -> Result<String>;
}

pub trait Loader {
    /// Declare the module `name`, with [`Module::declare`] or
    /// [`Module::declare_def`].
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Module<'js>>;
}

/// A tuple asks its members one after the other.
macro_rules! impl_tuple {
    ($($t:ident $i:tt),+) => {
        impl<$($t: Resolver),+> Resolver for ($($t,)+) {
            #[allow(unused_assignments)]
            fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str) -> Result<String> {
                let mut unknown = Error::new_resolving(base, name);
                $(match self.$i.resolve(ctx, base, name) {
                    Err(error) if error.is_resolving() => unknown = error,
                    result => return result,
                })+
                Err(unknown)
            }
        }
        impl<$($t: Loader),+> Loader for ($($t,)+) {
            #[allow(unused_assignments)]
            fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Module<'js>> {
                let mut unknown = Error::new_loading(name);
                $(match self.$i.load(ctx, name) {
                    Err(error) if error.is_loading() => unknown = error,
                    result => return result,
                })+
                Err(unknown)
            }
        }
    };
}
impl_tuple!(A 0);
impl_tuple!(A 0, B 1);
impl_tuple!(A 0, B 1, C 2);
impl_tuple!(A 0, B 1, C 2, D 3);
impl_tuple!(A 0, B 1, C 2, D 3, E 4);
impl_tuple!(A 0, B 1, C 2, D 3, E 4, F 5);

impl<T: Resolver + ?Sized> Resolver for Box<T> {
    fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str) -> Result<String> {
        (**self).resolve(ctx, base, name)
    }
}
impl<T: Loader + ?Sized> Loader for Box<T> {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Module<'js>> {
        (**self).load(ctx, name)
    }
}

/// Knows the modules it was told about.
#[derive(Debug, Default)]
pub struct BuiltinResolver {
    modules: Vec<String>,
}

impl BuiltinResolver {
    pub fn add_module(&mut self, name: impl Into<String>) -> &mut Self {
        self.modules.push(name.into());
        self
    }
    pub fn with_module(mut self, name: impl Into<String>) -> Self {
        self.add_module(name);
        self
    }
}

impl Resolver for BuiltinResolver {
    fn resolve<'js>(&mut self, _ctx: &Ctx<'js>, base: &str, name: &str) -> Result<String> {
        if self.modules.iter().any(|module| module == name) { Ok(name.into()) } else { Err(Error::new_resolving(base, name)) }
    }
}

/// Loads modules from source in memory.
#[derive(Debug, Default)]
pub struct ScriptLoader {
    modules: HashMap<String, String, FastHasher>,
}

impl ScriptLoader {
    pub fn add_module(&mut self, name: impl Into<String>, source: impl Into<String>) -> &mut Self {
        self.modules.insert(name.into(), source.into());
        self
    }
    pub fn with_module(mut self, name: impl Into<String>, source: impl Into<String>) -> Self {
        self.add_module(name, source);
        self
    }
}

impl Loader for ScriptLoader {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Module<'js>> {
        let source = self.modules.get(name).ok_or_else(|| Error::new_loading(name))?;
        Module::declare(*ctx, name, source.as_str())
    }
}

type Declare = for<'js> fn(Ctx<'js>, &str) -> Result<Module<'js>>;

/// Loads modules written in Rust.
#[derive(Default)]
pub struct ModuleLoader {
    modules: HashMap<String, Declare, FastHasher>,
}

impl ModuleLoader {
    pub fn add_module<D: ModuleDef>(&mut self, name: impl Into<String>, _def: D) -> &mut Self {
        self.modules.insert(name.into(), |ctx, name| Module::declare_def::<D, _>(ctx, name));
        self
    }
    pub fn with_module<D: ModuleDef>(mut self, name: impl Into<String>, def: D) -> Self {
        self.add_module(name, def);
        self
    }
}

impl Loader for ModuleLoader {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> Result<Module<'js>> {
        let declare = self.modules.get(name).ok_or_else(|| Error::new_loading(name))?;
        declare(*ctx, name)
    }
}
