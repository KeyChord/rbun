// [rbun patch] The value-level half of rbun's embedding ABI.
//
// JavaScriptCore's public C API covers most of what a host needs, but not the
// parts rbun is slowest or weakest at without help: it takes the API lock on
// every call, goes through UTF-16 for every string, cannot attach data to a
// function, assigns sloppily (a write to a read-only property is dropped), and
// roots values one hash-table entry at a time. The functions below replace
// those parts. `src/runtime/embed.rs` holds the event-loop and VM half.
//
// Contract, for every function here:
// - it runs on the VM's thread, which holds the API lock for good
//   (`bun_embed_vm_create`), except for `bun_embed_post` and the two
//   `bun_embed_gc_*` helpers a root visitor calls;
// - a thrown exception is moved into `*exception` and never left pending. The
//   host clears `*exception` first: an encoded value is never zero, so zero
//   means nothing was thrown;
// - the values it is given are kept alive by the caller.
//
// Declarations on the Rust side: `crates/rbun/src/ffi.rs`.

#include "root.h"

#include "BunClientData.h"
#include "GeneratedDomContext.h"
#include "ZigGlobalObject.h"
#include <wtf/SIMDUTF.h>

#include <JavaScriptCore/AbstractSlotVisitorInlines.h>
#include <JavaScriptCore/CallFrameInlines.h>
#include <JavaScriptCore/Completion.h>
#include <JavaScriptCore/ConstructData.h>
#include <JavaScriptCore/DateInstance.h>
#include <JavaScriptCore/ErrorInstance.h>
#include <JavaScriptCore/HeapInlines.h>
#include <JavaScriptCore/InternalFunction.h>
#include <JavaScriptCore/JSArrayBuffer.h>
#include <JavaScriptCore/JSArrayBufferView.h>
#include <JavaScriptCore/JSCInlines.h>
#include <JavaScriptCore/JSDestructibleObject.h>
#include <JavaScriptCore/JSNativeStdFunction.h>
#include <JavaScriptCore/JSONObject.h>
#include <JavaScriptCore/JSPromise.h>
#include <JavaScriptCore/ObjectConstructor.h>
#include <JavaScriptCore/SimpleMarkingConstraint.h>
#include <JavaScriptCore/SlotVisitorInlines.h>
#include <JavaScriptCore/SourceCode.h>
#include <JavaScriptCore/Symbol.h>
#include <wtf/URL.h>

extern "C" JSC::EncodedJSValue BunString__createUTF8ForJS(JSC::JSGlobalObject*, const char*, size_t);

// Bun compiles with `-fvisibility=hidden`. `scripts/embed-dylib.ts` finds the
// functions to export by this macro.
#define RBUN_EXPORT extern "C" __attribute__((visibility("default"), used))

namespace RbunEmbed {
using namespace JSC;

using DropFn = void (*)(void* data);

// Host data owned by a garbage-collected cell. `drop` runs while the cell is
// swept, so the host must only queue the data there and free it later.
class HostData {
    WTF_MAKE_NONCOPYABLE(HostData);

public:
    HostData(void* data, DropFn drop)
        : m_data(data)
        , m_drop(drop)
    {
    }
    HostData(HostData&& other)
        : m_data(std::exchange(other.m_data, nullptr))
        , m_drop(other.m_drop)
    {
    }
    ~HostData()
    {
        if (m_data)
            m_drop(m_data);
    }
    void* get() const { return m_data; }

private:
    void* m_data;
    DropFn m_drop;
};

// An object that carries a host value: what `#[rbun::class]` instances are.
//
// A plain object otherwise. A C API object (`JSObjectMake` with a class)
// overrides every property lookup, which keeps the JIT from caching a method
// call on it; this one does not.
class Instance final : public JSDestructibleObject {
public:
    using Base = JSDestructibleObject;
    static constexpr unsigned StructureFlags = Base::StructureFlags;
    static constexpr DestructionMode needsDestruction = NeedsDestruction;

