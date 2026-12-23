//! Ported from rquickjs-core `src/context/ctx.rs`, `src/context/base.rs` and
//! `src/runtime/raw.rs`.

mod common;

use common::{js_thread, test_with};
use rbun::context::EvalOptions;
use rbun::prelude::*;
use rbun::{Array, CatchResultExt, Context, Function, JsLifetime, Module, Object, Promise, Runtime, Type, Value};

#[test]
fn exports() {
    js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();
        ctx.with(|ctx| {
            let (module, promise) = Module::declare(ctx, "test_exports", "export default async () => 1;")
                .unwrap()
                .eval()
                .unwrap();
            promise.finish::<()>().unwrap();
            let func: Function = module.get("default").unwrap();
            func.call::<(), Promise>(()).unwrap();
        });
    })
}

#[test]
fn eval() {
    test_with(|ctx| {
        let res: String = ctx
            .eval(
                r#"
                function test() {
                    var foo = "bar";
                    return foo;
                }

                test()
            "#,
            )
            .unwrap();

        assert_eq!("bar".to_string(), res);
    })
}

#[test]
fn eval_minimal_test() {
    test_with(|ctx| {
        let res: i32 = ctx.eval(" 1 + 1 ").unwrap();
        assert_eq!(2, res);
    })
}

// Tests share one global scope, so each sloppy-mode test uses its own name.
#[test]
#[should_panic(expected = "foo_sloppy is not defined")]
fn eval_with_sloppy_code() {
    test_with(|ctx| {
        let _: String = ctx
            .eval(
                r#"
                function test() {
                    foo_sloppy = "bar";
                    return foo_sloppy;
                }

                test()
            "#,
            )
            .catch(&ctx)
            .unwrap();
    })
}

#[test]
fn eval_with_options_no_strict_sloppy_code() {
    test_with(|ctx| {
        let res: String = ctx
            .eval_with_options(
                r#"
                function test() {
                    foo_nonstrict = "bar";
                    return foo_nonstrict;
                }

                test()
            "#,
                EvalOptions { strict: false, ..Default::default() },
            )
            .unwrap();

        assert_eq!("bar".to_string(), res);
    })
}

#[test]
#[should_panic(expected = "foo_strict is not defined")]
fn eval_with_options_strict_sloppy_code() {
    test_with(|ctx| {
        let _: String = ctx
            .eval_with_options(
                r#"
                function test() {
                    foo_strict = "bar";
                    return foo_strict;
                }

                test()
            "#,
                EvalOptions { strict: true, ..Default::default() },
            )
            .catch(&ctx)
            .unwrap();
    })
}

#[test]
fn json_parse() {
    test_with(|ctx| {
        let v = ctx.json_parse(r#"{ "a": { "b": 1, "c": true }, "d": [0,"foo"] }"#).unwrap();
        let obj = v.into_object().unwrap();
        let inner_obj: Object = obj.get("a").unwrap();
        assert_eq!(inner_obj.get::<_, i32>("b").unwrap(), 1);
        assert!(inner_obj.get::<_, bool>("c").unwrap());
        let inner_array: Array = obj.get("d").unwrap();
        assert_eq!(inner_array.get::<i32>(0).unwrap(), 0);
        assert_eq!(inner_array.get::<String>(1).unwrap(), "foo".to_string());
    })
}

#[test]
fn json_stringify() {
    test_with(|ctx| {
        let obj_inner = Object::new(ctx).unwrap();
        obj_inner.set("b", 1).unwrap();
        obj_inner.set("c", true).unwrap();

        let array_inner = Array::new(ctx).unwrap();
        array_inner.set(0, 0).unwrap();
        array_inner.set(1, "foo").unwrap();

        let obj = Object::new(ctx).unwrap();
        obj.set("a", obj_inner).unwrap();
        obj.set("d", array_inner).unwrap();

        let str = ctx.json_stringify(obj).unwrap().unwrap().to_string().unwrap();

        assert_eq!(str, r#"{"a":{"b":1,"c":true},"d":[0,"foo"]}"#);
    })
}

#[test]
fn userdata() {
    pub struct MyUserData<'js> {
        base: Function<'js>,
    }

    unsafe impl<'js> JsLifetime<'js> for MyUserData<'js> {
        type Changed<'to> = MyUserData<'to>;
    }

    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        ctx.with(|ctx| {
            let func = ctx.eval("() => 42").catch(&ctx).unwrap();
            ctx.store_userdata(MyUserData { base: func }).unwrap();
        });

        ctx.with(|ctx| {
            let userdata = ctx.userdata::<MyUserData>().unwrap();

            assert!(ctx.remove_userdata::<MyUserData>().is_err());

            let r: usize = userdata.base.call(()).unwrap();
            assert_eq!(r, 42)
        });

        ctx.with(|ctx| {
            ctx.remove_userdata::<MyUserData>().unwrap().unwrap();
        })
    })
}

// ─── context/base.rs ───

