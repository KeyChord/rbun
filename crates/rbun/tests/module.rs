//! Ported from rquickjs-core `src/value/module.rs` and `src/loader.rs`.

mod common;

use common::{js_thread, test_with};
use rbun::{CatchResultExt, Context, Ctx, Declarations, Error, Exports, Function, Loader, Module, ModuleDef, Object, Promise, Resolver, Runtime, Value};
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

/// A module that is declared from source does not go through the plugin, and must not be
/// told apart from one that does.
#[test]
fn declared_modules_are_like_imported_ones() {
    test_with(|ctx| {
        Module::declare(ctx, "direct_dep.ts", "export const n: number = 20; export default class A { constructor(readonly x = 1) {} }").unwrap();
        Module::declare(ctx, "direct.ts", "import A, { n } from 'direct_dep.ts'; export const sum: number = n + new A().x + 21; export const url = import.meta.url; await null; export const late = () => import('direct.ts');").unwrap();
        let (module, promise) = Module::declare(ctx, "direct_main.ts", "export * from 'direct.ts';").unwrap().eval().unwrap();
        let namespace: Object = promise.finish().unwrap();
        assert_eq!(namespace.get::<_, i32>("sum").unwrap(), 42);
        assert_eq!(module.get::<_, i32>("sum").unwrap(), 42);

        // The same instance as script gets, whichever way is first.
        ctx.globals().set("direct_namespace", namespace).unwrap();
        ctx.globals().set("direct_again", module.namespace().unwrap()).unwrap();
        let same: Promise = ctx.eval("import('direct_main.ts').then(async (it) => it === direct_namespace && it === direct_again && (await it.late()).late === it.late && it.url.includes('direct.ts'))").unwrap();
        assert!(same.finish::<bool>().unwrap());
    })
}

/// Declared again under its name, a module is a new one. Whoever has the old one keeps it.
#[test]
fn a_module_that_is_declared_again_is_a_new_one() {
    test_with(|ctx| {
        let mut modules = Vec::new();
        for n in 0..5 {
            let source = format!("export const n = {n};");
            let (module, promise) = Module::declare(ctx, "again", source).unwrap().eval().unwrap();
            let namespace: Object = promise.finish().unwrap();
            assert_eq!(module.get::<_, i32>("n").unwrap(), n);
            modules.push(namespace);
        }
        for (n, namespace) in modules.iter().enumerate() {
            assert_eq!(namespace.get::<_, usize>("n").unwrap(), n);
        }
    })
}

#[test]
fn declared_modules_that_are_commonjs() {
    test_with(|ctx| {
        let (module, promise) = Module::declare(ctx, "direct_common.js", "module.exports = { answer: 42 }; exports.other = 1;").unwrap().eval().unwrap();
        promise.finish::<()>().unwrap();
        assert_eq!(module.get::<_, i32>("answer").unwrap(), 42);
        assert_eq!(module.get::<_, Object>("default").unwrap().get::<_, i32>("answer").unwrap(), 42);
    })
}

/// Errors of each step, and the module keeps failing with the same one.
#[test]
fn declared_modules_that_fail() {
    test_with(|ctx| {
        for (name, source, expected) in [
            ("direct_syntax.ts", "export const = ;", "direct_syntax.ts"),
            ("direct_missing.ts", "import 'direct_no_such_module'; ", "direct_no_such_module"),
            ("direct_link.ts", "import { nothing } from 'node:path'; nothing;", "nothing"),
            ("direct_throws.ts", "throw new Error('from the module')", "from the module"),
            ("direct_throws_late.ts", "await null; throw new Error('from later')", "from later"),
        ] {
            for _ in 0..2 {
                let error = Module::evaluate(ctx, name, source).and_then(|promise| promise.finish::<()>()).catch(&ctx).unwrap_err().to_string();
                assert!(error.contains(expected), "{name}: {error}");
            }
            let (module, promise) = Module::declare(ctx, name, source).unwrap().eval().unwrap();
            assert!(promise.finish::<()>().is_err(), "{name}");
            assert!(module.namespace().is_err(), "{name}");
        }
    })
}

