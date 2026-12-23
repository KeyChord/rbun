//! Ported from rquickjs-core `src/class.rs`, plus `#[rbun::class]` /
//! `#[rbun::methods]` coverage.

mod common;

use common::{js_thread, test_with};
use rbun::class::{JsClass, Readable, Trace, Tracer, Writable};
use rbun::function::This;
use rbun::value::Constructor;
use rbun::{CatchResultExt, Class, Context, FromJs, Function, IntoJs, JsLifetime, Object, Promise, Runtime, TypedArray};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;

/// An instance that refers to itself through Rust is collected, because `Trace`
/// tells the collector who holds the reference.
#[test]
fn trace() {
    pub struct Container<'js> {
        inner: Vec<Class<'js, Container<'js>>>,
        test: Arc<AtomicBool>,
    }

    impl<'js> Drop for Container<'js> {
        fn drop(&mut self) {
            self.test.store(true, Ordering::SeqCst);
        }
    }

    unsafe impl<'js> Trace<'js> for Container<'js> {
        fn trace<'a>(&self, tracer: Tracer<'a, 'js>) {
            self.inner.iter().for_each(|x| x.trace(tracer))
        }
    }

    unsafe impl<'js> JsLifetime<'js> for Container<'js> {
        type Changed<'to> = Container<'to>;
    }

    impl<'js> JsClass<'js> for Container<'js> {
        const NAME: &'static str = "Container";
        type Mutable = Writable;

        fn prototype(ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<rbun::Object<'js>>> {
            Ok(Some(Object::new(*ctx)?))
        }

        fn constructor(_ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<Constructor<'js>>> {
            Ok(None)
        }
    }

    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();

        let drop_test = Arc::new(AtomicBool::new(false));

        ctx.with(|ctx| {
            let cls = Class::instance(ctx, Container { inner: Vec::new(), test: drop_test.clone() }).unwrap();
            assert!(cls.instance_of::<Container>());
            let cls_clone = cls.clone();
            cls.borrow_mut().inner.push(cls_clone);
        });
        rt.run_gc();
        assert!(drop_test.load(Ordering::SeqCst));
    })
}

/// Instances without cycles are finalized by JSC's GC.
#[test]
fn finalize() {
    pub struct Droppable(Arc<AtomicBool>);

    impl Drop for Droppable {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    unsafe impl<'js> Trace<'js> for Droppable {
        fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
    }
    unsafe impl<'js> JsLifetime<'js> for Droppable {
        type Changed<'to> = Droppable;
    }
    impl<'js> JsClass<'js> for Droppable {
        const NAME: &'static str = "Droppable";
        type Mutable = Readable;
    }

    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let ctx = Context::full(&rt).unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        ctx.with(|ctx| {
            let cls = Class::instance(ctx, Droppable(dropped.clone())).unwrap();
            assert!(cls.instance_of::<Droppable>());
            drop(cls);
        });
        for _ in 0..10 {
            rt.run_gc();
            if dropped.load(Ordering::SeqCst) {
                break;
            }
        }
        assert!(dropped.load(Ordering::SeqCst));
    })
}

#[derive(Clone, Copy)]
pub struct Vec3 {
    x: f32,
    y: f32,
    z: f32,
}

impl Vec3 {
    pub fn new(x: f32, y: f32, z: f32) -> Self {
        Vec3 { x, y, z }
    }

    pub fn add(self, v: Vec3) -> Self {
        Vec3 { x: self.x + v.x, y: self.y + v.y, z: self.z + v.z }
    }
}

unsafe impl<'js> Trace<'js> for Vec3 {
    fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
}

impl<'js> FromJs<'js> for Vec3 {
    fn from_js(ctx: &rbun::Ctx<'js>, value: rbun::Value<'js>) -> rbun::Result<Self> {
        Ok(*Class::<Vec3>::from_js(ctx, value)?.try_borrow()?)
    }
}