    template<typename CellType, SubspaceAccess>
    static CompleteSubspace* subspaceFor(VM& vm)
    {
        return &vm.destructibleObjectSpace();
    }

    DECLARE_INFO;

    static Structure* createStructure(VM& vm, JSGlobalObject* globalObject, JSValue prototype)
    {
        return Bun::createClassStructure(vm, globalObject, prototype, TypeInfo(ObjectType, StructureFlags), info());
    }

    static Instance* create(VM& vm, Structure* structure, void* data, DropFn drop)
    {
        auto* instance = new (NotNull, allocateCell<Instance>(vm)) Instance(vm, structure, data, drop);
        instance->finishCreation(vm);
        return instance;
    }

    static void destroy(JSCell* cell)
    {
        static_cast<Instance*>(cell)->Instance::~Instance();
    }

    void* data() const { return m_host.get(); }

private:
    Instance(VM& vm, Structure* structure, void* data, DropFn drop)
        : Base(vm, structure)
        , m_host(data, drop)
    {
    }

    HostData m_host;
};

const ClassInfo Instance::s_info = { "Object"_s, &Base::s_info, nullptr, nullptr, CREATE_METHOD_TABLE(Instance) };

static bool takeException(TopExceptionScope& scope, EncodedJSValue* exception)
{
    auto* thrown = scope.exception();
    if (!thrown) [[likely]]
        return false;
    *exception = JSValue::encode(thrown->value());
    scope.clearException();
    return true;
}

static String stringFromUTF8(const uint8_t* characters, size_t length)
{
    if (!length)
        return emptyString();
    return String::fromUTF8ReplacingInvalidSequences(std::span { reinterpret_cast<const char8_t*>(characters), length });
}

// Whether the VM was told to stop. Running script then would only unwind, so a
// call is a no-op, as it is for Bun's own callbacks.
static bool isStopping(VM& vm)
{
    return WebCore::clientData(vm)->isStoppingOrStopped(vm);
}

// ─── Functions ───────────────────────────────────────────────────────────

struct CallInfo {
    EncodedJSValue callee;
    // `undefined` in a construct call.
    EncodedJSValue thisValue;
    // `undefined` in an ordinary call.
    EncodedJSValue newTarget;
    const EncodedJSValue* arguments;
    size_t argumentCount;
};

using CallFn = EncodedJSValue (*)(void* data, const CallInfo*, EncodedJSValue* exception);

// Set by `constructHostFunction` for the function it is about to run. A
// `JSNativeStdFunction` gets the same call frame either way, and only the
// entry point knows which kind of call it is.
static thread_local bool s_constructing = false;

static JSC_DECLARE_HOST_FUNCTION(constructHostFunction);

JSC_DEFINE_HOST_FUNCTION(constructHostFunction, (JSGlobalObject * globalObject, CallFrame* callFrame))
{
    auto* function = uncheckedDowncast<JSNativeStdFunction>(callFrame->jsCallee());
    s_constructing = true;
    return function->function()(globalObject, callFrame);
}

RBUN_EXPORT EncodedJSValue bun_embed_function_create(JSGlobalObject* globalObject, const uint8_t* name, size_t nameLength, unsigned length, bool constructible, void* data, CallFn call, DropFn drop)
{
    auto& vm = getVM(globalObject);
    auto body = [host = HostData(data, drop), call](JSGlobalObject* globalObject, CallFrame* callFrame) -> EncodedJSValue {
        auto scope = DECLARE_THROW_SCOPE(getVM(globalObject));
        bool constructing = std::exchange(s_constructing, false);
        CallInfo info {
            .callee = JSValue::encode(callFrame->jsCallee()),
            // A call by name, `f()`, may pass the scope that `f` was found in, which
            // is up to the callee to turn into `undefined`.
            .thisValue = constructing ? JSValue::encode(jsUndefined()) : JSValue::encode(callFrame->thisValue().toThis(globalObject, ECMAMode::strict())),
            .newTarget = constructing ? JSValue::encode(callFrame->newTarget()) : JSValue::encode(jsUndefined()),
            .arguments = reinterpret_cast<const EncodedJSValue*>(callFrame->addressOfArgumentsStart()),
            .argumentCount = callFrame->argumentCount(),
        };
        EncodedJSValue exception = 0;
        EncodedJSValue result = call(host.get(), &info, &exception);
        if (exception) [[unlikely]] {
            throwException(globalObject, scope, JSValue::decode(exception));
            return {};
        }
        return result;
    };
    // Named, or the overload that takes captures matches better.
    NativeFunction nativeConstructor = constructible ? constructHostFunction : callHostFunctionAsConstructor;
    return JSValue::encode(JSNativeStdFunction::create(vm, globalObject, length, stringFromUTF8(name, nameLength), WTF::move(body), NoIntrinsic, nativeConstructor));
}

RBUN_EXPORT EncodedJSValue bun_embed_call(JSGlobalObject* globalObject, EncodedJSValue encodedFunction, EncodedJSValue thisValue, const EncodedJSValue* arguments, size_t argumentCount, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    if (isStopping(vm)) [[unlikely]]
        return JSValue::encode(jsUndefined());

    JSValue function = JSValue::decode(encodedFunction);
    auto callData = getCallData(function);
    if (callData.type == CallData::Type::None) [[unlikely]] {
        *exception = JSValue::encode(createNotAFunctionError(globalObject, function));
        return {};
    }
    // The host keeps the arguments rooted, so they are passed where they are.
    ArgList argumentList(const_cast<EncodedJSValue*>(arguments), argumentCount);
    JSValue result = profiledCall(globalObject, ProfilingReason::API, function, callData, JSValue::decode(thisValue), argumentList);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(result);
}

RBUN_EXPORT EncodedJSValue bun_embed_construct(JSGlobalObject* globalObject, EncodedJSValue encodedConstructor, const EncodedJSValue* arguments, size_t argumentCount, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSValue constructor = JSValue::decode(encodedConstructor);
    auto constructData = JSC::getConstructData(constructor);
    if (constructData.type == CallData::Type::None) [[unlikely]] {
        *exception = JSValue::encode(createNotAConstructorError(globalObject, constructor));
        return {};
    }
    ArgList argumentList(const_cast<EncodedJSValue*>(arguments), argumentCount);
    JSObject* result = construct(globalObject, constructor, constructData, argumentList, constructor);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(result);
}

RBUN_EXPORT EncodedJSValue bun_embed_evaluate(JSGlobalObject* globalObject, const uint8_t* source, size_t sourceLength, const uint8_t* url, size_t urlLength, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    URL sourceURL { stringFromUTF8(url, urlLength) };
    auto code = makeSource(stringFromUTF8(source, sourceLength), SourceOrigin { sourceURL }, SourceTaintedOrigin::Untainted, sourceURL.string());
    NakedPtr<JSC::Exception> thrown;
    JSValue result = profiledEvaluate(globalObject, ProfilingReason::API, code, JSValue(), thrown);
    if (thrown) {
        scope.clearException();
        *exception = JSValue::encode(thrown->value());
        return {};
    }
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    // Empty when the script has no completion value, as with a lone `;`.
    return JSValue::encode(result ? result : jsUndefined());
}

// ─── Instances ───────────────────────────────────────────────────────────

// The structure every instance with `prototype` shares. A cell the host has to
// root, but not a value to give to script.
RBUN_EXPORT EncodedJSValue bun_embed_instance_structure(JSGlobalObject* globalObject, EncodedJSValue prototype)
{
    return JSValue::encode(JSValue(static_cast<JSCell*>(Instance::createStructure(getVM(globalObject), globalObject, JSValue::decode(prototype)))));
}

RBUN_EXPORT EncodedJSValue bun_embed_instance_create(JSGlobalObject* globalObject, EncodedJSValue encodedStructure, void* data, DropFn drop)
{
    auto* structure = uncheckedDowncast<Structure>(JSValue::decode(encodedStructure).asCell());
    return JSValue::encode(Instance::create(getVM(globalObject), structure, data, drop));
}

// The data of an instance, or null for any other value.
RBUN_EXPORT void* bun_embed_instance_data(EncodedJSValue encoded)
{
    auto* instance = dynamicDowncast<Instance>(JSValue::decode(encoded));
    return instance ? instance->data() : nullptr;
}

// ─── Garbage collection ──────────────────────────────────────────────────

enum class VisitPhase : int {
    // The handles the host holds. Runs whenever the mutator may have run.
    Roots = 0,
    // What live instances hold. Runs again until it marks nothing new.
    Instances = 1,
};

using VisitFn = void (*)(void* data, void* visitor, int phase);

// Count `bytes` that objects of script hold outside of its heap. The collector
// otherwise takes a small object that owns much memory for a small object, and lets
// many of them pile up. This can collect.
RBUN_EXPORT void bun_embed_gc_report_memory(JSGlobalObject* globalObject, size_t bytes)
{
    getVM(globalObject).heap.deprecatedReportExtraMemory(bytes);
}

// `visit` runs with the world stopped, possibly on a collector thread, and can
// read what it needs from `data` without locks as long as only the VM's thread
// writes to it.
RBUN_EXPORT void bun_embed_gc_set_visitor(JSGlobalObject* globalObject, void* data, VisitFn visit)
{
    auto& heap = getVM(globalObject).heap;
    auto add = [&](ASCIILiteral abbreviation, ASCIILiteral name, VisitPhase phase, ConstraintVolatility volatility) {
        heap.addMarkingConstraint(makeUnique<SimpleMarkingConstraint>(
            abbreviation, name,
            MAKE_MARKING_CONSTRAINT_EXECUTOR_PAIR(([data, visit, phase](auto& visitor) {
                SetRootMarkReasonScope rootScope(visitor, RootMarkReason::StrongHandles);
                visit(data, static_cast<AbstractSlotVisitor*>(&visitor), static_cast<int>(phase));
            })),
            volatility, ConstraintConcurrency::Sequential));
    };
    add("Rbr"_s, "rbun handles"_s, VisitPhase::Roots, ConstraintVolatility::GreyedByExecution);
    add("Rbi"_s, "rbun instances"_s, VisitPhase::Instances, ConstraintVolatility::GreyedByMarking);
}

// Mark `count` values, skipping the ones that are not cells. Only from `visit`.
RBUN_EXPORT void bun_embed_gc_append(void* visitor, const EncodedJSValue* values, size_t count)
{
    auto& slotVisitor = *static_cast<AbstractSlotVisitor*>(visitor);
    for (size_t i = 0; i < count; i++)
        slotVisitor.appendUnbarriered(JSValue::decode(values[i]));
}

// Whether the collection in progress has reached `cell`. Only from `visit`.
RBUN_EXPORT bool bun_embed_gc_is_marked(EncodedJSValue cell)
{
    auto* marked = JSValue::decode(cell).asCell();
    return Heap::heap(marked)->isMarked(marked);
}

// ─── Strings ─────────────────────────────────────────────────────────────

RBUN_EXPORT EncodedJSValue bun_embed_string_create(JSGlobalObject* globalObject, const uint8_t* characters, size_t length, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    EncodedJSValue result = BunString__createUTF8ForJS(globalObject, reinterpret_cast<const char*>(characters), length);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return result;
}

// A string whose characters are in the atom table already, so using it as a
// property key looks nothing up.
RBUN_EXPORT EncodedJSValue bun_embed_atom_create(JSGlobalObject* globalObject, const uint8_t* characters, size_t length)
{
    auto& vm = getVM(globalObject);
    auto identifier = Identifier::fromString(vm, stringFromUTF8(characters, length));
    return JSValue::encode(jsString(vm, identifier.string()));
}

struct StringCharacters {
    const void* characters;
    size_t length;
    // Latin-1 when set, UTF-16 otherwise.
    bool is8Bit;
};

// The characters of a string value. They live as long as the string does and
// as long as script does not run, so the host copies them right away.
RBUN_EXPORT bool bun_embed_string_characters(JSGlobalObject* globalObject, EncodedJSValue value, StringCharacters* out, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    auto view = asString(JSValue::decode(value))->view(globalObject);
    if (takeException(scope, exception)) [[unlikely]]
        return false;
    StringView characters = view;
    out->length = characters.length();
    out->is8Bit = characters.is8Bit();
    if (characters.isEmpty())
        out->characters = nullptr;
    else if (characters.is8Bit())
        out->characters = characters.span8().data();
    else
        out->characters = characters.span16().data();
    return true;
}

// `String(value)`, except that a symbol throws, as it does in `${value}`.
RBUN_EXPORT EncodedJSValue bun_embed_to_string(JSGlobalObject* globalObject, EncodedJSValue value, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSString* result = JSValue::decode(value).toString(globalObject);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(result);
}

RBUN_EXPORT EncodedJSValue bun_embed_symbol_create(JSGlobalObject* globalObject, const uint8_t* description, size_t length)
{
    return JSValue::encode(Symbol::createWithDescription(getVM(globalObject), stringFromUTF8(description, length)));
}

// `symbol.description`.
RBUN_EXPORT EncodedJSValue bun_embed_symbol_description(JSGlobalObject* globalObject, EncodedJSValue symbol)
{
    JSString* description = asSymbol(JSValue::decode(symbol))->description(getVM(globalObject));
    return JSValue::encode(description ? JSValue(description) : jsUndefined());
}

// ─── Properties ──────────────────────────────────────────────────────────

// A key that is an array index already. Those never become identifiers.
static std::optional<uint32_t> indexOf(JSValue key)
{
    if (key.isInt32() && key.asInt32() >= 0)
        return static_cast<uint32_t>(key.asInt32());
    return std::nullopt;
}

RBUN_EXPORT EncodedJSValue bun_embed_get(JSGlobalObject* globalObject, EncodedJSValue encodedObject, EncodedJSValue encodedKey, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSObject* object = asObject(JSValue::decode(encodedObject));
    JSValue key = JSValue::decode(encodedKey);
    JSValue result;
    if (auto index = indexOf(key))
        result = object->getIndex(globalObject, *index);
    else {
        auto identifier = key.toPropertyKey(globalObject);
        if (takeException(scope, exception)) [[unlikely]]
            return {};
        result = object->get(globalObject, identifier);
    }
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(result);
}

// `object[key] = value` as strict-mode code does it: a write that cannot
// happen throws.
RBUN_EXPORT void bun_embed_set(JSGlobalObject* globalObject, EncodedJSValue encodedObject, EncodedJSValue encodedKey, EncodedJSValue encodedValue, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSObject* object = asObject(JSValue::decode(encodedObject));
    JSValue key = JSValue::decode(encodedKey);
    JSValue value = JSValue::decode(encodedValue);
    if (auto index = indexOf(key))
        object->putByIndexInline(globalObject, *index, value, true);
    else {
        auto identifier = key.toPropertyKey(globalObject);
        if (takeException(scope, exception)) [[unlikely]]
            return;
        PutPropertySlot slot(object, true);
        object->methodTable()->put(object, globalObject, identifier, value, slot);
    }
    takeException(scope, exception);
}

enum PropertyFlags : unsigned {
    Writable = 1 << 0,
    Enumerable = 1 << 1,
    Configurable = 1 << 2,
};

static void defineProperty(JSGlobalObject* globalObject, EncodedJSValue encodedObject, EncodedJSValue encodedKey, PropertyDescriptor& descriptor, unsigned flags, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSObject* object = asObject(JSValue::decode(encodedObject));
    auto identifier = JSValue::decode(encodedKey).toPropertyKey(globalObject);
    if (takeException(scope, exception)) [[unlikely]]
        return;
    descriptor.setEnumerable(flags & Enumerable);
    descriptor.setConfigurable(flags & Configurable);
    object->methodTable()->defineOwnProperty(object, globalObject, identifier, descriptor, true);
    takeException(scope, exception);
}

RBUN_EXPORT void bun_embed_define_value(JSGlobalObject* globalObject, EncodedJSValue object, EncodedJSValue key, EncodedJSValue value, unsigned flags, EncodedJSValue* exception)
{
    PropertyDescriptor descriptor;
    descriptor.setValue(JSValue::decode(value));
    descriptor.setWritable(flags & Writable);
    defineProperty(globalObject, object, key, descriptor, flags, exception);
}

// `getter` and `setter` are functions, or `undefined` for none.
RBUN_EXPORT void bun_embed_define_accessor(JSGlobalObject* globalObject, EncodedJSValue object, EncodedJSValue key, EncodedJSValue getter, EncodedJSValue setter, unsigned flags, EncodedJSValue* exception)
{
    PropertyDescriptor descriptor;
    descriptor.setGetter(JSValue::decode(getter));
    descriptor.setSetter(JSValue::decode(setter));
    defineProperty(globalObject, object, key, descriptor, flags, exception);
}

// An array of the object's own keys.
RBUN_EXPORT EncodedJSValue bun_embed_own_keys(JSGlobalObject* globalObject, EncodedJSValue object, bool strings, bool symbols, bool enumerableOnly, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    if (!strings && !symbols)
        return JSValue::encode(constructEmptyArray(globalObject, nullptr));
    auto names = strings && symbols ? PropertyNameMode::StringsAndSymbols : strings ? PropertyNameMode::Strings
                                                                                    : PropertyNameMode::Symbols;
    auto mode = enumerableOnly ? DontEnumPropertiesMode::Exclude : DontEnumPropertiesMode::Include;
    JSArray* keys = ownPropertyKeys(globalObject, asObject(JSValue::decode(object)), names, mode);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(keys);
}

RBUN_EXPORT EncodedJSValue bun_embed_get_prototype(JSGlobalObject* globalObject, EncodedJSValue object, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSValue prototype = asObject(JSValue::decode(object))->getPrototype(globalObject);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(prototype);
}

// `prototype` is an object or `null`.
RBUN_EXPORT void bun_embed_set_prototype(JSGlobalObject* globalObject, EncodedJSValue object, EncodedJSValue prototype, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    asObject(JSValue::decode(object))->setPrototype(vm, globalObject, JSValue::decode(prototype), true);
    takeException(scope, exception);
}

// ─── Kinds ───────────────────────────────────────────────────────────────

enum Kind : uint32_t {
    KindString = 1 << 0,
    KindSymbol = 1 << 1,
    KindBigInt = 1 << 2,
    KindObject = 1 << 3,
    KindCallable = 1 << 4,
    KindConstructor = 1 << 5,
    KindArray = 1 << 6,
    KindError = 1 << 7,
    KindPromise = 1 << 8,
    KindDate = 1 << 9,
    KindArrayBuffer = 1 << 10,
    KindArrayBufferView = 1 << 11,
};

// Whether `object` is an error by its class or by its prototype chain, the
// second for errors that are not `ErrorInstance` cells: Bun's `ResolveMessage`
// and `BuildMessage`. Reads the chain directly, so no script runs.
static bool isError(JSGlobalObject* globalObject, JSObject* object)
{
    if (object->inherits<ErrorInstance>())
        return true;
    JSObject* errorPrototype = globalObject->errorPrototype();
    for (JSValue prototype = object->getPrototypeDirect(); prototype.isObject(); prototype = asObject(prototype)->getPrototypeDirect()) {
        if (asObject(prototype) == errorPrototype)
            return true;
    }
    return false;
}

// Everything the host asks about a cell, in one call that never runs script.
// Zero for a value that is not a cell.
RBUN_EXPORT uint32_t bun_embed_classify(JSGlobalObject* globalObject, EncodedJSValue encoded)
{
    JSValue value = JSValue::decode(encoded);
    if (!value.isCell())
        return 0;
    if (value.isString())
        return KindString;
    if (value.isSymbol())
        return KindSymbol;
    if (value.isBigInt())
        return KindBigInt;
    JSObject* object = value.getObject();
    if (!object)
        return 0;
    uint32_t kind = KindObject;
    if (value.isCallable()) {
        kind |= KindCallable;
        if (value.isConstructor())
            kind |= KindConstructor;
        return kind;
    }
    if (isJSArray(object))
        kind |= KindArray;
    else if (object->inherits<JSPromise>())
        kind |= KindPromise;
    else if (object->inherits<DateInstance>())
        kind |= KindDate;
    else if (object->inherits<JSArrayBuffer>())
        kind |= KindArrayBuffer;
    else if (object->inherits<JSArrayBufferView>())
        kind |= KindArrayBufferView;
    else if (isError(globalObject, object))
        kind |= KindError;
    return kind;
}

// ─── Buffers ─────────────────────────────────────────────────────────────

// The order of `BufferKind` in `crates/rbun/src/ffi.rs`.
enum class BufferKind : uint8_t {
    None,
    ArrayBuffer,
    Int8,
    Uint8,
    Uint8Clamped,
    Int16,
    Uint16,
    Int32,
    Uint32,
    Float16,
    Float32,
    Float64,
    BigInt64,
    BigUint64,
    DataView,
};

static BufferKind bufferKindOf(JSCell* cell)
{
    if (cell->inherits<JSArrayBuffer>())
        return BufferKind::ArrayBuffer;
    switch (cell->type()) {
    case Int8ArrayType:
        return BufferKind::Int8;
    case Uint8ArrayType:
        return BufferKind::Uint8;
    case Uint8ClampedArrayType:
        return BufferKind::Uint8Clamped;
    case Int16ArrayType:
        return BufferKind::Int16;
    case Uint16ArrayType:
        return BufferKind::Uint16;
    case Int32ArrayType:
        return BufferKind::Int32;
    case Uint32ArrayType:
        return BufferKind::Uint32;
    case Float16ArrayType:
        return BufferKind::Float16;
    case Float32ArrayType:
        return BufferKind::Float32;
    case Float64ArrayType:
        return BufferKind::Float64;
    case BigInt64ArrayType:
        return BufferKind::BigInt64;
    case BigUint64ArrayType:
        return BufferKind::BigUint64;
    case DataViewType:
        return BufferKind::DataView;
    default:
        return BufferKind::None;
    }
}

struct BufferBytes {
    // Of a view, its first byte rather than the buffer's, which is where the C
    // API's `JSObjectGetTypedArrayBytesPtr` points.
    void* data;
    size_t byteLength;
    BufferKind kind;
    bool detached;
    // Other threads may write to it at any time.
    bool shared;
};

// Where the bytes of an `ArrayBuffer`, typed array or `DataView` are. They stay
// there only until script runs, or something asks a view for its buffer.
RBUN_EXPORT void bun_embed_buffer_bytes(EncodedJSValue encoded, BufferBytes* out)
{
    *out = { nullptr, 0, BufferKind::None, false, false };
    JSValue value = JSValue::decode(encoded);
    if (!value.isObject())
        return;
    JSCell* cell = value.asCell();
    out->kind = bufferKindOf(cell);
    if (out->kind == BufferKind::None)
        return;
    if (out->kind == BufferKind::ArrayBuffer) {
        auto* buffer = uncheckedDowncast<JSArrayBuffer>(cell)->impl();
        out->detached = buffer->isDetached();
        if (out->detached)
            return;
        out->shared = buffer->isShared();
        out->data = buffer->data();
        out->byteLength = buffer->byteLength();
        return;
    }
    auto* view = uncheckedDowncast<JSArrayBufferView>(cell);
    // Also a view that a resize left out of bounds.
    out->detached = view->isDetached() || view->isOutOfBounds();
    if (out->detached)
        return;
    out->shared = view->isShared();
    out->data = view->vector();
    out->byteLength = view->byteLength();
}

// ─── Errors ──────────────────────────────────────────────────────────────

// The order of `crate::error::ErrorKind`.
RBUN_EXPORT EncodedJSValue bun_embed_error_create(JSGlobalObject* globalObject, int kind, const uint8_t* message, size_t length)
{
    String text = stringFromUTF8(message, length);
    switch (kind) {
    case 1:
        return JSValue::encode(createTypeError(globalObject, text));
    case 2:
        return JSValue::encode(createRangeError(globalObject, text));
    case 3:
        return JSValue::encode(createReferenceError(globalObject, text));
    case 4:
        return JSValue::encode(createSyntaxError(globalObject, text));
    default:
        return JSValue::encode(createError(globalObject, text));
    }
}

// ─── JSON ────────────────────────────────────────────────────────────────

RBUN_EXPORT EncodedJSValue bun_embed_json_parse(JSGlobalObject* globalObject, const uint8_t* text, size_t length, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    JSValue result;
    if (length && simdutf::validate_ascii(reinterpret_cast<const char*>(text), length))
        result = JSONParseWithException(globalObject, StringView(std::span { reinterpret_cast<const Latin1Character*>(text), length }));
    else if (length)
        result = JSONParseWithException(globalObject, stringFromUTF8(text, length));
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    if (!result) {
        *exception = JSValue::encode(createSyntaxError(globalObject, "JSON Parse error: Unexpected EOF"_s));
        return {};
    }
    return JSValue::encode(result);
}

// `undefined` for a value JSON cannot represent.
RBUN_EXPORT EncodedJSValue bun_embed_json_stringify(JSGlobalObject* globalObject, EncodedJSValue value, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    String text = JSONStringify(globalObject, JSValue::decode(value), 0u);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(text.isNull() ? jsUndefined() : JSValue(jsString(vm, text)));
}

// ─── Promises ────────────────────────────────────────────────────────────

// A pending promise, settled with `bun_embed_promise_settle`. Cheaper than
// the C API's, which also creates a `resolve` and a `reject` function.
RBUN_EXPORT EncodedJSValue bun_embed_promise_create(JSGlobalObject* globalObject)
{
    return JSValue::encode(JSPromise::create(getVM(globalObject), globalObject->promiseStructure()));
}

RBUN_EXPORT void bun_embed_promise_settle(JSGlobalObject* globalObject, EncodedJSValue encodedPromise, EncodedJSValue value, bool rejected)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    auto* promise = dynamicDowncast<JSPromise>(JSValue::decode(encodedPromise));
    if (!promise || promise->status() != JSPromise::Status::Pending)
        return;
    if (rejected)
        promise->reject(vm, JSValue::decode(value));
    else
        promise->resolve(globalObject, vm, JSValue::decode(value));
    scope.clearException();
}

