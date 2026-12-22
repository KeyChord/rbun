//! Ported from rquickjs-core `src/value/module.rs` and `src/loader.rs`.

mod common;

use common::{js_thread, test_with};
use rbun::{CatchResultExt, Context, Ctx, Declarations, Error, Exports, Function, Loader, Module, ModuleDef, Object, Resolver, Runtime, Value};
use std::string::String as StdString;

pub struct RustModule;

impl ModuleDef for RustModule {
    fn declare(define: &Declarations) -> rbun::Result<()> {
        define.declare_c_str(c"hello")?;
        Ok(())
    }

    fn evaluate<'js>(_ctx: &Ctx<'js>, exports: &Exports<'js>) -> rbun::Result<()> {
        exports.export_c_str(c"hello", "world")?;
        Ok(())
    }
}

pub struct CrashingRustModule;

impl ModuleDef for CrashingRustModule {
    fn declare(_: &Declarations) -> rbun::Result<()> {
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, _exports: &Exports<'js>) -> rbun::Result<()> {
        ctx.eval::<(), _>(r#"throw new Error("kaboom")"#)?;
        Ok(())
    }
}

#[test]
fn from_rust_def() {
    test_with(|ctx| {
        Module::declare_def::<RustModule, _>(ctx, "rust_mod_decl").unwrap();
    })
}

#[test]
fn from_rust_def_eval() {
    test_with(|ctx| {
        let _ = Module::evaluate_def::<RustModule, _>(ctx, "rust_mod_eval").unwrap();
    })
}

#[test]
fn import_native() {
    test_with(|ctx| {
        Module::declare_def::<RustModule, _>(ctx, "rust_mod").unwrap();
        Module::evaluate(
            ctx,
            "test_import_native",
            r#"
            import { hello } from "rust_mod";

            globalThis.hello = hello;
        "#,
        )
        .unwrap()
        .finish::<()>()
        .unwrap();
        let text = ctx.globals().get::<_, rbun::String>("hello").unwrap().to_string().unwrap();
        assert_eq!(text.as_str(), "world");
    })
}

#[test]
fn import_async() {
    test_with(|ctx| {
        Module::declare(
            ctx,
            "rust_mod_async",
            "
            async function foo(){
                return 'world';
            };
            export let hello = await foo();
        ",
        )
        .unwrap();
        Module::evaluate(
            ctx,
            "test_import_async",
            r#"
            import { hello } from "rust_mod_async";
            globalThis.hello_async = hello;
        "#,
        )
        .unwrap()
        .finish::<()>()
        .unwrap();
        let text = ctx.globals().get::<_, rbun::String>("hello_async").unwrap().to_string().unwrap();
        assert_eq!(text.as_str(), "world");
    })
}

#[test]
fn import() {
    test_with(|ctx| {
        Module::declare_def::<RustModule, _>(ctx, "rust_mod_import").unwrap();
        let val: Object = Module::import(&ctx, "rust_mod_import").unwrap().finish().unwrap();
        let hello: StdString = val.get("hello").unwrap();

        assert_eq!(&hello, "world");
    })
}

#[test]
#[should_panic(expected = "kaboom")]
fn import_crashing() {
    js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            Module::declare_def::<CrashingRustModule, _>(ctx, "bad_rust_mod").unwrap();
            let _: Value = Module::import(&ctx, "bad_rust_mod").catch(&ctx).unwrap().finish().catch(&ctx).unwrap();
        });
    })
}

/// The event loop cannot run inside a function that script called, so waiting for a
/// module there fails, rather than crash.
#[test]
fn eval_crashing_module_inside_module() {
    js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        ctx.with(|ctx| {
            let globals = ctx.globals();
            let eval_crashing = |ctx: Ctx| {
                let promise = Module::evaluate(ctx, "test2_crash", "throw new Error(1)")?;
                let result = promise.finish::<()>();
                assert!(matches!(result, Err(Error::WouldBlock)), "{result:?}");
                result
            };
            let function = Function::new(ctx, eval_crashing).unwrap();
            globals.set("eval_crashing", function).unwrap();

            let res = Module::evaluate(ctx, "test_crash", " eval_crashing(); ").unwrap().finish::<()>();
            let error = rbun::format_error(&ctx, res.unwrap_err());
            assert!(error.contains("cannot settle"), "{error}");
        });
    })
}

/// rbun can only hand out a module namespace once Bun finished evaluating
/// the module, so `namespace()` drives evaluation to completion instead of
/// exposing a half-initialised binding.
#[test]
fn access_before_fully_evaluating_module() {
    js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        ctx.with(|ctx| {
            let decl = Module::declare(
                ctx,
                "test_tla",
                r#"
                async function async_res(){
                    return await (async () => {
                        return "OK"
                    })()
                };

                export let res = await async_res()
            "#,
            )
            .unwrap();

            let (decl, promise) = decl.eval().unwrap();

            let ns = decl.namespace().unwrap();
            promise.finish::<()>().unwrap();

            assert_eq!(ns.get::<_, std::string::String>("res").unwrap(), "OK");
        });
    })
}

