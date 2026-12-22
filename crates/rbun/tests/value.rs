//! Ported from rquickjs-core `src/value/{object,array,string,bigint,symbol}.rs`,
//! `src/value.rs`, `src/value/convert/{into,from}.rs` and
//! `src/value/atom/predefined.rs`.

mod common;

use common::test_with;
use rbun::prelude::*;
use rbun::{Array, Atom, BigInt, Context, Function, IntoAtom, Object, PredefinedAtom, Runtime, String as JsString, Symbol, Type, Value};
use std::string::String as StdString;

// ─── object.rs ───

#[test]
fn object_from_javascript() {
    test_with(|ctx| {
        let val: Object = ctx
            .eval(
                r#"
            let obj = {};
            obj['a'] = 3;
            obj[3] = 'a';
            obj
        "#,
            )
            .unwrap();

        let text: StdString = val.get(3).unwrap();
        assert_eq!(text, "a");
        let int: i32 = val.get("a").unwrap();
        assert_eq!(int, 3);
        let int: StdString = val.get(3).unwrap();
        assert_eq!(int, "a");
        val.set("hallo", "foo").unwrap();
        let text: StdString = val.get("hallo").unwrap();
        assert_eq!(text, "foo".to_string());
        val.remove("hallo").unwrap();
        let text: Option<StdString> = val.get("hallo").unwrap();
        assert_eq!(text, None);
    });
}

#[test]
fn object_types() {
    test_with(|ctx| {
        let val: Object = ctx
            .eval(
                r#"
            let array_3 = [];
            array_3[3] = "foo";
            array_3[99] = 4;
            ({
                array_1: [0,1,2,3,4,5],
                array_2: [0,"foo",{},undefined,4,5],
                array_3: array_3,
                func_1: () => 1,
                func_2: function(){ return "foo"},
                obj_1: {
                    a: 1,
                    b: "foo",
                },
            })
            "#,
            )
            .unwrap();
        assert!(val.get::<_, Object>("array_1").unwrap().is_array());
        assert!(val.get::<_, Object>("array_2").unwrap().is_array());
        assert!(val.get::<_, Object>("array_3").unwrap().is_array());
        assert!(val.get::<_, Object>("func_1").unwrap().is_function());
        assert!(val.get::<_, Object>("func_2").unwrap().is_function());
        assert!(!val.get::<_, Object>("obj_1").unwrap().is_function());
        assert!(!val.get::<_, Object>("obj_1").unwrap().is_array());
    })
}

#[test]
fn own_keys_iter() {
    test_with(|ctx| {
        let val: Object = ctx
            .eval(
                r#"
               ({
                 123: 123,
                 str: "abc",
                 arr: [],
                 '': undefined,
               })
            "#,
            )
            .unwrap();
        let keys = val.keys().collect::<rbun::Result<Vec<StdString>>>().unwrap();
        assert_eq!(keys.len(), 4);
        assert_eq!(keys[0], "123");
        assert_eq!(keys[1], "str");
        assert_eq!(keys[2], "arr");
        assert_eq!(keys[3], "");
    })
}

#[test]
fn own_props_iter() {
    test_with(|ctx| {
        let val: Object = ctx
            .eval(
                r#"
               ({
                 123: "",
                 str: "abc",
                 '': "def",
               })
            "#,
            )
            .unwrap();
        let pairs = val.props().collect::<rbun::Result<Vec<(StdString, StdString)>>>().unwrap();
        assert_eq!(pairs.len(), 3);
        assert_eq!(pairs[0].0, "123");
        assert_eq!(pairs[0].1, "");
        assert_eq!(pairs[1].0, "str");
        assert_eq!(pairs[1].1, "abc");
        assert_eq!(pairs[2].0, "");
        assert_eq!(pairs[2].1, "def");
    })
}

#[test]
fn object_into_iter() {
    test_with(|ctx| {
        let val: Object = ctx
            .eval(
                r#"
               ({
                 123: 123,
                 str: "abc",
                 arr: [],
                 '': undefined,
               })
            "#,
            )
            .unwrap();
        let pairs = val.into_iter().collect::<rbun::Result<Vec<_>>>().unwrap();
        assert_eq!(pairs.len(), 4);
        assert_eq!(pairs[0].0.clone().to_string().unwrap(), "123");
        assert_eq!(i32::from_js(&ctx, pairs[0].1.clone()).unwrap(), 123);
        assert_eq!(pairs[1].0.clone().to_string().unwrap(), "str");
        assert_eq!(StdString::from_js(&ctx, pairs[1].1.clone()).unwrap(), "abc");
        assert_eq!(pairs[2].0.clone().to_string().unwrap(), "arr");
        assert_eq!(Array::from_js(&ctx, pairs[2].1.clone()).unwrap().len(), 0);
        assert_eq!(pairs[3].0.clone().to_string().unwrap(), "");
        assert_eq!(Undefined::from_js(&ctx, pairs[3].1.clone()).unwrap(), Undefined);
    })
}