#[test]
fn basic() {
    test_with(|ctx| {
        let val: Value = ctx.eval(r#"1+1"#).unwrap();

        assert_eq!(val.type_of(), Type::Int);
        assert_eq!(i32::from_js(&ctx, val).unwrap(), 2);
        println!("{:?}", ctx.globals());
    });
}

#[test]
fn module() {
    test_with(|ctx| {
        Module::evaluate(
            ctx,
            "test_mod",
            r#"
                let t = "3";
                let b = (a) => a + 3;
                export { b, t}
            "#,
        )
        .unwrap()
        .finish::<()>()
        .unwrap();
    });
}

#[test]
fn clone_ctx() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let ctx_clone = ctx;

        ctx.with(|ctx| {
            let val: i32 = ctx.eval(r#"1+1"#).unwrap();
            assert_eq!(val, 2);
        });

        ctx_clone.with(|ctx| {
            let val: i32 = ctx.eval(r#"1+1"#).unwrap();
            assert_eq!(val, 2);
        });
    })
}

// JSC's syntax error text differs from QuickJS'; only the class is checked.
#[test]
#[should_panic(expected = "SyntaxError")]
fn exception() {
    test_with(|ctx| {
        let val = ctx.eval::<(), _>("bla?#@!@ ").catch(&ctx);
        if let Err(e) = val {
            assert!(e.is_exception());
            panic!("{}", e);
        }
    });
}

// ─── runtime/raw.rs ───

/// rquickjs has a tracker for rejected promises. Here one hook gets every error that
/// script leaves alone.
#[test]
fn error_hook() {
    use std::sync::{Arc, Mutex};

    js_thread(|| {
        let errors = Arc::new(Mutex::new(Vec::new()));
        let rt = Runtime::new().unwrap();
        let seen = errors.clone();
        rt.set_error_hook(Some(Box::new(move |_ctx, error| {
            seen.lock().unwrap().push(match error.as_object() {
                Some(error) => error.get::<_, String>("message").unwrap(),
                None => format!("not an object: {}", error.to_string_lossy()),
            });
        })));
        rt.with(|ctx| {
            let caught = ctx.eval::<(), _>(
                r#"
                (async () => { throw new Error("rejected") })();
                (async () => { throw new Error("handled") })().catch(() => {});
                setTimeout(() => { throw new Error("from a timer") }, 1);
                setTimeout(() => { throw 42 }, 2);
                throw new Error("caught")
            "#,
            );
            assert!(caught.catch(&ctx).is_err());
            ctx.run_until_idle();
            // The event loop goes on after errors that nothing handles.
            let timer: Promise = ctx.eval("new Promise((resolve) => setTimeout(resolve, 1, 'still here'))").unwrap();
            assert_eq!(timer.finish::<String>().unwrap(), "still here");
        });
        rt.set_error_hook(None);
        assert_eq!(*errors.lock().unwrap(), ["rejected", "from a timer", "not an object: 42"]);
    })
}

/// The hook does not get that error too, and the process goes on.
#[test]
fn report_an_error_from_the_error_hook() {
    use std::cell::Cell;
    use std::rc::Rc;

    js_thread(|| {
        let calls = Rc::new(Cell::new(0));
        let rt = Runtime::new().unwrap();
        let count = calls.clone();
        rt.set_error_hook(Some(Box::new(move |ctx, _error| {
            count.set(count.get() + 1);
            let error = ctx.eval::<(), _>("throw new Error('expected on stderr: from the error hook')").unwrap_err();
            ctx.report_error(error);
        })));
        rt.with(|ctx| {
            ctx.eval::<(), _>("setTimeout(() => { throw new Error('the first') }, 1)").unwrap();
            ctx.run_until_idle();
            let timer: Promise = ctx.eval("new Promise((resolve) => setTimeout(resolve, 1, 'still here'))").unwrap();
            assert_eq!(timer.finish::<String>().unwrap(), "still here");
        });
        rt.set_error_hook(None);
        assert_eq!(calls.get(), 1);
    })
}

/// Bun's loop cannot run inside itself.
#[test]
fn no_event_loop_inside_a_host_function() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.with(|ctx| {
            let run = Function::new(ctx, move || matches!(rt.run_eval_source("1"), Err(rbun::Error::WouldBlock))).unwrap();
            assert!(run.call::<_, bool>(()).unwrap());
        });
    })
}

#[test]
#[should_panic(expected = "finish_process was called inside a function that script called")]
fn finish_process_inside_a_host_function() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.with(|ctx| {
            let finish = Function::new(ctx, move || -> () { rt.finish_process() }).unwrap();
            let _ = finish.call::<_, ()>(());
        });
    })
}

/// Some of what Rust offers is made by script, when it is used first.
#[test]
fn script_cannot_change_what_rust_uses() {
    test_with(|ctx| {
        ctx.eval::<(), _>(
            "globalThis.original = Symbol.iterator;
            JSON.stringify = () => 'changed';
            globalThis.JSON = { stringify: () => 'changed' };
            globalThis.Symbol = { iterator: 'changed' };",
        )
        .unwrap();
        let json = ctx.json_stringify_replacer_space(vec![1, 2], (), 1).unwrap().unwrap();
        assert_eq!(json.to_string().unwrap(), "[\n 1,\n 2\n]");
        ctx.globals().set("symbol", rbun::Symbol::iterator(ctx)).unwrap();
        assert!(ctx.eval::<bool, _>("symbol === original").unwrap());
        let items: rbun::JsIterator<i32> = ctx.eval("[1, 2]").unwrap();
        assert_eq!(items.map(Result::unwrap).collect::<Vec<_>>(), [1, 2]);
        ctx.globals().set("items", rbun::Iterable::from([3, 4])).unwrap();
        assert_eq!(ctx.eval::<Vec<i32>, _>("[...items]").unwrap(), [3, 4]);
    });
}