#[test]
fn from_javascript() {
    test_with(|ctx| {
        let (module, promise) = Module::declare(
            ctx,
            "Test",
            r#"
        export var a = 2;
        export function foo(){ return "bar"}
        export class Baz{
            quel = 3;
            constructor(){
            }
        }
            "#,
        )
        .unwrap()
        .eval()
        .unwrap();

        promise.finish::<()>().unwrap();

        assert_eq!(module.name::<StdString>().unwrap(), "Test");
        let _ = module.meta().unwrap();

        let ns = module.namespace().unwrap();

        assert!(ns.contains_key("a").unwrap());
        assert!(ns.contains_key("foo").unwrap());
        assert!(ns.contains_key("Baz").unwrap());

        assert_eq!(ns.get::<_, u32>("a").unwrap(), 2u32);
    });
}

// ─── loader.rs ───

struct TestResolver;

impl Resolver for TestResolver {
    fn resolve<'js>(&mut self, _ctx: &Ctx<'js>, base: &str, name: &str) -> rbun::Result<String> {
        if base == "loader" && name == "test" {
            Ok(name.into())
        } else {
            Err(Error::new_resolving_message(base, name, "unable to resolve"))
        }
    }
}

struct TestLoader;

impl Loader for TestLoader {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> rbun::Result<Module<'js>> {
        if name == "test" {
            Module::declare(
                *ctx,
                "test",
                r#"
                  export const n = 123;
                  export const s = "abc";
                "#,
            )
        } else {
            Err(Error::new_loading_message(name, "unable to load"))
        }
    }
}

#[test]
fn custom_loader() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(TestResolver, TestLoader);
        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "loader",
                r#"
                  import { n, s } from "test";
                  export default [n, s];
                "#,
            )
            .unwrap()
            .finish::<()>()
            .unwrap();
        })
    })
}

// When the Rust resolver declines, rbun falls through to Bun's own
// resolution, so the failure is Bun's "Cannot find package" rather than
// rquickjs' "Error resolving module".
#[test]
#[should_panic(expected = "Cannot find")]
fn resolving_error() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        rt.set_loader(TestResolver, TestLoader);
        ctx.with(|ctx| {
            Module::evaluate(
                ctx,
                "loader_error",
                r#"
                  import { n, s } from "test_";
                "#,
            )
            .catch(&ctx)
            .unwrap()
            .finish::<()>()
            .catch(&ctx)
            .expect("Unable to resolve");
        })
    })
}

/// `Runtime::set_import_meta_hook` decorates the real `import.meta` of a module
/// Bun imported from disk. rbun's own [`Module::meta`] only covers modules it
/// declared itself, so this is the case that needs the Bun-side hook.
#[test]
fn import_meta_hook_decorates_disk_module() {
    use std::rc::Rc;
    use std::cell::RefCell;

    let (injected, seen) = js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        // Every specifier the hook was invoked for, to confirm it fires per module.
        let seen: Rc<RefCell<Vec<StdString>>> = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&seen);
        rt.set_import_meta_hook(Some(Box::new(move |_ctx, specifier, meta| {
            if let Some(specifier) = specifier.as_string().and_then(|s| s.to_string().ok()) {
                recorded.borrow_mut().push(specifier);
            }
            meta.set("injected", "from-host").unwrap();
        })));

        let path = common::repo_root()
            .join("crates/rbun/tests/fixtures/import_meta/probe.ts")
            .canonicalize()
            .unwrap();
        let source = format!(
            "import {{ injected }} from {:?};\nglobalThis.__importMetaProbe = injected;\n",
            path.to_str().unwrap()
        );

        let injected: StdString = ctx.with(|ctx| {
            Module::evaluate(ctx, "import_meta_probe.js", source)
                .catch(&ctx)
                .unwrap()
                .finish::<()>()
                .catch(&ctx)
                .unwrap();
            ctx.globals().get("__importMetaProbe").unwrap()
        });
        let seen = seen.borrow().clone();
        (injected, seen)
    });

    assert_eq!(injected, "from-host");
    assert!(
        seen.iter().any(|specifier| specifier.contains("probe.ts")),
        "hook should fire for the disk module, saw: {seen:?}"
    );
}

// ─── rbun's own ───

/// What Rust sets on the `import.meta` of a declared module is there for the module,
/// and the other way around.
#[test]
fn import_meta_of_a_declared_module() {
    test_with(|ctx| {
        let module = Module::declare(ctx, "with_meta.js", "import.meta.fromScript = import.meta.fromRust + 1; export const url = import.meta.url;").unwrap();
        module.meta().unwrap().set("fromRust", 41).unwrap();
        let (module, promise) = module.eval().unwrap();
        promise.finish::<()>().catch(&ctx).unwrap();
        assert_eq!(module.meta().unwrap().get::<_, i32>("fromScript").unwrap(), 42);
        assert!(module.get::<_, StdString>("url").unwrap().contains("with_meta.js"));
    })
}