#[test]
fn iter_take() {
    test_with(|ctx| {
        let val: Object = ctx
            .eval(
                r#"
               ({
                 123: 123,
                 str: "abc",
                 arr: [],
                 '': undefined,
               })
            "#,
            )
            .unwrap();
        let keys = val.keys().take(1).collect::<rbun::Result<Vec<StdString>>>().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(keys[0], "123");
    })
}

#[test]
fn object_collect_js() {
    test_with(|ctx| {
        let object = [("a", "bc"), ("$_", ""), ("", "xyz")]
            .iter()
            .cloned()
            .collect_js::<Object>(&ctx)
            .unwrap();
        assert_eq!(StdString::from_js(&ctx, object.get("a").unwrap()).unwrap(), "bc");
        assert_eq!(StdString::from_js(&ctx, object.get("$_").unwrap()).unwrap(), "");
        assert_eq!(StdString::from_js(&ctx, object.get("").unwrap()).unwrap(), "xyz");
    })
}

// ─── array.rs ───

#[test]
fn array_from_javascript() {
    test_with(|ctx| {
        let val: Array = ctx
            .eval(
                r#"
            let a = [1,2,3,4,10,"b"]
            a[6] = {}
            a[10] = () => {"hallo"};
            a
            "#,
            )
            .unwrap();
        assert_eq!(val.len(), 11);
        assert_eq!(val.get::<i32>(3).unwrap(), 4);
        assert_eq!(val.get::<i32>(4).unwrap(), 10);
        let _six: Object = val.get(6).unwrap();
    });
}

#[test]
fn array_into_object() {
    test_with(|ctx| {
        let val: Array = ctx
            .eval(
                r#"
            let a2 = [1,2,3];
            a2
        "#,
            )
            .unwrap();
        let object = val.into_object();
        assert_eq!(object.get::<_, i32>(0).unwrap(), 1);
    })
}

#[test]
fn array_into_iter() {
    test_with(|ctx| {
        let val: Array = ctx
            .eval(
                r#"
                  [1,'abcd',true]
                "#,
            )
            .unwrap();
        let elems: Vec<_> = val.into_iter().collect::<rbun::Result<_>>().unwrap();
        assert_eq!(elems.len(), 3);
        assert_eq!(i8::from_js(&ctx, elems[0].clone()).unwrap(), 1);
        assert_eq!(StdString::from_js(&ctx, elems[1].clone()).unwrap(), "abcd");
        assert!(bool::from_js(&ctx, elems[2].clone()).unwrap());
    })
}

#[test]
fn array_iter() {
    test_with(|ctx| {
        let val: Array = ctx
            .eval(
                r#"
                  ["a", 'b', '', "cdef"]
                "#,
            )
            .unwrap();
        let elems: Vec<StdString> = val.iter().collect::<rbun::Result<_>>().unwrap();
        assert_eq!(elems.len(), 4);
        assert_eq!(elems[0], "a");
        assert_eq!(elems[1], "b");
        assert_eq!(elems[2], "");
        assert_eq!(elems[3], "cdef");
    })
}

#[test]
fn array_collect_js() {
    test_with(|ctx| {
        let array = [1i32, 2, 3].iter().cloned().collect_js::<Array>(&ctx).unwrap();
        assert_eq!(array.len(), 3);
        assert_eq!(i32::from_js(&ctx, array.get(0).unwrap()).unwrap(), 1);
        assert_eq!(i32::from_js(&ctx, array.get(1).unwrap()).unwrap(), 2);
        assert_eq!(i32::from_js(&ctx, array.get(2).unwrap()).unwrap(), 3);
    })
}

// ─── string.rs ───

#[test]
fn string_from_javascript() {
    test_with(|ctx| {
        let s: JsString = ctx.eval(" 'foo bar baz' ").unwrap();
        assert_eq!(s.to_string().unwrap(), "foo bar baz");
    });
}

