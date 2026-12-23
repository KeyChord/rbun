//! Ported from rquickjs-core `src/value/object/property.rs`.
//!
//! Error texts come from JavaScriptCore ("Attempted to assign to readonly
//! property.") rather than QuickJS ("'key' is read-only").

mod common;

use common::test_with;
use rbun::object::{Accessor, Filter, Property};
use rbun::{CatchResultExt, Error, Exception, FromJs, Object};
use std::cell::RefCell;
use std::rc::Rc;
use std::string::String as StdString;

#[test]
fn property_with_undefined() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", ()).unwrap();

        let _: () = obj.get("key").unwrap();

        if let Err(Error::Exception) = obj.set("key", "") {
            let exception = Exception::from_js(&ctx, ctx.catch()).unwrap();
            assert!(exception.message().unwrap_or_default().contains("readonly"));
        } else {
            panic!("Should fail");
        }
    });
}

#[test]
fn property_with_value() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", "str").unwrap();

        let s: StdString = obj.get("key").unwrap();
        assert_eq!(s, "str");

        if let Err(Error::Exception) = obj.set("key", "") {
            let exception = Exception::from_js(&ctx, ctx.catch()).unwrap();
            assert!(exception.message().unwrap_or_default().contains("readonly"));
        } else {
            panic!("Should fail");
        }
    });
}

#[test]
fn property_with_data_descriptor() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str")).unwrap();

        let s: StdString = obj.get("key").unwrap();
        assert_eq!(s, "str");
    });
}

#[test]
#[should_panic(expected = "readonly")]
fn property_with_data_descriptor_readonly() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str")).unwrap();
        obj.set("key", "text").catch(&ctx).map_err(|error| panic!("{}", error)).unwrap();
    });
}

#[test]
fn property_with_data_descriptor_writable() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str").writable()).unwrap();
        obj.set("key", "text").unwrap();
    });
}

#[test]
#[should_panic(expected = "readonly")]
fn property_with_data_descriptor_not_configurable() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str")).unwrap();
        obj.prop("key", Property::from(39)).catch(&ctx).map_err(|error| panic!("{}", error)).unwrap();
    });
}

#[test]
fn property_with_data_descriptor_configurable() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str").configurable()).unwrap();
        obj.prop("key", Property::from(39)).unwrap();
    });
}

#[test]
fn property_with_data_descriptor_not_enumerable() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str")).unwrap();
        let keys: Vec<StdString> = obj.own_keys(Filter::new().string()).collect::<rbun::Result<_>>().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(&keys[0], "key");
        let keys: Vec<StdString> = obj.keys().collect::<rbun::Result<_>>().unwrap();
        assert_eq!(keys.len(), 0);
    });
}

#[test]
fn property_with_data_descriptor_enumerable() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Property::from("str").enumerable()).unwrap();
        let keys: Vec<StdString> = obj.keys().collect::<rbun::Result<_>>().unwrap();
        assert_eq!(keys.len(), 1);
        assert_eq!(&keys[0], "key");
    });
}

#[test]
fn property_with_getter_only() {
    test_with(|ctx| {
        let obj = Object::new(ctx).unwrap();
        obj.prop("key", Accessor::from(|| "str")).unwrap();

        let s: StdString = obj.get("key").unwrap();
        assert_eq!(s, "str");

        if let Err(Error::Exception) = obj.set("key", "") {
            let exception = Exception::from_js(&ctx, ctx.catch()).unwrap();
            assert!(exception.message().unwrap_or_default().contains("readonly"));
        } else {
            panic!("Should fail");
        }
    });
}

#[test]
fn property_with_getter_and_setter() {
    test_with(|ctx| {
        let val = Rc::new(RefCell::new(StdString::new()));
        let obj = Object::new(ctx).unwrap();
        obj.prop(
            "key",
            Accessor::from({
                let val = val.clone();
                move || val.borrow().clone()
            })
            .set({
                let val = val.clone();
                move |s: StdString| {
                    *val.borrow_mut() = s;
                }
            }),
        )
        .unwrap();

        let s: StdString = obj.get("key").unwrap();
        assert_eq!(s, "");

        obj.set("key", "str").unwrap();
        assert_eq!(val.borrow().clone(), "str");

        let s: StdString = obj.get("key").unwrap();
        assert_eq!(s, "str");

        obj.set("key", "").unwrap();
        let s: StdString = obj.get("key").unwrap();
        assert_eq!(s, "");
        assert_eq!(val.borrow().clone(), "");
    });
}