impl<'js> IntoJs<'js> for Vec3 {
    fn into_js(self, ctx: &rbun::Ctx<'js>) -> rbun::Result<rbun::Value<'js>> {
        Class::instance(*ctx, self).into_js(ctx)
    }
}

unsafe impl<'js> JsLifetime<'js> for Vec3 {
    type Changed<'to> = Vec3;
}

impl<'js> JsClass<'js> for Vec3 {
    const NAME: &'static str = "Vec3";
    type Mutable = Writable;

    fn prototype(ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<rbun::Object<'js>>> {
        let proto = Object::new(*ctx)?;
        let func = Function::new(*ctx, |this: This<Vec3>, other: Vec3| this.add(other))?.with_name("add")?;
        proto.set("add", func)?;
        Ok(Some(proto))
    }

    fn constructor(ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<Constructor<'js>>> {
        let constr = Constructor::new_class::<Vec3, _, _>(*ctx, |x: f32, y: f32, z: f32| Vec3::new(x, y, z))?;
        Ok(Some(constr))
    }
}

#[test]
fn constructor() {
    test_with(|ctx| {
        Class::<Vec3>::define(&ctx.globals()).unwrap();

        let v = ctx
            .eval::<Vec3, _>(
                r"
            let a = new Vec3(1,2,3);
            let b = new Vec3(4,2,8);
            a.add(b)
        ",
            )
            .catch(&ctx)
            .unwrap();

        approx::assert_abs_diff_eq!(v.x, 5.0);
        approx::assert_abs_diff_eq!(v.y, 4.0);
        approx::assert_abs_diff_eq!(v.z, 11.0);

        let name: String = ctx.eval("new Vec3(1,2,3).constructor.name").unwrap();
        assert_eq!(name, Vec3::NAME);
    })
}

#[test]
fn extend_class() {
    test_with(|ctx| {
        Class::<Vec3>::define(&ctx.globals()).unwrap();

        let v = ctx
            .eval::<Vec3, _>(
                r"
                class Vec4 extends Vec3 {
                    w = 0;
                    constructor(x,y,z,w){
                        super(x,y,z);
                        this.w
                    }
                }

                new Vec4(1,2,3,4);
            ",
            )
            .catch(&ctx)
            .unwrap();

        approx::assert_abs_diff_eq!(v.x, 1.0);
        approx::assert_abs_diff_eq!(v.y, 2.0);
        approx::assert_abs_diff_eq!(v.z, 3.0);
    })
}

#[test]
fn get_prototype() {
    pub struct X;

    unsafe impl<'js> Trace<'js> for X {
        fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
    }

    unsafe impl<'js> JsLifetime<'js> for X {
        type Changed<'to> = X;
    }

    impl<'js> JsClass<'js> for X {
        const NAME: &'static str = "X";
        type Mutable = Readable;

        fn prototype(ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<Object<'js>>> {
            let object = Object::new(*ctx)?;
            object.set("foo", "bar")?;
            Ok(Some(object))
        }

        fn constructor(_ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<Constructor<'js>>> {
            Ok(None)
        }
    }

    test_with(|ctx| {
        let proto = Class::<X>::prototype(&ctx).unwrap().unwrap();
        assert_eq!(proto.get::<_, String>("foo").unwrap(), "bar")
    })
}

#[test]
fn generic_types() {
    pub struct DebugPrinter<D: std::fmt::Debug> {
        d: D,
    }

    unsafe impl<'js, D: std::fmt::Debug> Trace<'js> for DebugPrinter<D> {
        fn trace<'a>(&self, _tracer: Tracer<'a, 'js>) {}
    }

    unsafe impl<'js, D: std::fmt::Debug + 'static> JsLifetime<'js> for DebugPrinter<D> {
        type Changed<'to> = DebugPrinter<D>;
    }

    impl<'js, D: std::fmt::Debug + 'static> JsClass<'js> for DebugPrinter<D> {
        const NAME: &'static str = "DebugPrinter";
        type Mutable = Readable;

        fn prototype(ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<Object<'js>>> {
            let object = Object::new(*ctx)?;
            object.set(
                "to_debug_string",
                Function::new(*ctx, |this: This<Class<DebugPrinter<D>>>| -> rbun::Result<String> {
                    Ok(format!("{:?}", this.0.borrow().d))
                }),
            )?;
            Ok(Some(object))
        }