// `promise.then(callback, callback)` without a derived promise, and without
// looking up a `then` that script may have replaced. Does nothing with another
// object: that is what the promises of a dead instance are replaced with.
RBUN_EXPORT void bun_embed_promise_on_settled(JSGlobalObject* globalObject, EncodedJSValue encodedPromise, EncodedJSValue encodedCallback)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    auto* promise = dynamicDowncast<JSPromise>(JSValue::decode(encodedPromise));
    if (!promise)
        return;
    JSValue callback = JSValue::decode(encodedCallback);
    promise->performPromiseThenExported(vm, globalObject, callback, callback, jsUndefined());
    scope.clearException();
}

// ─── Event loop ──────────────────────────────────────────────────────────

// For `bun_embed_post`.
RBUN_EXPORT uint32_t bun_embed_context_id(JSGlobalObject* globalObject)
{
    return defaultGlobalObject(globalObject)->scriptExecutionContext()->identifier();
}

// Have the event loop call `callback` as a task of its own. The one function here
// that any thread may call.
RBUN_EXPORT void bun_embed_post(uint32_t contextId, void (*callback)(void* data), void* data)
{
    WebCore::ScriptExecutionContext::postTaskTo(contextId, [callback, data](WebCore::ScriptExecutionContext&) { callback(data); });
}

} // namespace RbunEmbed
