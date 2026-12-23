//! Ported from rquickjs-core `src/value/function.rs`.

mod common;

use approx::assert_abs_diff_eq as assert_approx_eq;
use common::{js_thread, test_with};
use rbun::prelude::*;
use rbun::{Context, Error, Exception, FromJs, Function, Object, Runtime, Type, Value};
use std::string::String as StdString;

#[test]
fn call_js_fn_with_no_args_and_no_return() {
    test_with(|ctx| {
        let f: Function = ctx.eval("() => {}").unwrap();

        let _: () = ().apply(&f).unwrap();
        let _: () = f.call(()).unwrap();
    })
}

#[test]
fn call_js_fn_with_no_args_and_return() {
    test_with(|ctx| {
        let f: Function = ctx.eval("() => 42").unwrap();

        let res: i32 = ().apply(&f).unwrap();
        assert_eq!(res, 42);

        let res: i32 = f.call(()).unwrap();
        assert_eq!(res, 42);
    })
}

#[test]
fn call_js_fn_with_1_arg_and_return() {
    test_with(|ctx| {
        let f: Function = ctx.eval("a => a + 4").unwrap();

        let res: i32 = (3,).apply(&f).unwrap();
        assert_eq!(res, 7);

        let res: i32 = f.call((1,)).unwrap();
        assert_eq!(res, 5);
    })
}

#[test]
fn call_js_fn_with_2_args_and_return() {
    test_with(|ctx| {
        let f: Function = ctx.eval("(a, b) => a * b + 4").unwrap();

        let res: i32 = (3, 4).apply(&f).unwrap();
        assert_eq!(res, 16);

        let res: i32 = f.call((5, 1)).unwrap();
        assert_eq!(res, 9);
    })
}

#[test]
fn call_js_fn_with_var_args_and_return() {
    let res: Vec<i8> = test_with(|ctx| {
        let func: Function = ctx
            .eval(
                r#"
              (...x) => [x.length, ...x]
            "#,
            )
            .unwrap();
        func.call((Rest(vec![1, 2, 3]),)).unwrap()
    });
    assert_eq!(res.len(), 4);
    assert_eq!(res[0], 3);
    assert_eq!(res[1], 1);
    assert_eq!(res[2], 2);
    assert_eq!(res[3], 3);
}

#[test]
fn call_js_fn_with_rest_args_and_return() {
    let res: Vec<i8> = test_with(|ctx| {
        let func: Function = ctx
            .eval(
                r#"
              (a, b, ...x) => [a, b, x.length, ...x]
            "#,
            )
            .unwrap();
        func.call((-2, -1, Rest(vec![1, 2]))).unwrap()
    });
    assert_eq!(res.len(), 5);
    assert_eq!(res[0], -2);
    assert_eq!(res[1], -1);
    assert_eq!(res[2], 2);
    assert_eq!(res[3], 1);
    assert_eq!(res[4], 2);
}

#[test]
fn call_js_fn_with_no_args_and_throw() {
    test_with(|ctx| {
        let f: Function = ctx.eval("() => { throw new Error('unimplemented'); }").unwrap();

        if let Err(Error::Exception) = f.call::<_, ()>(()) {
            let exception = Exception::from_js(&ctx, ctx.catch()).unwrap();
            assert_eq!(exception.message().as_deref(), Some("unimplemented"));
        } else {
            panic!("Should throws");
        }
    })
}

#[test]
fn call_js_fn_with_this_and_no_args_and_return() {
    test_with(|ctx| {
        let f: Function = ctx.eval("function f() { return this.val; } f").unwrap();
        let obj = Object::new(ctx).unwrap();
        obj.set("val", 42).unwrap();

        let res: i32 = (This(obj.clone()),).apply(&f).unwrap();
        assert_eq!(res, 42);
        let res: i32 = f.call((This(obj),)).unwrap();
        assert_eq!(res, 42);
    })
}

#[test]
fn call_js_fn_with_this_and_1_arg_and_return() {
    test_with(|ctx| {
        let f: Function = ctx.eval("function f(a) { return this.val * a; } f").unwrap();
        let obj = Object::new(ctx).unwrap();
        obj.set("val", 3).unwrap();

        let res: i32 = (This(obj.clone()), 2).apply(&f).unwrap();
        assert_eq!(res, 6);
        let res: i32 = f.call((This(obj), 3)).unwrap();
        assert_eq!(res, 9);
    })
}