        fn constructor(_ctx: &rbun::Ctx<'js>) -> rbun::Result<Option<Constructor<'js>>> {
            Ok(None)
        }
    }

    test_with(|ctx| {
        let a = Class::instance(ctx, DebugPrinter { d: 42usize });
        let b = Class::instance(ctx, DebugPrinter { d: "foo".to_string() });

        // Tests share one global scope (`let a` from `constructor` would
        // shadow a global property named `a`), so use distinct names.
        ctx.globals().set("dp_a", a).unwrap();
        ctx.globals().set("dp_b", b).unwrap();

        assert_eq!(ctx.eval::<String, _>(r#" dp_a.to_debug_string() "#).catch(&ctx).unwrap(), "42");
        assert_eq!(ctx.eval::<String, _>(r#" dp_b.to_debug_string() "#).catch(&ctx).unwrap(), "\"foo\"");

        if ctx.globals().get::<_, Class<DebugPrinter<String>>>("dp_a").is_ok() {
            panic!("Conversion should fail")
        }
        if ctx.globals().get::<_, Class<DebugPrinter<usize>>>("dp_b").is_ok() {
            panic!("Conversion should fail")
        }

        ctx.globals().get::<_, Class<DebugPrinter<usize>>>("dp_a").unwrap();
        ctx.globals().get::<_, Class<DebugPrinter<String>>>("dp_b").unwrap();
    })
}

// ─── #[rbun::class] / #[rbun::methods] ───

#[rbun::class]
#[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
struct Counter {
    n: i64,
}

#[rbun::methods(rename_all = "camelCase")]
impl Counter {
    #[qjs(constructor)]
    fn new<'js>(_ctx: rbun::Ctx<'js>, args: rbun::Rest<rbun::Value<'js>>) -> rbun::Result<Self> {
        Ok(Counter { n: args.0.first().and_then(|a| a.as_number()).unwrap_or(0.0) as i64 })
    }

    fn inc<'js>(&mut self, _ctx: rbun::Ctx<'js>) -> rbun::Result<i64> {
        self.n += 1;
        Ok(self.n)
    }

    fn add_many(&mut self, values: Vec<i64>) -> i64 {
        self.n += values.iter().sum::<i64>();
        self.n
    }

    #[qjs(get)]
    fn value(&self) -> i64 {
        self.n
    }

    #[qjs(static)]
    fn zero() -> i64 {
        0
    }
}

#[test]
fn macro_class() {
    test_with(|ctx| {
        Class::<Counter>::define(&ctx.globals()).unwrap();
        let v: String = ctx
            .eval("const c = new Counter(40); c.inc(); [c.addMany([1, 1]), c.value, c instanceof Counter, typeof Counter, Counter.zero(), c.constructor.name].join(' ')")
            .catch(&ctx)
            .unwrap();
        assert_eq!(v, "43 43 true function 0 Counter");

        let instance = Class::instance(ctx, Counter { n: 7 }).unwrap();
        assert_eq!(instance.borrow().n, 7);
        instance.borrow_mut().n = 8;
        ctx.globals().set("c2", instance).unwrap();
        let v: i64 = ctx.eval("c2.inc()").catch(&ctx).unwrap();
        assert_eq!(v, 9);
        let c2: Class<Counter> = ctx.globals().get("c2").unwrap();
        assert_eq!(c2.borrow().n, 9);
    })
}

// ─── Behaviour of a class in script ───

#[rbun::class(rename = "Account")]
#[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
struct AccountClass<'js> {
    balance: i64,
    on_change: Option<Function<'js>>,
    #[qjs(skip_trace)]
    dropped: Option<Arc<AtomicBool>>,
}

impl Drop for AccountClass<'_> {
    fn drop(&mut self) {
        if let Some(dropped) = &self.dropped {
            dropped.store(true, Ordering::SeqCst);
        }
    }
}