/// Declaring a name again, and evicting it.
#[test]
fn replace_and_evict_a_declared_module() {
    test_with(|ctx| {
        let load = || -> rbun::Result<i32> { Module::import(&ctx, "replaced")?.finish::<Object>()?.get("value") };
        Module::declare(ctx, "replaced", "export const value = 1").unwrap();
        assert_eq!(load().unwrap(), 1);
        Module::declare(ctx, "replaced", "export const value = 2").unwrap();
        assert_eq!(load().unwrap(), 2);
        ctx.evict_module("replaced");
        assert!(rbun::format_error(&ctx, load().unwrap_err()).contains("Cannot find"));
    })
}

#[test]
fn evict_a_file() {
    test_with(|ctx| {
        let dir = tempfile::tempdir().unwrap();
        // Characters that mean something in a URL.
        let path = dir.path().canonicalize().unwrap().join("with space#and%20more.js");
        let load = || -> i32 {
            Module::import(&ctx, path.to_str().unwrap()).unwrap().finish::<Object>().catch(&ctx).unwrap().get("value").unwrap()
        };
        std::fs::write(&path, "export const value = 1").unwrap();
        assert_eq!(load(), 1);
        std::fs::write(&path, "export const value = 2").unwrap();
        assert_eq!(load(), 1);
        ctx.evict_module(path.to_str().unwrap());
        assert_eq!(load(), 2);
    })
}

/// The extension says what the source is, also with a query behind it.
#[test]
fn typescript_with_a_query() {
    test_with(|ctx| {
        let module = Module::declare(ctx, "typed.ts?version=2", "export const value: number = 3 as number;").unwrap();
        assert_eq!(module.eval().unwrap().0.get::<_, i32>("value").unwrap(), 3);
    })
}

struct Failing;

impl Resolver for Failing {
    fn resolve<'js>(&mut self, ctx: &Ctx<'js>, base: &str, name: &str) -> rbun::Result<String> {
        match name {
            "failing:resolve" => Err(rbun::Exception::throw_type(ctx, "the resolver failed")),
            "failing:load" | "failing:unknown" => Ok(name.into()),
            // Only what nobody else knows gets here again.
            "failing:recursive" => {
                let nested: rbun::Promise = Module::import(ctx, "node:os")?;
                drop(nested);
                Err(Error::new_resolving(base, name))
            }
            _ => Err(Error::new_resolving(base, name)),
        }
    }
}
impl Loader for Failing {
    fn load<'js>(&mut self, ctx: &Ctx<'js>, name: &str) -> rbun::Result<Module<'js>> {
        match name {
            "failing:load" => Err(rbun::Exception::throw_range(ctx, "the loader failed")),
            _ => Err(Error::new_loading(name)),
        }
    }
}

/// An error in a resolver or loader reaches the import. Only "I don't know that module"
/// makes Bun resolve it.
#[test]
fn errors_in_the_loader_are_not_swallowed() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.set_loader(Failing, Failing);
        rt.with(|ctx| {
            let import = |name: &str| {
                let result = Module::import(&ctx, name).and_then(|promise| promise.finish::<Value>());
                result.map(drop).map_err(|error| rbun::format_error(&ctx, error)).unwrap_err()
            };
            assert!(import("failing:resolve").contains("the resolver failed"));
            assert!(import("failing:load").contains("the loader failed"));
            for unknown in ["failing:unknown", "failing:recursive"] {
                let error = import(unknown);
                assert!(error.contains("Cannot find") || error.contains("not found"), "{error}");
            }
        })
    })
}

struct Doubled;

impl ModuleDef for Doubled {
    fn declare(define: &Declarations) -> rbun::Result<()> {
        define.declare("a")?;
        assert!(matches!(define.declare("a"), Err(Error::DuplicateExports)));
        Ok(())
    }
    fn evaluate<'js>(_ctx: &Ctx<'js>, exports: &Exports<'js>) -> rbun::Result<()> {
        assert!(exports.export("b", 1).is_err());
        exports.export("a", 1)?;
        Ok(())
    }
}

#[test]
fn exports_have_to_be_declared() {
    test_with(|ctx| {
        let module: Object = Module::evaluate_def::<Doubled, _>(ctx, "doubled").unwrap().finish().catch(&ctx).unwrap();
        assert_eq!(module.keys::<StdString>().collect::<rbun::Result<Vec<_>>>().unwrap(), ["a"]);
    })
}

/// A `Worker` runs script on a thread that has no rbun runtime.
#[test]
fn a_worker_is_left_alone_by_the_hooks() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.set_import_meta_hook(Some(Box::new(|_ctx, _specifier, meta| meta.set("hooked", true).unwrap())));
        rt.with(|ctx| {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("worker.js");
            std::fs::write(&path, "postMessage(String(import.meta.hooked))").unwrap();
            let run: Function = ctx
                .eval("(path) => new Promise((resolve, reject) => { const worker = new Worker(path); worker.onmessage = ({ data }) => { worker.terminate(); resolve(data) }; worker.onerror = reject; })")
                .unwrap();
            let answer: rbun::Promise = run.call((path.to_str().unwrap(),)).unwrap();
            assert_eq!(answer.finish::<StdString>().catch(&ctx).unwrap(), "undefined");
        });
        rt.set_import_meta_hook(None);
    })
}