#[test]
fn call_js_fn_with_1_arg_deferred() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        // The thread's runtime may have pending bun work from earlier tests;
        // only deferred calls are asserted on.
        ctx.with(|ctx| {
            let g = ctx.globals();
            let f: Function = ctx.eval("(obj) => { obj.called_deferred = true; }").unwrap();
            f.defer((g.clone(),)).unwrap();
            let c: Value = g.get("called_deferred").unwrap();
            assert_eq!(c.type_of(), Type::Undefined);
        });
        assert!(rt.is_job_pending());
        rt.execute_pending_job().unwrap();
        ctx.with(|ctx| {
            let g = ctx.globals();
            let c: Value = g.get("called_deferred").unwrap();
            assert_eq!(c.type_of(), Type::Bool);
        });
    })
}

fn test() {
    println!("test");
}

#[test]
fn static_callback() {
    test_with(|ctx| {
        let f = Function::new(ctx, test).unwrap();
        f.set_name("test").unwrap();
        let eval: Function = ctx.eval("a => { a() }").unwrap();
        (f.clone(),).apply::<()>(&eval).unwrap();
        f.call::<_, ()>(()).unwrap();

        let name: StdString = f.clone().into_inner().get("name").unwrap();
        assert_eq!(name, "test");

        let get_name: Function = ctx.eval("a => a.name").unwrap();
        let name: StdString = get_name.call((f.clone(),)).unwrap();
        assert_eq!(name, "test");
    })
}

#[test]
fn const_callback() {
    use std::sync::{Arc, Mutex};
    test_with(|ctx| {
        #[allow(clippy::mutex_atomic)]
        let called = Arc::new(Mutex::new(false));
        let called_clone = called.clone();
        let f = Function::new(ctx, move || {
            (*called_clone.lock().unwrap()) = true;
        })
        .unwrap();
        f.set_name("test").unwrap();

        let eval: Function = ctx.eval("a => { a() }").unwrap();
        eval.call::<_, ()>((f.clone(),)).unwrap();
        f.call::<_, ()>(()).unwrap();
        assert!(*called.lock().unwrap());

        let name: StdString = f.clone().into_inner().get("name").unwrap();
        assert_eq!(name, "test");

        let get_name: Function = ctx.eval("a => a.name").unwrap();
        let name: StdString = get_name.call((f.clone(),)).unwrap();
        assert_eq!(name, "test");
    })
}

#[test]
fn mutable_callback() {
    test_with(|ctx| {
        let mut v = 0;
        let f = Function::new(
            ctx,
            MutFn::new(move || {
                v += 1;
                v
            }),
        )
        .unwrap();
        f.set_name("test").unwrap();

        let eval: Function = ctx.eval("a => a()").unwrap();
        assert_eq!(eval.call::<_, i32>((f.clone(),)).unwrap(), 1);
        assert_eq!(eval.call::<_, i32>((f.clone(),)).unwrap(), 2);
        assert_eq!(eval.call::<_, i32>((f.clone(),)).unwrap(), 3);

        let name: StdString = f.clone().into_inner().get("name").unwrap();
        assert_eq!(name, "test");

        let get_name: Function = ctx.eval("a => a.name").unwrap();
        let name: StdString = get_name.call((f.clone(),)).unwrap();
        assert_eq!(name, "test");
    })
}

#[test]
#[should_panic(expected = "Error borrowing function: can't borrow a value as it is already borrowed")]
fn recursively_called_mutable_callback() {
    test_with(|ctx| {
        let mut v = 0;
        let f = Function::new(
            ctx,
            MutFn::new(move |ctx: rbun::Ctx| {
                v += 1;
                ctx.globals()
                    .get::<_, Function>("foo_recursive")
                    .unwrap()
                    .call::<_, ()>(())
                    .catch(&ctx)
                    .unwrap();
                v
            }),
        )
        .unwrap();
        ctx.globals().set("foo_recursive", f.clone()).unwrap();
        f.call::<_, ()>(()).unwrap();
    })
}

