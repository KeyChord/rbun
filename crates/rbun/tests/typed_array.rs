//! Ported from rquickjs-core `src/value/typed_array.rs` and
//! `src/value/array_buffer.rs`.

mod common;

use common::test_with;
use rbun::{ArrayBuffer, Object, TypedArray, Value};

#[test]
fn typed_from_javascript_i8() {
    test_with(|ctx| {
        let val: TypedArray<i8> = ctx.eval("new Int8Array([0, -5, 1, 11])").unwrap();
        assert_eq!(val.len(), 4);
        assert_eq!(val.to_vec().unwrap(), [0, -5, 1, 11]);
    });
}

#[test]
fn typed_into_javascript_i8() {
    test_with(|ctx| {
        let val = TypedArray::<i8>::new(ctx, [-1i8, 0, 22, 5]).unwrap();
        ctx.globals().set("v_i8", val).unwrap();
        let res: i8 = ctx
            .eval(
                r#"
                    v_i8.length != 4 ? 1 :
                    v_i8[0] != -1 ? 2 :
                    v_i8[1] != 0 ? 3 :
                    v_i8[2] != 22 ? 4 :
                    v_i8[3] != 5 ? 5 :
                    0
                "#,
            )
            .unwrap();
        assert_eq!(res, 0);
    })
}

#[test]
fn typed_from_javascript_f32() {
    test_with(|ctx| {
        let val: TypedArray<f32> = ctx.eval("new Float32Array([0.5, -5.25, 123.125])").unwrap();
        assert_eq!(val.len(), 3);
        assert_eq!(val.to_vec().unwrap(), [0.5, -5.25, 123.125]);
    });
}

#[test]
fn typed_into_javascript_f32() {
    test_with(|ctx| {
        let val = TypedArray::<f32>::new(ctx, [-1.5, 0.0, 2.25]).unwrap();
        ctx.globals().set("v_f32", val).unwrap();
        let res: i8 = ctx
            .eval(
                r#"
                    v_f32.length != 3 ? 1 :
                    v_f32[0] != -1.5 ? 2 :
                    v_f32[1] != 0 ? 3 :
                    v_f32[2] != 2.25 ? 4 :
                    0
                "#,
            )
            .unwrap();
        assert_eq!(res, 0);
    })
}

#[test]
fn typed_as_bytes() {
    test_with(|ctx| {
        let val: TypedArray<u32> = ctx.eval("new Uint32Array([0xCAFEDEAD,0xFEEDBEAD])").unwrap();
        let mut res = [0; 8];
        res[..4].copy_from_slice(&0xCAFEDEADu32.to_ne_bytes());
        res[4..].copy_from_slice(&0xFEEDBEADu32.to_ne_bytes());
        // SAFETY: no script runs while the slice exists, and the buffer is not shared.
        assert_eq!(unsafe { val.as_bytes() }.unwrap(), &res)
    });
}

#[test]
fn is_typed_array() {
    test_with(|ctx| {
        let val: Value = ctx.eval("new Uint32Array([0xCAFEDEAD, 0xFEEDBEAD])").unwrap();
        let obj = val.into_object().unwrap();
        assert!(obj.is_typed_array::<u32>());
        assert!(!obj.is_typed_array::<i32>());

        let obj = Object::new(ctx).unwrap();
        assert!(!obj.is_typed_array::<u8>());
    });
}

// ─── array_buffer.rs ───

#[test]
fn buffer_from_javascript_i8() {
    test_with(|ctx| {
        let val: ArrayBuffer = ctx.eval("new Int8Array([0, -5, 1, 11]).buffer").unwrap();
        assert_eq!(val.len(), 4);
        assert_eq!(val.to_vec::<i8>().unwrap(), [0, -5, 1, 11]);
    });
}

#[test]
fn buffer_into_javascript_i8() {
    test_with(|ctx| {
        let val = ArrayBuffer::new(ctx, [-1i8, 0, 22, 5]).unwrap();
        ctx.globals().set("a_i8", val).unwrap();
        let res: i8 = ctx
            .eval(
                r#"
                    let va = new Int8Array(a_i8);
                    va.length != 4 ? 1 :
                    va[0] != -1 ? 2 :
                    va[1] != 0 ? 3 :
                    va[2] != 22 ? 4 :
                    va[3] != 5 ? 5 :
                    0
                "#,
            )
            .unwrap();
        assert_eq!(res, 0);
    })
}

#[test]
fn buffer_from_javascript_f32() {
    test_with(|ctx| {
        let val: ArrayBuffer = ctx.eval("new Float32Array([0.5, -5.25, 123.125]).buffer").unwrap();
        assert_eq!(val.len(), 12);
        assert_eq!(val.to_vec::<f32>().unwrap(), [0.5, -5.25, 123.125]);
    });
}

#[test]
fn buffer_into_javascript_f32() {
    test_with(|ctx| {
        let val = ArrayBuffer::new(ctx, [-1.5f32, 0.0, 2.25]).unwrap();
        ctx.globals().set("a_f32", val).unwrap();
        let res: i8 = ctx
            .eval(
                r#"
                    let vb = new Float32Array(a_f32);
                    a_f32.byteLength != 12 ? 1 :
                    vb.length != 3 ? 2 :
                    vb[0] != -1.5 ? 3 :
                    vb[1] != 0 ? 4 :
                    vb[2] != 2.25 ? 5 :
                    0
                "#,
            )
            .unwrap();
        assert_eq!(res, 0);
    })
}