#[rbun::methods(rename_all = "camelCase")]
impl<'js> AccountClass<'js> {
    #[qjs(constructor)]
    fn new(balance: rbun::Opt<i64>) -> Self {
        AccountClass { balance: balance.unwrap_or(0), on_change: None, dropped: None }
    }

    #[qjs(get, enumerable)]
    fn balance(&self) -> i64 {
        self.balance
    }
    #[qjs(set, rename = "balance")]
    fn set_balance(&mut self, balance: i64) {
        self.balance = balance;
    }

    fn on_change(&mut self, callback: Function<'js>) {
        self.on_change = Some(callback);
    }
    /// Calls script while it borrows the instance.
    fn notify(&self, ctx: rbun::Ctx<'js>) -> rbun::Result<rbun::Value<'js>> {
        match &self.on_change {
            Some(callback) => callback.call((self.balance,)),
            None => Ok(rbun::Value::new_null(ctx)),
        }
    }

    #[qjs(rename = rbun::PredefinedAtom::SymbolToPrimitive)]
    fn to_primitive(&self) -> i64 {
        self.balance
    }

    #[qjs(static)]
    async fn load(balance: i64) -> Self {
        tokio::task::yield_now().await;
        AccountClass { balance, on_change: None, dropped: None }
    }

    #[qjs(skip)]
    #[allow(dead_code)]
    fn not_for_script(&self) -> Arc<AtomicBool> {
        unreachable!()
    }
}

impl<'js> IntoJs<'js> for AccountClass<'js> {
    fn into_js(self, ctx: &rbun::Ctx<'js>) -> rbun::Result<rbun::Value<'js>> {
        Class::instance(*ctx, self).into_js(ctx)
    }
}

/// Runs `source` in a scope of its own, where it can use `Account`.
fn with_account(source: &'static str) -> String {
    test_with(move |ctx| {
        Class::<AccountClass>::define(&ctx.globals()).unwrap();
        let result = ctx.eval::<rbun::Value, _>(format!("(() => {{ {source} }})()"));
        match result.catch(&ctx) {
            Ok(value) => value.to_string_lossy(),
            Err(error) => error.to_string(),
        }
    })
}

#[test]
fn accessors() {
    assert_eq!(with_account("const a = new Account(3); a.balance += 4; return a.balance"), "7");
    assert_eq!(with_account("const keys = []; for (const key in new Account()) keys.push(key); return keys.join()"), "balance");
    assert_eq!(with_account("return +new Account(12)"), "12");
}

#[test]
fn methods_look_like_those_of_a_script_class() {
    let same = with_account(
        "class Script { notify() {} static load(balance) {} }
         const look = (object, key) => { const { value, ...rest } = Object.getOwnPropertyDescriptor(object, key); return JSON.stringify([rest, value.name, value.length]) };
         return [look(Script, 'load') === look(Account, 'load'), look(Script.prototype, 'notify') === look(Account.prototype, 'notify'),
                 Account.name, Account.prototype.constructor === Account, 'notForScript' in Account.prototype].join()",
    );
    assert_eq!(same, "true,true,Account,true,false");
}

#[test]
fn misuse_throws_type_errors() {
    assert!(with_account("return Account(1)").contains("TypeError: Class constructor Account cannot be invoked without 'new'"));
    assert!(with_account("return Account.prototype.notify.call({})").contains("TypeError: Expected `this` to be an instance of Account"));
    assert!(with_account("return new (new Account().notify)()").contains("TypeError"));
    assert!(with_account("return new Account('text')").contains("TypeError"));
}

/// Script can call into the instance again. Only a conflict with a mutable borrow fails.
#[test]
fn reentrancy() {
    assert_eq!(with_account("const a = new Account(5); a.onChange((n) => a.balance + n); return a.notify()"), "10");
    let conflict = with_account("const a = new Account(5); a.onChange(() => { a.balance = 1 }); return a.notify()");
    assert!(conflict.contains("already borrowed"), "{conflict}");
}

#[test]
fn async_static() {
    test_with(|ctx| {
        Class::<AccountClass>::define(&ctx.globals()).unwrap();
        let promise: rbun::Promise = ctx.eval("Account.load(8)").unwrap();
        let account: Class<AccountClass> = promise.finish().unwrap();
        assert_eq!(account.borrow().balance, 8);
    })
}

/// The instance holds a function that holds the instance: Rust to script to Rust.
#[test]
fn a_cycle_through_script_is_collected() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        rt.with(|ctx| {
            let make: Function = ctx.eval("(account) => { account.onChange(() => account.balance); return account.notify() }").unwrap();
            for round in 0..20 {
                let account = AccountClass { balance: round, on_change: None, dropped: (round == 0).then(|| dropped.clone()) };
                let account = Class::instance(ctx, account).unwrap();
                assert_eq!(make.call::<_, i64>((account,)).unwrap(), round);
            }
            for _ in 0..10 {
                ctx.run_gc();
            }
        });
        assert!(dropped.load(Ordering::SeqCst));
    })
}