#[test]
#[should_panic(expected = "Error borrowing function: tried to use a value, which can only be used once, again.")]
fn repeatedly_called_once_callback() {
    test_with(|ctx| {
        let mut v = 0;
        let f = Function::new(
            ctx,
            OnceFn::from(move || {
                v += 1;
                v
            }),
        )
        .unwrap();
        ctx.globals().set("foo_once", f.clone()).unwrap();
        f.call::<_, ()>(()).catch(&ctx).unwrap();
        f.call::<_, ()>(()).catch(&ctx).unwrap();
    })
}

#[test]
fn multiple_const_callbacks() {
    test_with(|ctx| {
        let globals = ctx.globals();
        globals.set("one", Func::new(|| 1f64)).unwrap();
        globals.set("neg", Func::new(|a: f64| -a)).unwrap();
        globals.set("add", Func::new(|a: f64, b: f64| a + b)).unwrap();

        let r: f64 = ctx.eval("neg(add(one(), 2))").unwrap();
        assert_approx_eq!(r, -3.0);
    })
}

#[test]
fn mutable_callback_which_can_fail() {
    test_with(|ctx| {
        let globals = ctx.globals();
        let mut id_alloc = 0;
        globals
            .set(
                "new_id",
                Func::from(MutFn::from(move || {
                    id_alloc += 1;
                    if id_alloc < 4 { Ok(id_alloc) } else { Err(Error::Unknown) }
                })),
            )
            .unwrap();

        let id: u32 = ctx.eval("new_id()").unwrap();
        assert_eq!(id, 1);
        let id: u32 = ctx.eval("new_id()").unwrap();
        assert_eq!(id, 2);
        let id: u32 = ctx.eval("new_id()").unwrap();
        assert_eq!(id, 3);
        let _err = ctx.eval::<u32, _>("new_id()").unwrap_err();
    })
}

#[test]
fn mutable_callback_with_ctx_which_reads_globals() {
    test_with(|ctx| {
        let globals = ctx.globals();
        let mut id_alloc = 0;
        globals
            .set(
                "new_id2",
                Func::from(MutFn::from(move |ctx: rbun::Ctx| {
                    let initial: Option<u32> = ctx.globals().get("initial_id")?;
                    if let Some(initial) = initial {
                        id_alloc += 1;
                        Ok(id_alloc + initial)
                    } else {
                        Err(Error::Unknown)
                    }
                })),
            )
            .unwrap();

        let _err = ctx.eval::<u32, _>("new_id2()").unwrap_err();
        globals.set("initial_id", 10).unwrap();

        let id: u32 = ctx.eval("new_id2()").unwrap();
        assert_eq!(id, 11);
        let id: u32 = ctx.eval("new_id2()").unwrap();
        assert_eq!(id, 12);
        let id: u32 = ctx.eval("new_id2()").unwrap();
        assert_eq!(id, 13);
    })
}

#[test]
fn call_rust_fn_with_ctx_and_value() {
    test_with(|ctx| {
        let func = Func::from(|ctx, val| {
            struct Args<'js>(rbun::Ctx<'js>, Value<'js>);
            let Args(ctx, val) = Args(ctx, val);
            ctx.globals().set("test_str", val).unwrap();
        });
        ctx.globals().set("test_fn", func).unwrap();
        ctx.eval::<(), _>(
            r#"
              test_fn("test_str")
            "#,
        )
        .unwrap();
        let val: StdString = ctx.globals().get("test_str").unwrap();
        assert_eq!(val, "test_str");
    });
}

#[test]
fn call_rust_fn_with_this_and_args() {
    let res: f64 = test_with(|ctx| {
        let func = Function::new(ctx, |this: This<Object>, a: f64, b: f64| {
            let x: f64 = this.get("x").unwrap();
            let y: f64 = this.get("y").unwrap();
            this.set("r", a * x + b * y).unwrap();
        })
        .unwrap();
        ctx.globals().set("test_fn_this", func).unwrap();
        ctx.eval(
            r#"
              let test_obj = { x: 1, y: 2 };
              test_fn_this.call(test_obj, 3, 4);
              test_obj.r
            "#,
        )
        .unwrap()
    });
    assert_eq!(res, 11.0);
}