#[test]
fn string_to_javascript() {
    test_with(|ctx| {
        let string = JsString::from_str(ctx, "foo").unwrap();
        let func: Function = ctx.eval("x =>  x + 'bar'").unwrap();
        let text: StdString = (string,).apply(&func).unwrap();
        assert_eq!(text, "foobar".to_string());
    });
}

// ─── value.rs ───

#[test]
fn type_matches() {
    assert!(Type::Bool.interpretable_as(Type::Bool));

    assert!(Type::Object.interpretable_as(Type::Object));
    assert!(Type::Array.interpretable_as(Type::Object));
    assert!(Type::Function.interpretable_as(Type::Object));

    assert!(!Type::Object.interpretable_as(Type::Array));
    assert!(!Type::Object.interpretable_as(Type::Function));

    assert!(!Type::Bool.interpretable_as(Type::Int));
}

#[test]
fn big_int() {
    test_with(|ctx| {
        let val: Value = ctx.eval(r#"1n"#).unwrap();
        assert_eq!(val.type_of(), Type::BigInt);
        let val: Value = ctx.eval(r#"999999999999999999999n"#).unwrap();
        assert_eq!(val.type_of(), Type::BigInt);
        let val = Value::new_big_int(ctx, 1245).unwrap();
        assert_eq!(val.type_of(), Type::BigInt);
        let val = Value::new_big_int(ctx, 9999999999999999).unwrap();
        assert_eq!(val.type_of(), Type::BigInt);
    });
}

// ─── bigint.rs ───

#[test]
fn bigint_from_javascript() {
    test_with(|ctx| {
        let s: BigInt = ctx.eval(format!("{}n", i64::MAX)).unwrap();
        assert_eq!(s.to_i64().unwrap(), i64::MAX);
    })
}

#[test]
fn bigint_to_javascript() {
    test_with(|ctx| {
        let bigint = BigInt::from_i64(ctx, i64::MAX).unwrap();
        let func: Function = ctx
            .eval(format!(
                "x => {{
            if( x != {}n){{
                throw 'error'
            }}
        }}",
                i64::MAX
            ))
            .unwrap();
        func.call::<_, ()>((bigint,)).unwrap();
    })
}

// ─── symbol.rs ───

#[test]
fn symbol_description() {
    test_with(|ctx| {
        let s: Symbol<'_> = ctx.eval("Symbol('foo bar baz')").unwrap();
        assert_eq!(
            s.description().unwrap().into_string().unwrap().to_string().unwrap(),
            "foo bar baz"
        );

        let s: Symbol<'_> = ctx.eval("Symbol()").unwrap();
        assert!(s.description().unwrap().is_undefined());
    });
}

// ─── convert/into.rs ───

#[test]
fn char_to_js() {
    common::js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        let c = 'a';

        ctx.with(|ctx| {
            let globs = ctx.globals();
            globs.set("char", c.into_js(&ctx).unwrap()).unwrap();
            let res: char = ctx.eval("globalThis.char").unwrap();
            assert_eq!(c, res);

            let rt = ctx.eval::<char, _>("''");
            assert!(rt.is_err());
            let rt = ctx.eval::<char, _>("'a'");
            assert!(rt.is_ok());
            let rt = ctx.eval::<char, _>("'ab'");
            assert!(rt.is_err());
        });
    })
}

#[test]
fn system_time_to_js() {
    use std::time::{Duration, SystemTime};

    common::js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        let ts = SystemTime::now();
        let millis = ts.duration_since(SystemTime::UNIX_EPOCH).unwrap().as_millis();

        ctx.with(|ctx| {
            let globs = ctx.globals();
            globs.set("ts", ts.into_js(&ctx).unwrap()).unwrap();
            let res: i64 = ctx.eval("ts.getTime()").unwrap();
            assert_eq!(millis as i64, res);
        });

        let ts = SystemTime::UNIX_EPOCH - Duration::from_millis(123456);
        let millis = SystemTime::UNIX_EPOCH.duration_since(ts).unwrap().as_millis();

        ctx.with(|ctx| {
            let globs = ctx.globals();
            globs.set("ts", ts.into_js(&ctx).unwrap()).unwrap();
            let res: i64 = ctx.eval("ts.getTime()").unwrap();
            assert_eq!(-(millis as i64), res);
        });
    })
}

// ─── convert/from.rs ───