/// What an instance holds stays alive as long as the instance does.
#[test]
fn a_traced_value_survives_collections() {
    test_with(|ctx| {
        Class::<AccountClass>::define(&ctx.globals()).unwrap();
        ctx.eval::<(), _>("globalThis.survivor = new Account(1); survivor.onChange((() => { const big = { n: 41 }; return (n) => big.n + n })())").unwrap();
        for _ in 0..5 {
            ctx.run_gc();
            ctx.eval::<(), _>("for (let i = 0; i < 1e5; i++) ({ i })").unwrap();
        }
        assert_eq!(ctx.eval::<i32, _>("survivor.notify()").unwrap(), 42);
    })
}

#[rbun::class(frozen)]
#[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
struct Buried<'js> {
    promise: Promise<'js>,
    array: TypedArray<'js, u8>,
    #[qjs(skip_trace)]
    dropped: Arc<AtomicBool>,
}

#[rbun::methods]
impl<'js> Buried<'js> {}

/// The values of a dead instance may be gone too. A destructor finds others in their
/// place, of no particular class.
impl Drop for Buried<'_> {
    fn drop(&mut self) {
        assert!(self.promise.result::<rbun::Value>().is_none());
        let mut future = std::pin::pin!(self.promise.clone().into_future::<()>());
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(future.as_mut().poll(&mut cx).is_pending());
        assert!(self.array.is_empty());
        assert!(self.array.to_vec().is_ok_and(|items| items.is_empty()) || self.array.to_vec().is_err());
        assert!(self.array.arraybuffer().is_err());
        self.dropped.store(true, Ordering::SeqCst);
    }
}

#[test]
fn a_destructor_that_uses_dead_values() {
    js_thread(|| {
        let rt = Runtime::new().unwrap();
        let dropped = Arc::new(AtomicBool::new(false));
        rt.with(|ctx| {
            for _ in 0..50 {
                let promise = ctx.eval("Promise.resolve(1)").unwrap();
                let array = TypedArray::new(ctx, vec![1, 2, 3]).unwrap();
                Class::instance(ctx, Buried { promise, array, dropped: dropped.clone() }).unwrap();
            }
            for _ in 0..10 {
                ctx.run_gc();
            }
        });
        assert!(dropped.load(Ordering::SeqCst));
    })
}

#[rbun::class]
#[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
struct Large {
    #[allow(dead_code)]
    data: Vec<u8>,
}

static LARGE: AtomicUsize = AtomicUsize::new(0);
static MOST_LARGE: AtomicUsize = AtomicUsize::new(0);