#[test]
fn apply_rust_fn_with_this_and_args() {
    let res: f32 = test_with(|ctx| {
        let func = Function::new(ctx, |this: This<Object>, x: f32, y: f32| {
            let a: f32 = this.get("a").unwrap();
            let b: f32 = this.get("b").unwrap();
            a * x + b * y
        })
        .unwrap();
        ctx.globals().set("test_fn_apply", func).unwrap();
        ctx.eval(
            r#"
              let test_obj2 = { a: 1, b: 2 };
              test_fn_apply.apply(test_obj2, [3, 4])
            "#,
        )
        .unwrap()
    });
    assert_eq!(res, 11.0);
}

#[test]
fn bind_rust_fn_with_this_and_call_with_args() {
    let res: f32 = test_with(|ctx| {
        let func = Function::new(ctx, |this: This<Object>, x: f32, y: f32| {
            let a: f32 = this.get("a").unwrap();
            let b: f32 = this.get("b").unwrap();
            a * x + b * y
        })
        .unwrap();
        ctx.globals().set("test_fn_bind", func).unwrap();
        ctx.eval(
            r#"
              let test_obj3 = { a: 1, b: 2 };
              test_fn_bind.bind(test_obj3)(3, 4)
            "#,
        )
        .unwrap()
    });
    assert_eq!(res, 11.0);
}

#[test]
fn call_rust_fn_with_var_args() {
    let res: Vec<i8> = test_with(|ctx| {
        let func = Function::new(ctx, |args: Rest<i8>| {
            use std::iter::once;
            once(args.len() as i8).chain(args.iter().cloned()).collect::<Vec<_>>()
        })
        .unwrap();
        ctx.globals().set("test_fn_var", func).unwrap();
        ctx.eval(
            r#"
              test_fn_var(1, 2, 3)
            "#,
        )
        .unwrap()
    });
    assert_eq!(res.len(), 4);
    assert_eq!(res[0], 3);
    assert_eq!(res[1], 1);
    assert_eq!(res[2], 2);
    assert_eq!(res[3], 3);
}

#[test]
fn call_rust_fn_with_rest_args() {
    let res: Vec<i8> = test_with(|ctx| {
        let func = Function::new(ctx, |arg1: i8, arg2: i8, args: Rest<i8>| {
            use std::iter::once;
            once(arg1)
                .chain(once(arg2))
                .chain(once(args.len() as i8))
                .chain(args.iter().cloned())
                .collect::<Vec<_>>()
        })
        .unwrap();
        ctx.globals().set("test_fn_rest", func).unwrap();
        ctx.eval(
            r#"
              test_fn_rest(-2, -1, 1, 2)
            "#,
        )
        .unwrap()
    });
    assert_eq!(res.len(), 5);
    assert_eq!(res[0], -2);
    assert_eq!(res[1], -1);
    assert_eq!(res[2], 2);
    assert_eq!(res[3], 1);
    assert_eq!(res[4], 2);
}

#[test]
fn js_fn_wrappers() {
    test_with(|ctx| {
        let global = ctx.globals();
        global
            .set("cat", Func::from(|a: StdString, b: StdString| format!("{a}{b}")))
            .unwrap();
        let res: StdString = ctx.eval("cat(\"foo\", \"bar\")").unwrap();
        assert_eq!(res, "foobar");

        let mut log = Vec::<StdString>::new();
        global
            .set(
                "log",
                Func::from(MutFn::from(move |msg: StdString| {
                    log.push(msg);
                    log.len() as u32
                })),
            )
            .unwrap();
        let n: u32 = ctx.eval("log(\"foo\") + log(\"bar\")").unwrap();
        assert_eq!(n, 3);
    });
}

// ─── rbun's own ───

fn message(ctx: &rbun::Ctx, result: rbun::Result<Value>) -> StdString {
    rbun::format_error(ctx, result.unwrap_err())
}