#[test]
fn js_to_system_time() {
    use std::time::{Duration, SystemTime};

    common::js_thread(|| {
        let runtime = Runtime::new().unwrap();
        let ctx = Context::full(&runtime).unwrap();

        ctx.with(|ctx| {
            let res: SystemTime = ctx.eval("new Date(123456789)").unwrap();
            assert_eq!(Duration::from_millis(123456789), res.duration_since(SystemTime::UNIX_EPOCH).unwrap());

            let res: SystemTime = ctx.eval("new Date(-123456789)").unwrap();
            assert_eq!(Duration::from_millis(123456789), SystemTime::UNIX_EPOCH.duration_since(res).unwrap());
        });
    })
}

// ─── atom/predefined.rs ───

#[test]
fn predefined_atoms() {
    test_with(|ctx| {
        static ALL_PREDEFS: &[PredefinedAtom] = &[
            PredefinedAtom::Null,
            PredefinedAtom::Length,
            PredefinedAtom::Message,
            PredefinedAtom::Stack,
            PredefinedAtom::Name,
            PredefinedAtom::ToString,
            PredefinedAtom::ValueOf,
            PredefinedAtom::Prototype,
            PredefinedAtom::Constructor,
            PredefinedAtom::Then,
            PredefinedAtom::Empty,
        ];
        for predef in ALL_PREDEFS {
            let atom = Atom::from_predefined(ctx, *predef).unwrap();
            assert_eq!(atom.to_string().unwrap(), predef.as_str());
            let atom2 = (*predef).into_atom(&ctx).unwrap();
            assert_eq!(atom2.to_string().unwrap(), predef.as_str());
        }
        let obj = Object::new(ctx).unwrap();
        obj.set(PredefinedAtom::Length, 3).unwrap();
        assert_eq!(obj.get::<_, i32>("length").unwrap(), 3);
    })
}

// ─── rbun's own ───

fn eval_error(ctx: &rbun::Ctx, source: &str) -> StdString {
    ctx.eval::<Value, _>(source).catch(ctx).unwrap_err().to_string()
}

#[test]
fn an_empty_script_is_undefined() {
    test_with(|ctx| {
        assert!(ctx.eval::<Value, _>("").unwrap().is_undefined());
        assert!(ctx.eval::<Value, _>("// nothing").unwrap().is_undefined());
        // Strict mode does not move the lines in a stack trace.
        let error = ctx.eval_with_source_url::<Value, _>("\n\nthrow new Error('here')", "lines.js").catch(&ctx).unwrap_err();
        assert!(error.to_string().contains("lines.js:3"), "{error}");
        assert!(eval_error(&ctx, "let +").contains("SyntaxError"));
    })
}

#[test]
fn integers_do_not_wrap_or_saturate() {
    test_with(|ctx| {
        // Numbers in, exactly or not at all.
        assert_eq!(ctx.eval::<u8, _>("255").unwrap(), 255);
        assert_eq!(ctx.eval::<i32, _>("-2147483648").unwrap(), i32::MIN);
        assert_eq!(ctx.eval::<i64, _>("2 ** 53").unwrap(), 1 << 53);
        for source in ["256", "-1", "1.5", "NaN", "Infinity", "'1'", "1n << 64n"] {
            assert!(ctx.eval::<u8, _>(source).is_err(), "{source}");
        }
        assert!(ctx.eval::<u64, _>("-1").is_err());
        assert!(ctx.eval::<i64, _>("1e300").is_err());
        assert!(ctx.eval::<i64, _>("2n ** 64n").is_err());
        assert_eq!(ctx.eval::<u64, _>("2n ** 64n - 1n").unwrap(), u64::MAX);
        assert_eq!(ctx.eval::<i64, _>("-(2n ** 63n)").unwrap(), i64::MIN);
        // And out.
        let globals = ctx.globals();
        globals.set("int_out", u64::MAX).unwrap();
        assert!(ctx.eval::<bool, _>("int_out === 2n ** 64n - 1n").unwrap());
        globals.set("int_out", i64::MIN).unwrap();
        assert!(ctx.eval::<bool, _>("int_out === -(2n ** 63n)").unwrap());
        globals.set("int_out", (1_i64 << 53) - 1).unwrap();
        assert!(ctx.eval::<bool, _>("int_out === Number.MAX_SAFE_INTEGER").unwrap());
        globals.set("int_out", u32::MAX).unwrap();
        assert!(ctx.eval::<bool, _>("int_out === 2 ** 32 - 1").unwrap());
        assert!(ctx.eval::<Value, _>("-0").unwrap().as_number().unwrap().is_sign_negative());
    })
}