/// Nobody waits for the module, so its error has to be reported.
#[test]
fn a_declared_module_that_fails_unnoticed_is_reported() {
    test_with(|ctx| {
        // What other tests left behind.
        ctx.run_until_idle();
        for (name, source) in [("unnoticed_throw", "throw new Error('unnoticed')"), ("unnoticed_plain", "export const x = 1; throw new Error('unnoticed')"), ("unnoticed_plain_late", "export const x = 1; await null; throw new Error('unnoticed')"), ("unnoticed_syntax", "export const = ;")] {
            ctx.eval::<(), _>("globalThis.unnoticed = 0; globalThis.on_unnoticed = () => { unnoticed++ }; process.on('unhandledRejection', on_unnoticed)").unwrap();
            Module::evaluate(ctx, name, source).unwrap();
            ctx.run_until_idle();
            assert_eq!(ctx.globals().get::<_, i32>("unnoticed").unwrap(), 1, "{name}");

            let waited = Module::evaluate(ctx, name, source).unwrap();
            assert!(waited.finish::<()>().is_err());
            ctx.run_until_idle();
            assert_eq!(ctx.globals().get::<_, i32>("unnoticed").unwrap(), 1, "{name}");
            ctx.eval::<(), _>("process.off('unhandledRejection', on_unnoticed)").unwrap();
        }
    })
}

/// Its bindings are live, and until it has run there is no namespace to be had early.
#[test]
fn the_namespace_of_a_module_that_still_runs() {
    test_with(|ctx| {
        let (module, promise) = Module::declare(ctx, "still_runs", "export let n = 1; await new Promise((resolve) => setTimeout(resolve, 5)); n = 2; export const add = () => { n++ };").unwrap().eval().unwrap();
        assert_eq!(module.get::<_, i32>("n").unwrap(), 2);
        promise.finish::<()>().unwrap();
        module.get::<_, Function>("add").unwrap().call::<_, ()>(()).unwrap();
        assert_eq!(module.get::<_, i32>("n").unwrap(), 3);
    })
}

/// Modules that go to JavaScriptCore as they are, and the same ones after a pragma, which
/// sends them through Bun's transpiler, are alike.
#[test]
fn plain_modules_are_like_transpiled_ones() {
    /// What a caller sees of a module: its exports, or its error.
    const DESCRIBE: &str = "(namespace, reason) => {
        const show = (it) => typeof it === 'function' ? `${it.name}/${it.length}` : typeof it === 'symbol' ? String(it) : JSON.stringify(it);
        if (reason) return `${reason.name}: ${reason.message}`;
        return Object.keys(namespace).map((key) => `${key}=${show(namespace[key])}`).join(' ');
    }";
    test_with(|ctx| {
        ctx.globals().set("plain_describe", ctx.eval::<Function, _>(DESCRIBE).unwrap()).unwrap();
        for (n, (source, expected)) in [
            ("export const a = 1, b = 'two'; export let c; export var d = [4];", "a=1 b=\"two\" c=undefined d=[4]"),
            ("export default function (x, y) {}", "default=default/2"),
            ("export default class {}", "default=default/0"),
            ("export default (() => 42)();", "default=42"),
            ("const inner = 1; export { inner as outer, inner as default };", "default=1 outer=1"),
            ("export const { a, b: [c = 3, ...rest] } = { a: 1, b: [undefined, 2, 3] };", "a=1 c=3 rest=[2,3]"),
            ("export const self = typeof this;", "self=\"undefined\""),
            ("export const strict = (function () { return this === undefined })();", "strict=true"),
            ("export const kinds = [async () => {}, function* g() {}, class K { #p = 1; static s = 2; get p() { return this.#p } }].map((it) => it.constructor.name);", "kinds=[\"AsyncFunction\",\"GeneratorFunction\",\"Function\"]"),
            ("export const early = late(); function late() { return 'hoisted' }", "early=\"hoisted\""),
            ("export const text = `${1 + 1} ${String.raw`\\n`} \\u{41} \\x42 ${'\\\\'.length}`;", "text=\"2 \\\\n A B 1\""),
            ("export const value = await Promise.resolve(7);", "value=7"),
            ("export const x = 1; for await (const y of [Promise.resolve(2)]) globalThis.plain_seen = y; export const seen = globalThis.plain_seen;", "seen=2 x=1"),
            ("export const x = 1; undefinedInPlain;", "ReferenceError: undefinedInPlain is not defined"),
            ("export const x = 1; throw new TypeError('thrown');", "TypeError: thrown"),
            ("export const x = 1; await null; throw new RangeError('thrown late');", "RangeError: thrown late"),
            ("export const x = y; const y = 1;", "ReferenceError: Cannot access 'y' before initialization."),
            ("export const é = 'ü€😀';", "é=\"ü€😀\""),
            ("export const none = null; export const s = Symbol('s'); export const big = String(2n ** 70n);", "big=\"1180591620717411303424\" none=null s=Symbol(s)"),
        ]
        .into_iter()
        .enumerate()
        {
            for (kind, pragma) in [("plain", ""), ("plain_again", ""), ("transpiled", "/* @ */ ")] {
                let name = format!("{kind}_{n}.js");
                let import = Module::evaluate(ctx, name.as_str(), [pragma, source].concat()).unwrap();
                let described: Promise = ctx
                    .eval::<Function, _>("(it) => it.then((namespace) => plain_describe(namespace), (reason) => plain_describe(undefined, reason))")
                    .unwrap()
                    .call((import,))
                    .unwrap();
                assert_eq!(described.finish::<StdString>().unwrap(), expected, "{name}: {source}");
            }
        }
    })
}