/// The number of arguments is checked before any of them is converted, and an
/// argument that has the wrong type is named.
#[test]
fn errors_in_arguments() {
    test_with(|ctx| {
        let globals = ctx.globals();
        globals.set("args_two", Function::new(ctx, |a: i32, b: rbun::Opt<StdString>| format!("{a}{:?}", b.0)).unwrap().with_name("two").unwrap()).unwrap();
        assert_eq!(ctx.eval::<StdString, _>("args_two(1) + args_two(1, 'b') + args_two(1, undefined) + args_two(1, 'b', 3)").unwrap(), "1None1Some(\"b\")1None1Some(\"b\")");
        let missing = message(&ctx, ctx.eval("args_two()"));
        assert!(missing.contains("TypeError") && missing.contains("at least 1") && !missing.contains("184467"), "{missing}");
        let wrong = message(&ctx, ctx.eval("args_two('text')"));
        assert!(wrong.contains("TypeError") && wrong.contains("string"), "{wrong}");
        // A class of error for each kind of failure.
        assert!(ctx.eval::<bool, _>("try { args_two() } catch (error) { error instanceof TypeError }").unwrap());
    })
}

/// A panic goes through the script to the Rust code that called it.
#[test]
fn a_panic_goes_through_script() {
    test_with(|ctx| {
        ctx.globals().set("panics", Func::from(|| -> i32 { panic!("through script") })).unwrap();
        let run = |source: &'static str| {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.eval::<Value, _>(source).map(drop)));
            *result.unwrap_err().downcast::<&str>().unwrap()
        };
        assert_eq!(run("panics()"), "through script");
        // Script cannot catch it and go on as if nothing happened.
        assert_eq!(run("try { panics() } catch {}"), "through script");
        assert_eq!(run("[1].map(() => panics())"), "through script");
        assert_eq!(run("({ get a() { return panics() } }).a"), "through script");
        assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2);
    })
}

/// Functions made by Rust are collected with everything they hold.
#[test]
fn functions_are_collected() {
    use std::rc::Rc;
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.with(|ctx| {
            let shared = Rc::new(());
            for _ in 0..500 {
                let shared = shared.clone();
                let function = Function::new(ctx, move || Rc::strong_count(&shared)).unwrap();
                assert!(function.call::<_, usize>(()).unwrap() > 1);
            }
            for _ in 0..5 {
                ctx.eval::<(), _>("for (let i = 0; i < 1e4; i++) ({ i })").unwrap();
                ctx.run_gc();
            }
            // The collector is conservative: a few may still look referenced.
            assert!(Rc::strong_count(&shared) < 20, "{} are left", Rc::strong_count(&shared) - 1);
        })
    })
}

#[test]
fn this_is_what_script_passed() {
    test_with(|ctx| {
        ctx.globals().set("this_type", Func::from(|this: This<Value>| this.0.type_name())).unwrap();
        assert_eq!(ctx.eval::<StdString, _>("[this_type(), this_type.call(null), this_type.call('text'), this_type.call(1), this_type.call({})].join()").unwrap(), "undefined,null,string,int,object");
    })
}

#[test]
fn functions_look_like_functions() {
    test_with(|ctx| {
        let function = Function::new(ctx, |_a: i32, _b: i32| ()).unwrap().with_name("named").unwrap();
        ctx.globals().set("looks", function).unwrap();
        assert_eq!(ctx.eval::<StdString, _>("[looks.name, looks.length, typeof looks, 'prototype' in looks, looks instanceof Function].join()").unwrap(), "named,2,function,false,true");
        assert!(message(&ctx, ctx.eval("new looks()")).contains("TypeError"));
        assert!(ctx.eval::<Function, _>("({})").is_err());
    })
}