#[test]
fn strings_keep_every_character() {
    test_with(|ctx| {
        let echo: Function = ctx.eval("(text) => text").unwrap();
        for text in ["", "ascii", "caf\u{e9} \u{ff}", "\u{100}", "日本語", "👩‍👩‍👧", "nul \0 inside", &"é".repeat(5000), &"語a".repeat(5000)] {
            assert_eq!(echo.call::<_, StdString>((text,)).unwrap(), text);
            assert_eq!(JsString::from_str(ctx, text).unwrap().to_string().unwrap(), text);
        }
        assert_eq!(ctx.eval::<i32, _>("'👩‍👩‍👧'.length").unwrap(), 8);
        // Half a character has no UTF-8.
        assert_eq!(ctx.eval::<StdString, _>("'a\\ud83d'").unwrap(), "a\u{fffd}");
        // A string that JavaScriptCore still has in pieces.
        assert_eq!(ctx.eval::<StdString, _>("let rope = ''; for (let i = 0; i < 100; i++) rope += i % 10; rope").unwrap().len(), 100);
    })
}

/// What the script throws while a value is converted is an error with that message.
#[test]
fn exceptions_during_conversions() {
    test_with(|ctx| {
        let bad = "({ toString() { throw new RangeError('no text') }, get key() { throw new RangeError('no key') } })";
        let object: Object = ctx.eval(bad).unwrap();
        let message = |error: rbun::Error| rbun::format_error(&ctx, error);
        assert!(message(Coerced::<StdString>::from_js(&ctx, object.clone().into_value()).unwrap_err()).contains("no text"));
        assert!(message(object.get::<_, Value>("key").unwrap_err()).contains("no key"));
        assert!(message(object.props::<StdString, Value>().collect::<rbun::Result<Vec<_>>>().unwrap_err()).contains("no key"));
        // Neither of these can fail, and nothing stays pending.
        let _ = object.as_value().to_string_lossy();
        let _ = format!("{object:?}");
        let symbol = Symbol::new(ctx, "description").unwrap();
        assert!(format!("{symbol:?}").contains("description"));
        assert_eq!(ctx.eval::<i32, _>("1").unwrap(), 1);
    })
}

/// Naming a type runs no script. A proxy would notice.
#[test]
fn types_are_found_without_script() {
    test_with(|ctx| {
        let proxy: Value = ctx.eval("new Proxy({}, { get() { throw new Error('touched') }, getPrototypeOf() { throw new Error('touched') } })").unwrap();
        assert_eq!(proxy.type_of(), Type::Object);
        assert!(proxy.get::<i32>().is_err());
        for (source, expected) in [
            ("undefined", Type::Undefined), ("null", Type::Null), ("true", Type::Bool), ("1", Type::Int), ("1.5", Type::Float), ("'a'", Type::String),
            ("Symbol()", Type::Symbol), ("1n", Type::BigInt), ("[]", Type::Array), ("() => 1", Type::Function), ("class A {}; A", Type::Constructor),
            ("new Error()", Type::Exception), ("Promise.resolve()", Type::Promise), ("({})", Type::Object),
        ] {
            assert_eq!(ctx.eval::<Value, _>(source).unwrap().type_of(), expected, "{source}");
        }
    })
}

#[test]
fn keys_that_are_numbers_or_symbols() {
    test_with(|ctx| {
        let object = Object::new(ctx).unwrap();
        object.set(0, "zero").unwrap();
        object.set(-1, "negative").unwrap();
        object.set(u32::MAX, "large").unwrap();
        object.set(PredefinedAtom::SymbolToStringTag, "Tagged").unwrap();
        ctx.globals().set("keys_object", object.clone()).unwrap();
        assert_eq!(ctx.eval::<StdString, _>("String(keys_object) + keys_object[0] + keys_object['-1'] + keys_object[4294967295]").unwrap(), "[object Tagged]zeronegativelarge");
        assert_eq!(object.keys::<i64>().collect::<rbun::Result<Vec<_>>>().unwrap(), [0, -1, i64::from(u32::MAX)]);
        let symbols = object.own_keys::<Atom>(rbun::object::Filter::new().symbol()).collect::<rbun::Result<Vec<_>>>().unwrap();
        assert_eq!(symbols.len(), 1);
        assert_eq!(object.get::<_, StdString>(symbols[0].clone()).unwrap(), "Tagged");
        let map: std::collections::HashMap<u8, StdString> = ctx.eval("({ 1: 'a', 2: 'b' })").unwrap();
        assert_eq!(map[&2], "b");
        assert!(ctx.eval::<std::collections::HashMap<u8, StdString>, _>("({ 256: 'a' })").is_err());
    })
}