/// They do need the transpiler, or something else from Bun.
#[test]
fn modules_that_are_not_plain() {
    test_with(|ctx| {
        for (name, source) in [
            ("not_plain_type.ts", "export const answer: number = 42;"),
            ("not_plain_jsx.jsx", "/** @jsxRuntime classic */ const React = { createElement: (tag, props) => props.n }; export const answer = <a n={42} />;"),
            ("not_plain_require.js", "export const answer = require('node:path').sep.length + 41;"),
            ("not_plain_meta.js", "export const answer = import.meta.url.length > 0 ? 42 : 0;"),
            ("not_plain_import.js", "import { sep } from 'node:path'; export const answer = sep.length + 41;"),
            ("not_plain_from.js", "export { sep as answer_, default } from 'node:path'; export const answer = 42;"),
            ("not_plain_star.js", "export * from 'node:path'; export const answer = 42;"),
            ("not_plain_escape.js", "export const answer = typeof r\\u0065quire === 'function' ? 42 : 0;"),
            ("not_plain_using.js", "export let answer = 0; { using it = { [Symbol.dispose]() { answer = 42 } }; }"),
            ("not_plain_common.js", "exports.answer = 42;"),
            ("not_plain_common.cjs", "exports.answer = 42;"),
        ] {
            let (module, promise) = Module::declare(ctx, name, source).unwrap().eval().unwrap();
            promise.finish::<()>().unwrap_or_else(|_| panic!("{name}: {:?}", ctx.catch()));
            assert_eq!(module.get::<_, i32>("answer").unwrap(), 42, "{name}");
        }
    })
}

/// One module for all who import it, with bindings that stay live.
#[test]
fn a_plain_module_is_shared() {
    test_with(|ctx| {
        const SOURCE: &str = "export let n = 0; export const add = () => ++n; globalThis.plain_shared = (globalThis.plain_shared ?? 0) + 1;";
        ctx.eval::<(), _>("delete globalThis.plain_shared").unwrap();
        let (module, promise) = Module::declare(ctx, "plain_shared.js", SOURCE).unwrap().eval().unwrap();
        promise.finish::<()>().unwrap();
        module.get::<_, Function>("add").unwrap().call::<_, ()>(()).unwrap();
        let importer = "import { n, add } from 'plain_shared.js'; import * as all from 'plain_shared.js'; add(); export const seen = n; export const same = async () => all === await import('plain_shared.js');";
        let (other, promise) = Module::declare(ctx, "plain_importer.js", importer).unwrap().eval().unwrap();
        promise.finish::<()>().unwrap();
        assert_eq!(other.get::<_, i32>("seen").unwrap(), 2);
        assert_eq!(module.get::<_, i32>("n").unwrap(), 2);
        assert!(other.get::<_, Function>("same").unwrap().call::<_, Promise>(()).unwrap().finish::<bool>().unwrap());
        let again: Object = Module::import(&ctx, "plain_shared.js").unwrap().finish().unwrap();
        assert_eq!(again.get::<_, i32>("n").unwrap(), 2);
        assert_eq!(ctx.globals().get::<_, i32>("plain_shared").unwrap(), 1);

        // The same text under another name is another module.
        let (twin, promise) = Module::declare(ctx, "plain_twin.js", SOURCE).unwrap().eval().unwrap();
        promise.finish::<()>().unwrap();
        assert_eq!(twin.get::<_, i32>("n").unwrap(), 0);
        assert_eq!(ctx.globals().get::<_, i32>("plain_shared").unwrap(), 2);
    })
}