#[rbun::methods]
impl Large {
    #[qjs(constructor)]
    fn new(ctx: rbun::Ctx<'_>) -> Self {
        let data = vec![1; 1 << 16];
        ctx.report_memory(data.len());
        MOST_LARGE.fetch_max(LARGE.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
        Large { data }
    }
}

impl Drop for Large {
    fn drop(&mut self) {
        LARGE.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Script that makes 512 MB of garbage in one go does not need 512 MB.
#[test]
fn reported_memory_is_collected_in_time() {
    test_with(|ctx| {
        Class::<Large>::define(&ctx.globals()).unwrap();
        ctx.eval::<(), _>("for (let i = 0; i < 8192; i++) new Large()").unwrap();
        let most = MOST_LARGE.load(Ordering::SeqCst);
        assert!(most < 4096, "{most} of 8192 were alive at once");
    })
}

/// One destructor that panics does not keep the others from running.
#[test]
fn a_destructor_that_panics() {
    use std::cell::Cell;
    use std::rc::Rc;

    struct Bomb {
        armed: bool,
        dropped: Rc<Cell<usize>>,
        disarmed: Rc<Cell<bool>>,
    }
    impl Drop for Bomb {
        fn drop(&mut self) {
            self.dropped.set(self.dropped.get() + 1);
            assert!(!self.armed || self.disarmed.get(), "from a destructor");
        }
    }
    test_with(|ctx| {
        const COUNT: usize = 1000;
        let (dropped, disarmed) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(false)));
        for index in 0..COUNT {
            let bomb = Bomb { armed: index % 100 == 50, dropped: dropped.clone(), disarmed: disarmed.clone() };
            let holds_bomb = move || {
                let bomb = &bomb;
                bomb.armed
            };
            Function::new(ctx, holds_bomb).unwrap();
        }
        let mut panics = 0;
        for _ in 0..30 {
            panics += usize::from(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ctx.run_gc())).is_err());
        }
        disarmed.set(true);
        // The collector may take a few for alive, which are on the stack somewhere.
        assert!(panics >= 5, "{panics} panics");
        assert!(dropped.get() > COUNT - 50, "{} of {COUNT} were dropped", dropped.get());
    })
}

#[derive(rbun::derive::Trace)]
#[allow(dead_code)]
enum Listener<'js, T> {
    None,
    Function(Function<'js>),
    Named { name: String, extra: T },
}

#[rbun::class(frozen)]
#[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
struct Statics<const N: usize>;

#[rbun::methods]
impl<const N: usize> Statics<N> {
    #[qjs(static)]
    fn size() -> usize {
        N
    }
}

/// Statics need a constructor to be on, but nobody can call that.
#[test]
fn statics_without_a_constructor() {
    fn traces<'js, T: Trace<'js>>() -> bool {
        T::TRACES
    }
    assert!(traces::<Listener<'_, u8>>());
    assert!(!traces::<Statics<3>>());
    test_with(|ctx| {
        Class::<Statics<3>>::define(&ctx.globals()).unwrap();
        assert_eq!(ctx.eval::<i32, _>("Statics.size()").unwrap(), 3);
        let error = ctx.eval::<rbun::Value, _>("new Statics()").catch(&ctx).unwrap_err();
        assert!(error.to_string().contains("TypeError: Statics has no constructor for JavaScript"), "{error}");
    })
}

/// Rust code that makes instances and never calls into script still has the dead
/// ones freed.
#[test]
fn a_loop_of_instances_frees_the_dead_ones() {
    static DROPPED: AtomicUsize = AtomicUsize::new(0);

    #[rbun::class]
    #[derive(rbun::derive::Trace, rbun::derive::JsLifetime)]
    struct Large {
        bytes: Vec<u8>,
    }

    #[rbun::methods]
    impl Large {}

    impl Drop for Large {
        fn drop(&mut self) {
            DROPPED.fetch_add(1, Ordering::SeqCst);
        }
    }

    test_with(|ctx| {
        for _ in 0..2000 {
            ctx.report_memory(1 << 20);
            Class::instance(ctx, Large { bytes: Vec::new() }).unwrap();
        }
        assert!(DROPPED.load(Ordering::SeqCst) > 0, "no instance was freed");
    });
}

/// `TRACES` of a type that contains itself must not depend on itself.
#[test]
fn derive_trace_for_a_recursive_type() {
    #[derive(rbun::derive::Trace)]
    #[allow(dead_code)]
    struct Node<'js> {
        children: Vec<Node<'js>>,
        next: Option<Box<Self>>,
        function: Option<rbun::Function<'js>>,
    }

    const { assert!(<Node as Trace>::TRACES) };
}