/// A function that calls itself without end is an error, not a crash.
#[test]
fn endless_recursion_through_rust() {
    test_with(|ctx| {
        ctx.globals().set("recurse", Func::from(|f: Function<'_>| -> rbun::Result<()> { f.call(()) })).unwrap();
        let error = message(&ctx, ctx.eval("const again = () => recurse(again); again()"));
        assert!(error.contains("RangeError"), "{error}");
        assert_eq!(ctx.eval::<i32, _>("1 + 1").unwrap(), 2);
    })
}

#[test]
fn errors_keep_their_identity() {
    test_with(|ctx| {
        ctx.globals().set("fails", Func::from(|ctx: rbun::Ctx<'_>, f: Function<'_>| -> rbun::Result<()> { f.call::<_, ()>(()).catch(&ctx).map_err(|error| error.throw(&ctx)) })).unwrap();
        assert!(ctx.eval::<bool, _>("const mine = new Error('mine'); try { fails(() => { throw mine }) } catch (error) { error === mine }").unwrap());
        assert!(ctx.eval::<bool, _>("try { fails(() => { throw undefined }) } catch (error) { error === undefined }").unwrap());
        // An error from Rust becomes one that script can catch.
        ctx.globals().set("io_fails", Func::from(|| -> rbun::Result<()> { Err(Error::Io(std::io::Error::other("the disk is gone"))) })).unwrap();
        let text: StdString = ctx.eval("try { io_fails() } catch (error) { String(error instanceof Error) + error.message }").unwrap();
        assert!(text.starts_with("true") && text.contains("the disk is gone"), "{text}");
    })
}

/// A function that Rust calls again and again is called more directly. It has to take any
/// arguments as before, too few and too many of them included.
#[test]
fn repeated_calls_with_any_number_of_arguments() {
    fn call<'js>(function: &Function<'js>, numbers: &[i32]) -> StdString {
        let mut arguments = rbun::function::Args::new(function.ctx().clone(), numbers.len());
        arguments.push_args(numbers.iter().copied()).unwrap();
        arguments.apply(function).unwrap()
    }
    test_with(|ctx| {
        let count: Function = ctx.eval("(function (a, b, c) { return [arguments.length, a, b, c].join() })").unwrap();
        let rest: Function = ctx.eval("((...all) => all.join())").unwrap();
        let default: Function = ctx.eval("((a, b = a + 1) => a + b)").unwrap();
        for _ in 0..200 {
            assert_eq!(call(&count, &[]), "0,,,");
            assert_eq!(call(&count, &[1]), "1,1,,");
            assert_eq!(call(&count, &[1, 2, 3]), "3,1,2,3");
            assert_eq!(call(&count, &[1, 2, 3, 4, 5, 6]), "6,1,2,3");
            assert_eq!(call(&count, &[1, 2, 3, 4, 5, 6, 7, 8]), "8,1,2,3");
            assert_eq!(call(&rest, &[1, 2, 3, 4, 5, 6, 7, 8]), "1,2,3,4,5,6,7,8");
            assert_eq!(call(&rest, &[]), "");
            assert_eq!(default.call::<_, i32>((1,)).unwrap(), 3);
            assert_eq!(default.call::<_, i32>((1, 5)).unwrap(), 6);
        }
    })
}

/// More functions than there are links, of every kind, with collections in between.
#[test]
fn repeated_calls_of_many_functions() {
    test_with(|ctx| {
        let sources = [
            "((n) => n + 1)",
            "(function (n) { return (this === undefined || this === globalThis ? 0 : 100) + n + 1 })",
            "(function (n) { 'use strict'; return this === undefined ? n + 1 : 0 })",
            "((n) => n + 1).bind(null)",
            "new Proxy((n) => n + 1, {})",
            "Math.max.bind(null, 1)",
            "((n) => { let sum = 1; for (let i = 0; i < 100; i++) sum += i % 2 ? 1 : -1; return n + sum })",
            "(() => { let by = 1; return (n) => n + by })()",
            "({ add(n) { return n + 1 } }).add",
            "eval('(n) => n + 1')",
            "new Function('n', 'return n + 1')",
        ];
        let functions: Vec<Function> = sources.iter().map(|source| ctx.eval(*source).unwrap()).collect();
        for round in 0..30 {
            for (function, source) in functions.iter().zip(sources) {
                for n in 1..6 {
                    let expected = if source.starts_with("Math") { n } else { n + 1 };
                    assert_eq!(function.call::<_, i32>((n,)).unwrap(), expected, "{source}");
                }
            }
            if round % 10 == 5 {
                ctx.run_gc();
            }
        }
        // Not a function that can be called without `new`, and one that says it is an error.
        let class: Function = ctx.eval("(class {})").unwrap();
        for _ in 0..4 {
            assert!(message(&ctx, class.call(())).contains("TypeError"));
        }
    })
}

/// A throw leaves nothing behind for the calls that follow.
#[test]
fn repeated_calls_that_throw() {
    test_with(|ctx| {
        let odd: Function = ctx.eval("((n) => { if (n % 2) throw new RangeError('odd ' + n); return n })").unwrap();
        for n in 0..100 {
            let result = odd.call::<_, i32>((n,));
            if n % 2 == 0 {
                assert_eq!(result.unwrap(), n);
            } else {
                assert!(message(&ctx, result.map(|_| Value::new_undefined(ctx))).contains(&format!("odd {n}")));
            }
        }
    })
}

/// Script calls Rust, which calls script: jobs wait until the outermost call returns.
#[test]
fn jobs_run_after_the_outermost_call() {
    test_with(|ctx| {
        ctx.eval::<(), _>("globalThis.log = []; globalThis.job = (name) => { Promise.resolve().then(() => log.push(name)) }").unwrap();
        let inner: Function = ctx.eval("(() => { job('inner'); return log.length })").unwrap();
        let quiet: Function = ctx.eval("(() => log.length)").unwrap();
        let saved = inner.clone();
        ctx.globals()
            .set("through_rust", Func::from(move |f: Function<'_>| -> rbun::Result<i32> { f.call::<_, i32>(()) }))
            .unwrap();
        let outer: Function = ctx.eval("((f) => { job('outer'); const before = [through_rust(f), through_rust(() => 0), log.length]; job('end'); return before.join() })").unwrap();
        for _ in 0..20 {
            ctx.eval::<(), _>("log.length = 0").unwrap();
            assert_eq!(outer.call::<_, StdString>((saved.clone(),)).unwrap(), "0,0,0");
            // Every job has run by the time the call returns to Rust.
            assert_eq!(quiet.call::<_, i32>(()).unwrap(), 3);
            assert_eq!(ctx.eval::<StdString, _>("log.join()").unwrap(), "outer,inner,end");
        }
        // And without a job in between, one that comes later still runs.
        for n in 0..5 {
            ctx.eval::<(), _>("log.length = 0").unwrap();
            assert_eq!(quiet.call::<_, i32>(()).unwrap(), 0, "{n}");
            assert_eq!(inner.call::<_, i32>(()).unwrap(), 0);
            assert_eq!(quiet.call::<_, i32>(()).unwrap(), 1);
        }
    })
}

/// `process.nextTick` is not a job of the engine, and a context that `enterWith` sets
/// ends with the call.
#[test]
fn ticks_and_async_contexts_after_a_call() {
    test_with(|ctx| {
        ctx.eval::<(), _>("globalThis.ticks = 0; globalThis.storage = new (process.getBuiltinModule('node:async_hooks').AsyncLocalStorage)()").unwrap();
        let tick: Function = ctx.eval("(() => { process.nextTick(() => { ticks++ }) })").unwrap();
        let ticks: Function = ctx.eval("(() => ticks)").unwrap();
        for n in 0..10 {
            assert_eq!(ticks.call::<_, i32>(()).unwrap(), n);
            tick.call::<_, ()>(()).unwrap();
        }
        let enter: Function = ctx.eval("((value) => { storage.enterWith(value); return storage.getStore() })").unwrap();
        let store: Function = ctx.eval("(() => storage.getStore() ?? -1)").unwrap();
        for n in 0..5 {
            assert_eq!(store.call::<_, i32>(()).unwrap(), -1);
            assert_eq!(enter.call::<_, i32>((n,)).unwrap(), n);
            assert_eq!(store.call::<_, i32>(()).unwrap(), -1);
        }
    })
}

/// A `WeakRef` keeps its target only until the call is over.
#[test]
fn weak_references_after_a_call() {
    test_with(|ctx| {
        ctx.eval::<(), _>("globalThis.weak = []").unwrap();
        let make: Function = ctx.eval("(() => { weak.push(new WeakRef({ big: new Array(100).fill(1) })) })").unwrap();
        for _ in 0..50 {
            make.call::<_, ()>(()).unwrap();
        }
        ctx.run_gc();
        let alive: i32 = ctx.eval("weak.filter((it) => it.deref() !== undefined).length").unwrap();
        // The collector is conservative about what is on the stack.
        assert!(alive < 10, "{alive} are alive");
    })
}