/// A write that script would see as an error in strict mode is one here too.
#[test]
fn failed_writes_are_errors() {
    test_with(|ctx| {
        let frozen: Object = ctx.eval("Object.freeze({ a: 1 })").unwrap();
        assert!(frozen.set("a", 2).is_err());
        assert!(frozen.set("b", 2).is_err());
        assert!(frozen.remove("a").is_err());
        assert_eq!(frozen.get::<_, i32>("a").unwrap(), 1);
        frozen.remove("b").unwrap();
    })
}

#[test]
fn prototypes() {
    test_with(|ctx| {
        let base: Object = ctx.eval("({ inherited: 1 })").unwrap();
        let object = Object::new(ctx).unwrap();
        object.set_prototype(Some(&base)).unwrap();
        assert_eq!(object.get::<_, i32>("inherited").unwrap(), 1);
        assert!(object.contains_key("inherited").unwrap());
        assert!(object.prototype().unwrap().is_some());
        object.set_prototype(None).unwrap();
        assert!(object.prototype().unwrap().is_none());
        assert!(base.set_prototype(Some(&base)).is_err());
    })
}

#[test]
fn json() {
    test_with(|ctx| {
        let error = rbun::format_error(&ctx, ctx.json_parse("{ \"a\": ").unwrap_err());
        assert!(error.contains("SyntaxError") && error.contains("JSON"), "{error}");
        let value = ctx.json_parse(r#"{"a":[1,"é語",null],"__proto__":1}"#).unwrap();
        let text = |text: Option<JsString>| text.unwrap().to_string().unwrap();
        assert_eq!(text(ctx.json_stringify(value.clone()).unwrap()), r#"{"a":[1,"é語",null],"__proto__":1}"#);
        assert_eq!(text(ctx.json_stringify_replacer(value.clone(), vec!["a"]).unwrap()), r#"{"a":[1,"é語",null]}"#);
        assert_eq!(text(ctx.json_stringify_replacer_space(vec![1], Null, 2).unwrap()), "[\n  1\n]");
        assert!(ctx.json_stringify(Undefined).unwrap().is_none());
        assert!(eval_error(&ctx, "JSON.stringify(1n)").contains("TypeError"));
        assert!(ctx.json_stringify(1_u64 << 60).is_err());

        #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
        struct Data { name: StdString, list: Vec<i64>, nothing: Option<bool> }
        let data = Data { name: "日本 \"quoted\"".into(), list: vec![1, -2], nothing: None };
        let value = rbun::serde::to_value(ctx, &data).unwrap();
        assert_eq!(rbun::serde::from_value::<Data>(value).unwrap(), data);
        assert_eq!(rbun::serde::from_value::<Option<i32>>(Value::new_undefined(ctx)).unwrap(), None);
        let missing = rbun::serde::from_value::<Data>(ctx.eval("({ name: 1 })").unwrap()).unwrap_err();
        assert!(missing.to_string().contains("expected a string"), "{missing}");
    })
}

/// Values that Rust drops are released, also when the drop is not in order.
#[test]
fn handles_are_reused() {
    common::js_thread(|| {
        let rt = Runtime::new().unwrap();
        rt.with(|ctx| {
            let round = || {
                let kept: Vec<Object> = (0..1000).map(|i| ctx.eval(format!("({{ i: {i} }})")).unwrap()).collect();
                let copies: Vec<Object> = kept.iter().step_by(3).cloned().collect();
                for (i, object) in kept.into_iter().enumerate() {
                    if i % 2 == 0 {
                        drop(object);
                    }
                }
                ctx.run_gc();
                for (i, object) in copies.iter().enumerate() {
                    assert_eq!(object.get::<_, usize>("i").unwrap(), i * 3);
                }
            };
            round();
            let before = rt.handle_count();
            for _ in 0..5 {
                round();
            }
            assert_eq!(rt.handle_count(), before);
        })
    })
}