#[test]
fn buffer_as_bytes() {
    test_with(|ctx| {
        let val: ArrayBuffer = ctx.eval("new Uint32Array([0xCAFEDEAD,0xFEEDBEAD]).buffer").unwrap();
        let mut res = [0; 8];
        res[..4].copy_from_slice(&0xCAFEDEADu32.to_ne_bytes());
        res[4..].copy_from_slice(&0xFEEDBEADu32.to_ne_bytes());
        // SAFETY: no script runs while the slice exists, and the buffer is not shared.
        assert_eq!(unsafe { val.as_bytes() }.unwrap(), &res)
    });
}

// ─── rbun's own ───

#[test]
fn empty_and_detached_buffers() {
    test_with(|ctx| {
        for buffer in [ArrayBuffer::new(ctx, Vec::<u8>::new()).unwrap(), ArrayBuffer::new_copy(ctx, [0_u8; 0]).unwrap(), ctx.eval("new ArrayBuffer(0)").unwrap()] {
            assert_eq!(buffer.len(), 0);
            // SAFETY: as above.
            assert_eq!(unsafe { buffer.as_bytes() }, Some(&[][..]));
            assert!(buffer.to_vec::<u32>().unwrap().is_empty());
        }
        let empty = TypedArray::<f64>::new(ctx, Vec::new()).unwrap();
        // SAFETY: as above.
        assert!(unsafe { empty.as_slice() }.unwrap().is_empty());
        let detached: ArrayBuffer = ctx.eval("const moved = new ArrayBuffer(8); structuredClone(moved, { transfer: [moved] }); moved").unwrap();
        assert_eq!(detached.len(), 0);
        // SAFETY: as above.
        assert!(unsafe { detached.as_bytes() }.is_none());
        // SAFETY: as above.
        assert!(unsafe { detached.as_slice::<u32>() }.is_err());
        assert!(detached.to_vec::<u32>().is_err());
    })
}

#[test]
fn views_into_a_buffer() {
    test_with(|ctx| {
        let view: TypedArray<u16> = ctx.eval("new Uint16Array(new Uint16Array([1, 2, 3, 4]).buffer, 2, 2)").unwrap();
        assert_eq!(view.to_vec().unwrap(), [2, 3]);
        // SAFETY: as above.
        assert_eq!(unsafe { view.as_slice() }.unwrap(), [2, 3]);
        assert_eq!(view.arraybuffer().unwrap().len(), 8);
        // Not a whole number of items.
        let odd: ArrayBuffer = ctx.eval("new ArrayBuffer(3)").unwrap();
        // SAFETY: as above.
        assert!(unsafe { odd.as_slice::<u16>() }.is_err());
        assert!(odd.to_vec::<u16>().is_err());
        assert!(TypedArray::<u16>::from_arraybuffer(odd).is_err());
        // Bun's `Buffer` is a `Uint8Array`.
        assert_eq!(ctx.eval::<TypedArray<u8>, _>("Buffer.from('hi')").unwrap().to_vec().unwrap(), b"hi");
        assert!(ctx.eval::<TypedArray<u8>, _>("new Int8Array(1)").is_err());
    })
}

/// The memory of a `Vec` becomes the buffer's.
#[test]
fn a_vec_is_not_copied() {
    test_with(|ctx| {
        let items = vec![7_u32; 1024];
        let address = items.as_ptr();
        let array = TypedArray::new(ctx, items).unwrap();
        // SAFETY: as above.
        assert_eq!(unsafe { array.as_slice() }.unwrap().as_ptr(), address);
        ctx.globals().set("shared_items", array.clone()).unwrap();
        ctx.eval::<(), _>("shared_items[1] = 8").unwrap();
        assert_eq!(array.to_vec().unwrap()[..3], [7, 8, 7]);
    })
}

/// Memory that script can move, or that other threads can write to.
#[test]
fn resizable_and_shared_buffers() {
    test_with(|ctx| {
        let resizable: ArrayBuffer = ctx.eval("globalThis.resizable = new ArrayBuffer(2, { maxByteLength: 1 << 20 }); resizable").unwrap();
        let tracking: TypedArray<u8> = ctx.eval("new Uint8Array(resizable)").unwrap();
        assert_eq!(resizable.to_vec::<u8>().unwrap(), [0, 0]);
        ctx.eval::<(), _>("resizable.resize(1 << 20); new Uint8Array(resizable).fill(3)").unwrap();
        assert_eq!(resizable.to_vec::<u8>().unwrap(), vec![3; 1 << 20]);
        ctx.eval::<(), _>("resizable.resize(1)").unwrap();
        assert_eq!((resizable.to_vec::<u8>().unwrap(), tracking.to_vec().unwrap()), (vec![3], vec![3]));

        let shared: ArrayBuffer = ctx.eval("globalThis.shared_memory = new SharedArrayBuffer(8); new Int32Array(shared_memory).set([1, -2]); shared_memory").unwrap();
        assert_eq!(shared.to_vec::<i32>().unwrap(), [1, -2]);
        assert_eq!(shared.to_vec::<u8>().unwrap().len(), 8);

        // A transfer detaches the buffer, whoever has read it before.
        let moved: TypedArray<u8> = ctx.eval("globalThis.moved_view = new Uint8Array([1, 2]); moved_view").unwrap();
        assert_eq!(moved.to_vec().unwrap(), [1, 2]);
        ctx.eval::<(), _>("structuredClone(moved_view, { transfer: [moved_view.buffer] })").unwrap();
        assert!(moved.to_vec().is_err());
    })
}

/// More than JavaScriptCore can hold is an error, and does not stop the process.
/// The zeroed memory is never touched.
#[test]
fn an_array_buffer_longer_than_4_gib_is_refused() {
    test_with(|ctx| {
        let error = ArrayBuffer::new(ctx, vec![0u8; (1 << 32) + 1]).expect_err("too long");
        assert!(error.is_exception());
        assert!(ctx.catch().into_exception().is_some());
    });
}