/// `import()` evaluates nothing while the script that called it runs, and nothing before the
/// jobs that wait already.
#[test]
fn a_plain_module_waits_for_the_script() {
    test_with(|ctx| {
        let import = Function::new(ctx, |ctx: Ctx<'_>| Module::evaluate(ctx, "plain_nested.js", "export const x = order.push('module');").map(|_| ())).unwrap();
        ctx.globals().set("import_plain", import).unwrap();
        let order: Promise = ctx.eval("globalThis.order = []; Promise.resolve().then(() => order.push('job')); import_plain(); order.push('script'); new Promise((resolve) => setTimeout(resolve, 1)).then(() => order.join())").unwrap();
        assert_eq!(order.finish::<StdString>().unwrap(), "script,job,module");
    })
}

/// The promise treats the namespace as `import()` does: as something to wait for, if it says so.
#[test]
fn a_plain_module_with_a_then() {
    test_with(|ctx| {
        let promise = Module::evaluate(ctx, "plain_then.js", "export function then(resolve) { resolve('from then') }").unwrap();
        assert_eq!(promise.finish::<StdString>().unwrap(), "from then");
    })
}

/// Errors of a plain module tell the line and column in its source.
#[test]
fn errors_in_a_plain_module_say_where() {
    test_with(|ctx| {
        let (module, promise) = Module::declare(ctx, "plain_where.js", "\n\nexport function fail() {\n    throw new Error('here');\n}\n").unwrap().eval().unwrap();
        promise.finish::<()>().unwrap();
        module.get::<_, Function>("fail").unwrap().call::<_, ()>(()).unwrap_err();
        let stack: StdString = ctx.catch().as_object().unwrap().get("stack").unwrap();
        assert!(stack.contains("plain_where.js:4:"), "{stack}");
    })
}

/// `Bun.plugin.clearAll()` is for the plugins of script, not for those through
/// which Bun asks Rust for modules.
#[test]
fn clearing_plugins_keeps_declared_modules() {
    test_with(|ctx| {
        Module::declare(ctx, "after-clear", "export const answer = 42;").unwrap();
        ctx.eval::<(), _>("Bun.plugin.clearAll(); Bun.plugin.clearAll()").unwrap();
        let namespace: Object = Module::import(&ctx, "after-clear").unwrap().finish().catch(&ctx).unwrap();
        assert_eq!(namespace.get::<_, i32>("answer").unwrap(), 42);
        Module::declare_def::<RustModule, _>(ctx, "def-after-clear").unwrap();
        let answer: StdString = ctx
            .eval::<Promise, _>("import('def-after-clear').then((module) => module.hello)")
            .unwrap()
            .finish()
            .catch(&ctx)
            .unwrap();
        assert_eq!(answer, "world");
    });
}

struct RedeclaringModule;

impl ModuleDef for RedeclaringModule {
    fn declare(define: &Declarations) -> rbun::Result<()> {
        define.declare("version")?;
        Ok(())
    }

    fn evaluate<'js>(ctx: &Ctx<'js>, exports: &Exports<'js>) -> rbun::Result<()> {
        Module::declare(*ctx, "redeclares-itself", "export const version = 2;")?;
        exports.export("version", 1)?;
        Ok(())
    }
}

#[test]
fn a_definition_can_declare_its_name_anew() {
    test_with(|ctx| {
        Module::declare_def::<RedeclaringModule, _>(ctx, "redeclares-itself").unwrap();
        let version = |ctx: Ctx| -> i32 {
            let namespace: Object = Module::import(&ctx, "redeclares-itself").unwrap().finish().catch(&ctx).unwrap();
            namespace.get("version").unwrap()
        };
        assert_eq!(version(ctx), 1);
        // Once Bun loads the name again, it gets the declaration that the definition made.
        ctx.eval::<(), _>("delete process.getBuiltinModule('module').createRequire('/x.js').cache['rbun:redeclares-itself']").catch(&ctx).unwrap();
        assert_eq!(version(ctx), 2);
    });
}