/// Rust reads and writes a property it has seen before without a lookup. Whatever changes
/// the property in between has to be noticed.
#[test]
fn properties_that_change_between_accesses() {
    fn run<'js>(object: &Object<'js>, script: &str) {
        let function: rbun::Function<'js> = object.ctx().eval(script).unwrap();
        function.call::<_, ()>((object.clone(),)).unwrap();
    }
    test_with(|ctx| {
        let get = |object: &Object, key: &str| object.get::<_, i32>(key);
        let make = || {
            let object: Object = ctx.eval("({ a: 1, b: 2 })").unwrap();
            for n in 0..4 {
                object.set("a", n).unwrap();
                assert_eq!(get(&object, "a").unwrap(), n);
                assert_eq!(get(&object, "b").unwrap(), 2);
            }
            object
        };

        let object = make();
        run(&object, "(o) => { delete o.a }");
        assert_eq!(object.get::<_, Option<i32>>("a").unwrap(), None);
        assert_eq!(get(&object, "b").unwrap(), 2);

        let object = make();
        run(&object, "(o) => { Object.defineProperty(o, 'a', { get: () => 7, set(value) { o.b = value } }) }");
        assert_eq!(get(&object, "a").unwrap(), 7);
        object.set("a", 9).unwrap();
        assert_eq!(get(&object, "b").unwrap(), 9);

        let object = make();
        run(&object, "Object.freeze");
        assert!(object.set("a", 5).is_err());
        assert_eq!(get(&object, "a").unwrap(), 3);

        let object = make();
        run(&object, "(o) => Object.defineProperty(o, 'a', { writable: false })");
        assert!(object.set("a", 5).is_err());
        assert_eq!(get(&object, "a").unwrap(), 3);

        // Another prototype changes only what the object has not got itself.
        let object = make();
        run(&object, "(o) => { Object.setPrototypeOf(o, { a: 100, c: 100 }) }");
        assert_eq!((get(&object, "a").unwrap(), get(&object, "c").unwrap()), (3, 100));

        // So many properties that the object becomes a dictionary, which keeps its
        // structure while its properties move.
        let object = make();
        run(&object, "(o) => { for (let n = 0; n < 2000; n++) o['p' + n] = n; for (let n = 0; n < 2000; n += 2) delete o['p' + n] }");
        for n in 0..4 {
            object.set("a", n).unwrap();
            assert_eq!((get(&object, "a").unwrap(), get(&object, "p1").unwrap()), (n, 1));
            run(&object, "(o) => { delete o.p1; o.p2 = 5; o.p1 = 1 }");
        }

        // A proxy has no properties of its own to remember.
        let proxy: Object = ctx.eval("({ n: 0, p: 0 }, new Proxy({}, { get: (_, key) => key === 'n' ? (globalThis.proxy_n = (globalThis.proxy_n ?? 0) + 1) : 0 }))").unwrap();
        assert_eq!([get(&proxy, "n").unwrap(), get(&proxy, "n").unwrap(), get(&proxy, "n").unwrap()], [1, 2, 3]);
    });
}

/// Compiled code takes a property that never changed for a constant.
#[test]
fn compiled_code_sees_what_rust_writes() {
    test_with(|ctx| {
        let object: Object = ctx.eval("globalThis.constant = { value: 1, other: 0 }").unwrap();
        let read: rbun::Function = ctx.eval("(() => { const held = constant; return () => { let sum = 0; for (let n = 0; n < 1000; n++) sum += held.value; return sum } })()").unwrap();
        assert_eq!(object.get::<_, i32>("value").unwrap(), 1);
        for _ in 0..2_000 {
            assert_eq!(read.call::<_, i32>(()).unwrap(), 1000);
        }
        for value in 2..6 {
            object.set("value", value).unwrap();
            assert_eq!(read.call::<_, i32>(()).unwrap(), 1000 * value);
        }
    });
}

/// Some objects do more than store a value: a function forgets the shape of its instances.
#[test]
fn writes_that_do_more_than_store() {
    test_with(|ctx| {
        let class: Object = ctx.eval("globalThis.Shape = function () {}; new Shape(); new Shape(); Shape").unwrap();
        for n in 1..4 {
            let _: Object = class.get("prototype").unwrap();
            let _: Object = class.get("prototype").unwrap();
            let prototype = Object::new(ctx).unwrap();
            prototype.set("n", n).unwrap();
            class.set("prototype", prototype).unwrap();
            assert_eq!(ctx.eval::<i32, _>("new Shape().n").unwrap(), n);
        }

        let array: Object = ctx.eval("[1, 2, 3]").unwrap();
        for length in [3, 2, 1] {
            array.set("length", length).unwrap();
            assert_eq!(array.get::<_, i32>("length").unwrap(), length);
            assert_eq!(array.get::<_, Option<i32>>(length as u32).unwrap(), None);
        }
    });
}

/// A collection frees shapes and keys, and others get their addresses.
#[test]
fn properties_after_a_collection() {
    test_with(|ctx| {
        for round in 0..20 {
            for n in 0..50 {
                let (first, second) = (format!("r{round}n{n}"), format!("s{round}n{n}"));
                let object = Object::new(ctx).unwrap();
                object.set(first.as_str(), n).unwrap();
                object.set(second.as_str(), n + 1).unwrap();
                for _ in 0..3 {
                    assert_eq!(object.get::<_, i32>(first.as_str()).unwrap(), n);
                    assert_eq!(object.get::<_, i32>(second.as_str()).unwrap(), n + 1);
                }
            }
            ctx.run_gc();
        }
    });
}
