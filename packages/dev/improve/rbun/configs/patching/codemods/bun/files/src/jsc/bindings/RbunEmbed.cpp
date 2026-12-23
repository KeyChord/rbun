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
#include "ModuleGraph.h"
#include "ZigGlobalObject.h"
#include <wtf/SIMDUTF.h>

#include <JavaScriptCore/AbstractSlotVisitorInlines.h>
#include <JavaScriptCore/CallFrameInlines.h>
#include <JavaScriptCore/CodeCache.h>
#include <JavaScriptCore/Completion.h>
#include <JavaScriptCore/ConstructData.h>
#include <JavaScriptCore/DateInstance.h>
#include <JavaScriptCore/DeclaredNamesLink.h>
#include <JavaScriptCore/ErrorInstance.h>
#include <JavaScriptCore/HeapInlines.h>
#include <JavaScriptCore/HeapObserver.h>
#include <JavaScriptCore/InternalFunction.h>
#include <JavaScriptCore/JSArrayBuffer.h>
#include <JavaScriptCore/JSArrayBufferView.h>
#include <JavaScriptCore/JSCInlines.h>
#include <JavaScriptCore/JSDestructibleObject.h>
#include <JavaScriptCore/JSNativeStdFunction.h>
#include <JavaScriptCore/JSModuleLoader.h>
#include <JavaScriptCore/JSModuleLoaderInlines.h>
#include <JavaScriptCore/JSModuleNamespaceObject.h>
#include <JavaScriptCore/JSONObject.h>
#include <JavaScriptCore/JSONObjectInlines.h>
#include <JavaScriptCore/JSPromise.h>
#include <JavaScriptCore/MicrotaskCallInlines.h>
#include <JavaScriptCore/ModuleAnalyzer.h>
#include <JavaScriptCore/ModuleRegistryEntry.h>
#include <JavaScriptCore/Nodes.h>
#include <JavaScriptCore/ObjectConstructor.h>
#include <JavaScriptCore/Parser.h>
#include <JavaScriptCore/ParserError.h>
#include <JavaScriptCore/SimpleMarkingConstraint.h>
#include <JavaScriptCore/SlotVisitorInlines.h>
#include <JavaScriptCore/SourceCode.h>
#include <JavaScriptCore/Symbol.h>
#include <JavaScriptCore/UnlinkedModuleProgramCodeBlock.h>
#include <JavaScriptCore/VMEntryScopeInlines.h>
#include <JavaScriptCore/VMInlines.h>
#include <wtf/URL.h>

extern "C" JSC::EncodedJSValue BunString__createUTF8ForJS(JSC::JSGlobalObject*, const char*, size_t);
extern "C" bool Bun__hasJobsForCheckpoint(Zig::GlobalObject*);
namespace Bun {
void forgetAsyncContextOfLoadedFile();
// In `ModuleLoader.cpp`, from the codemod.
JSC::JSValue fetchESMSourceCodeOfHost(Zig::GlobalObject*, JSC::JSString* specifierJS, BunString* specifier, const uint8_t* contents, size_t length, BunLoaderType);
}
// In `src/runtime/embed.rs`.
extern "C" bool Rbun__eventLoopOwesCheckpoint(void* bunVM);

namespace JSC {

// JavaScriptCore parses a module once to find its exports and once more to compile it.
// `compilePlainModule` does both with one tree, for which it needs two things that WebKit
// does not offer. If either changes, this does not compile or link.

// The headers of the prebuilt WebKit lack `BytecodeGenerator.h`. This is what is used of it.
class BytecodeGenerator {
public:
    template<typename Node, typename UnlinkedCodeBlock>
    static ParserError generate(VM&, Node*, const SourceCode&, UnlinkedCodeBlock*, OptionSet<CodeGenerationMode>, const RefPtr<TDZEnvironmentLink>&, const FixedVector<Identifier>*, const PrivateNameEnvironment*, OptimizeBytecode, RefPtr<DeclaredNamesLink>);
};
extern template ParserError BytecodeGenerator::generate<ModuleProgramNode, UnlinkedModuleProgramCodeBlock>(VM&, ModuleProgramNode*, const SourceCode&, UnlinkedModuleProgramCodeBlock*, OptionSet<CodeGenerationMode>, const RefPtr<TDZEnvironmentLink>&, const FixedVector<Identifier>*, const PrivateNameEnvironment*, OptimizeBytecode, RefPtr<DeclaredNamesLink>);

}

// The private map of a `CodeCache`. An explicit instantiation may name private members.
JSC::CodeCacheMap& rbunCodeCacheMap(JSC::CodeCache&);
template<auto member> struct RbunCodeCacheMap {
    friend JSC::CodeCacheMap& rbunCodeCacheMap(JSC::CodeCache& cache) { return cache.*member; }
};
template struct RbunCodeCacheMap<&JSC::CodeCache::m_sourceCode>;

// The same for how many times script was entered from outside, which `HostEntryScope` counts.
uint64_t& rbunOutermostEntryCount(JSC::VM&);
template<auto member> struct RbunOutermostEntryCount {
    friend uint64_t& rbunOutermostEntryCount(JSC::VM& vm) { return vm.*member; }
};
template struct RbunOutermostEntryCount<&JSC::VM::m_outermostEntryCount>;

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

// ─── Host ────────────────────────────────────────────────────────────────

// Where plain properties are, by the structure of the object and the key. Reading or
// writing one again then takes no lookup, as in code that the JIT compiled.
//
// An entry is right for as long as its structure and its key exist: a structure that
// is not a dictionary never moves a property or changes its attributes, and it keeps
// the key alive. A collection can free both and give their addresses to others, so
// the table is emptied after each one.
class PropertyCache final : public HeapObserver {
public:
    struct Entry {
        UniquedStringImpl* uid { nullptr };
        StructureID structureID {};
        uint16_t offset { 0 };
        bool isWritable { false };
    };

    ALWAYS_INLINE Entry* find(StructureID structureID, const StringImpl* uid)
    {
        auto& entry = entryFor(structureID, uid);
        return entry.uid == uid && entry.structureID == structureID ? &entry : nullptr;
    }

    void add(JSObject* object, UniquedStringImpl* uid, PropertyOffset offset, bool isWritable)
    {
        auto* structure = object->structure();
        if (offset < 0 || offset > std::numeric_limits<uint16_t>::max() || !structure->propertyAccessesAreCacheable() || structure->isDictionary()
            || structure->isCompiledStructure() || structure->typeInfo().getOwnPropertySlotIsImpure())
            return;
        entryFor(object->structureID(), uid) = { uid, object->structureID(), static_cast<uint16_t>(offset), isWritable && !structure->isImmutableProperty(uid) };
    }

    void willGarbageCollect() final {}
    void didGarbageCollect(CollectionScope) final {}
    void clearCachesInEpilogue() final { m_entries.fill({}); }

private:
    static constexpr size_t size = 256;

    ALWAYS_INLINE Entry& entryFor(StructureID structureID, const StringImpl* uid)
    {
        // Both are aligned to 16 bytes.
        return m_entries[((std::bit_cast<uint32_t>(structureID) >> 4) ^ (std::bit_cast<uintptr_t>(uid) >> 4)) % size];
    }

    std::array<Entry, size> m_entries {};
};

// What JavaScriptCore found in the text of a module that needs neither Bun's transpiler nor
// any other module.
struct PlainModule {
    String text;
    CodeFeatures features;
    bool hasTopLevelAwait;
    // The name of each export, and of the variable behind it.
    Vector<std::pair<Identifier, Identifier>, 4> exports;
};

// The plain modules of late, so that a host that makes many modules from one text has it
// analyzed once. JavaScriptCore keeps the compiled code of a text in the same way.
class PlainModuleCache {
public:
    static constexpr size_t maxLength = 16 * 1024;

    const PlainModule* find(std::span<const uint8_t> text)
    {
        auto& entry = entryFor(text);
        return entry && equal(entry->text.impl(), byteCast<Latin1Character>(text)) ? &*entry : nullptr;
    }

    void add(const String& text, const JSModuleRecord& record)
    {
        if (text.length() > maxLength)
            return;
        PlainModule plain { text, record.features(), record.hasTLA(), {} };
        for (auto& entry : record.exportEntries().values())
            plain.exports.append({ entry.exportName, entry.localName });
        entryFor(byteCast<uint8_t>(text.span8())) = WTF::move(plain);
    }

private:
    static constexpr size_t size = 16;

    // `find` compares the whole text, so that a poor hash costs time and nothing else.
    std::optional<PlainModule>& entryFor(std::span<const uint8_t> text)
    {
        return m_entries[StringHasher::computeHashAndMaskTop8Bits(byteCast<Latin1Character>(text.first(std::min<size_t>(text.size(), 256)))) % size];
    }

    std::array<std::optional<PlainModule>, size> m_entries {};
};

// What the calls that a host makes most need each time. One for each VM, never freed.
struct Host {
    // Whether `bun_embed_vm_drain_microtasks` has anything to do after the call into
    // script that returned last. The host reads it, unless the call threw.
    bool needsCheckpoint { true };
    Zig::GlobalObject* globalObject;
    VM& vm;
    void* bunVM;
    // The last function that was called without a link. See `linkedCallFor`.
    ExecutableBase* lastUnlinked { nullptr };
    PropertyCache properties {};
    PlainModuleCache plainModules {};
    // The plugins of `bun_embed_module_set_hooks`, to add them again after
    // `Bun.plugin.clearAll()`.
    Strong<JSObject> onResolve {};
    Strong<JSObject> onLoad {};
    String moduleNamespace {};
};

// The host of this thread, for `Bun.plugin.clearAll()`. Null in a worker.
static thread_local Host* hostOfThread = nullptr;

RBUN_EXPORT Host* bun_embed_host_create(JSGlobalObject* globalObject)
{
    auto* zigGlobalObject = static_cast<Zig::GlobalObject*>(globalObject);
    auto* host = new Host { .globalObject = zigGlobalObject, .vm = getVM(globalObject), .bunVM = zigGlobalObject->bunVM() };
    host->vm.heap.addObserver(&host->properties);
    hostOfThread = host;
    // Registers the thread, which `HostEntryScope` counts on.
    VMEntryScope entryScope(host->vm, globalObject);
    return host;
}

// A `VMEntryScope` for the thread that the host was made on, which is the only one to use
// the VM. The ordinary scope finds out each time whether its thread is registered.
class HostEntryScope {
    WTF_MAKE_NONCOPYABLE(HostEntryScope);

public:
    ALWAYS_INLINE HostEntryScope(VM& vm, JSGlobalObject* globalObject)
    {
        if (!vm.entryScope && !vm.hasAnyEntryScopeServiceRequest()) [[likely]] {
            // All else that `VMEntryScope::setUpSlow` does, which the constructor then skips.
            vm.entryScope = std::addressof(m_scope);
            ++rbunOutermostEntryCount(vm);
            vm.didEnterFromOutside();
        }
        new (std::addressof(m_scope)) VMEntryScope(vm, globalObject);
    }

    ALWAYS_INLINE ~HostEntryScope() { m_scope.~VMEntryScope(); }

private:
    union {
        VMEntryScope m_scope;
    };
};

// After script that the host called: do the microtask checkpoint here if no job is
// waiting for it. Most calls leave none behind, and a checkpoint takes longer than a
// short function.
static ALWAYS_INLINE void didRunScript(Host& host)
{
    auto* globalObject = host.globalObject;
    // The script that called the host is still running.
    if (host.vm.entryScope || Bun__hasJobsForCheckpoint(globalObject) || globalObject->m_moduleGraphs
        // What `AsyncLocalStorage.enterWith` leaves, which a checkpoint takes back.
        || !globalObject->m_asyncContextData.get()->getInternalField(0).isUndefined()
        || Rbun__eventLoopOwesCheckpoint(host.bunVM)) [[unlikely]] {
        host.needsCheckpoint = true;
        return;
    }
    // The rest of a checkpoint: a `WeakRef` may lose its target from now on, and what
    // follows is not part of a file that was being loaded.
    host.vm.finalizeSynchronousJSExecution();
    // There can only be one once `AsyncLocalStorage` is in use.
    if (host.vm.isAsyncContextTrackingEnabled()) [[unlikely]]
        Bun::forgetAsyncContextOfLoadedFile();
    host.needsCheckpoint = false;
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

// A link to the compiled code of `function`, or null if this call has to go without.
//
// This is how JavaScriptCore itself calls the reactions of promises. The link moves
// along when the function is compiled again, and the VM drops it with the code. There
// are few links in a VM, so only a function that is called again gets one.
static ALWAYS_INLINE MicrotaskCall* linkedCallFor(Host& host, JSValue function, size_t argumentCount)
{
    if (argumentCount > MicrotaskCall::maxCallArguments || host.globalObject->hasDebugger()) [[unlikely]]
        return nullptr;
    auto& links = host.vm.syncResumeCallCache();
    auto* link = links.find(function);
    if (link && link->canCallWithArgumentCount(1 + argumentCount)) [[likely]]
        return link;

    if (!function.isCell() || function.asCell()->type() != JSFunctionType)
        return nullptr;
    auto* jsFunction = uncheckedDowncast<JSFunction>(function.asCell());
    if (jsFunction->isHostFunction())
        return nullptr;
    auto* executable = jsFunction->jsExecutable();
    if (!link && std::exchange(host.lastUnlinked, executable) != executable)
        return nullptr;
    // It takes more arguments than there are, which only the ordinary way of calling
    // makes up for.
    if (argumentCount < executable->parameterCount())
        return nullptr;

    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host.vm);
    if (!link)
        link = links.nextEntryToReplace();
    {
        DeferTraps deferTraps(host.vm);
        link->initialize(host.vm, jsFunction);
    }
    if (scope.exception()) [[unlikely]] {
        // The ordinary way meets the same error, and reports it.
        link->clear();
        scope.clearException();
        return nullptr;
    }
    return link->canCallWithArgumentCount(1 + argumentCount) ? link : nullptr;
}

static ALWAYS_INLINE JSValue callLinked(VM& vm, MicrotaskCall& link, JSFunction* function, JSValue thisValue, const EncodedJSValue* arguments, size_t argumentCount)
{
    auto argument = [&](size_t index) ALWAYS_INLINE_LAMBDA { return JSValue::decode(arguments[index]); };
    switch (argumentCount) {
    case 0:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr);
    case 1:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr, argument(0));
    case 2:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr, argument(0), argument(1));
    case 3:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr, argument(0), argument(1), argument(2));
    case 4:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr, argument(0), argument(1), argument(2), argument(3));
    case 5:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr, argument(0), argument(1), argument(2), argument(3), argument(4));
    case 6:
        return link.tryCallWithArguments(vm, function, thisValue, nullptr, argument(0), argument(1), argument(2), argument(3), argument(4), argument(5));
    default:
        RELEASE_ASSERT_NOT_REACHED();
    }
}

static EncodedJSValue callUnlinked(Host&, JSValue function, JSValue thisValue, const EncodedJSValue* arguments, size_t argumentCount, EncodedJSValue* exception);

RBUN_EXPORT EncodedJSValue bun_embed_call(Host* host, EncodedJSValue encodedFunction, EncodedJSValue thisValue, const EncodedJSValue* arguments, size_t argumentCount, EncodedJSValue* exception)
{
    auto& vm = host->vm;
    JSValue function = JSValue::decode(encodedFunction);
    if (isStopping(vm)) [[unlikely]] {
        host->needsCheckpoint = true;
        return JSValue::encode(jsUndefined());
    }

    auto* link = linkedCallFor(*host, function, argumentCount);
    if (!link || !vm.isSafeToRecurseSoft() || vm.disallowVMEntryCount) [[unlikely]]
        return callUnlinked(*host, function, JSValue::decode(thisValue), arguments, argumentCount, exception);

    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    auto* jsFunction = uncheckedDowncast<JSFunction>(function.asCell());
    JSValue result;
    {
        HostEntryScope entryScope(vm, jsFunction->realm());
        result = callLinked(vm, *link, jsFunction, JSValue::decode(thisValue), arguments, argumentCount);
        vm.didEnterVM = true;
    }
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    // The entry scope may have had work to do that unlinked the code, and then nothing ran.
    if (!result) [[unlikely]]
        return callUnlinked(*host, function, JSValue::decode(thisValue), arguments, argumentCount, exception);
    didRunScript(*host);
    return JSValue::encode(result);
}

static NEVER_INLINE EncodedJSValue callUnlinked(Host& host, JSValue function, JSValue thisValue, const EncodedJSValue* arguments, size_t argumentCount, EncodedJSValue* exception)
{
    auto* globalObject = host.globalObject;
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host.vm);
    auto callData = getCallData(function);
    if (callData.type == CallData::Type::None) [[unlikely]] {
        *exception = JSValue::encode(createNotAFunctionError(globalObject, function));
        return {};
    }
    // The host keeps the arguments rooted, so they are passed where they are.
    ArgList argumentList(const_cast<EncodedJSValue*>(arguments), argumentCount);
    JSValue result = profiledCall(globalObject, ProfilingReason::API, function, callData, thisValue, argumentList);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    didRunScript(host);
    return JSValue::encode(result);
}

RBUN_EXPORT EncodedJSValue bun_embed_construct(Host* host, EncodedJSValue encodedConstructor, const EncodedJSValue* arguments, size_t argumentCount, EncodedJSValue* exception)
{
    auto* globalObject = host->globalObject;
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host->vm);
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
    didRunScript(*host);
    return JSValue::encode(result);
}

RBUN_EXPORT EncodedJSValue bun_embed_evaluate(Host* host, const uint8_t* source, size_t sourceLength, const uint8_t* url, size_t urlLength, EncodedJSValue* exception)
{
    auto* globalObject = host->globalObject;
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host->vm);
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
    didRunScript(*host);
    // Empty when the script has no completion value, as with a lone `;`.
    return JSValue::encode(result ? result : jsUndefined());
}

// ─── Modules ─────────────────────────────────────────────────────────────

static void appendModuleHooks(Host& host)
{
    auto& vm = host.vm;
    auto* everything = RegExp::create(vm, ".*"_s, {});
    String ofFiles;
    host.globalObject->onResolvePlugins.append(vm, everything, host.onResolve.get(), ofFiles);
    host.globalObject->onResolvePlugins.append(vm, everything, host.onResolve.get(), host.moduleNamespace);
    host.globalObject->onLoadPlugins.append(vm, everything, host.onLoad.get(), host.moduleNamespace);
}

static void restoreModuleHooks(Zig::GlobalObject* globalObject)
{
    auto* host = hostOfThread;
    if (host && host->globalObject == globalObject && host->onResolve)
        appendModuleHooks(*host);
}

// What `Bun.plugin` does with an `onResolve` for the names in files and in modules of the
// host, and with an `onLoad` for the modules of the host.
RBUN_EXPORT void bun_embed_module_set_hooks(Host* host, EncodedJSValue onResolve, EncodedJSValue onLoad, const uint8_t* namespaceName, size_t namespaceLength)
{
    auto& vm = host->vm;
    host->onResolve.set(vm, asObject(JSValue::decode(onResolve)));
    host->onLoad.set(vm, asObject(JSValue::decode(onLoad)));
    host->moduleNamespace = stringFromUTF8(namespaceName, namespaceLength);
    appendModuleHooks(*host);
}

using ModuleType = ScriptFetchParameters::Type;

static Identifier moduleKey(VM& vm, const uint8_t* key, size_t length)
{
    std::span characters { key, length };
    if (charactersAreAllASCII(characters))
        return Identifier::fromString(vm, byteCast<Latin1Character>(characters));
    return Identifier::fromString(vm, stringFromUTF8(key, length));
}

// Whether Bun's transpiler may do more with this JavaScript than print it again. It says yes
// if in doubt. TypeScript and JSX in JavaScript do not have to be found here: they are syntax
// errors without the transpiler, and a module with one goes to it.
static bool mayNeedTranspiler(std::span<const uint8_t> text)
{
    // Names that Bun gives a meaning, as the scope of a CommonJS module or by replacing
    // them, wherever they are.
    static constexpr std::array names { "import"_s, "require"_s, "module"_s, "exports"_s, "process"_s, "__dirname"_s, "__filename"_s, "Bun"_s, "using"_s };
    // By the first character, whether there is anything to look for, and by the second,
    // whether it can be one of the names.
    static constexpr auto characters = [] {
        std::array<std::array<bool, 256>, 2> tables {};
        for (auto name : names) {
            tables[0][static_cast<uint8_t>(name[0])] = true;
            tables[1][static_cast<uint8_t>(name[1])] = true;
        }
        // Decorators and pragmas, such as `// @bun`. Names with escapes in them, and what
        // is not ASCII, which Bun prints with escapes.
        tables[0]['@'] = tables[0]['\\'] = true;
        for (size_t c = 0x80; c < tables[0].size(); ++c)
            tables[0][c] = true;
        return tables;
    }();
    for (size_t i = 0; i < text.size(); ++i) {
        uint8_t c = text[i];
        if (!characters[0][c]) [[likely]]
            continue;
        if (c == '@' || c >= 0x80)
            return true;
        if (i + 1 == text.size())
            break;
        uint8_t next = text[i + 1];
        if (c == '\\') {
            if (next == 'u')
                return true;
            ++i;
            continue;
        }
        if (!characters[1][next])
            continue;
        auto rest = text.subspan(i);
        for (auto name : names) {
            if (name[0] == c && name[1] == next && rest.size() >= name.length() && equalSpans(rest.first(name.length()), byteCast<uint8_t>(name.span8())))
                return true;
        }
    }
    return false;
}

struct CompiledPlainModule {
    JSModuleRecord* record;
    // What `compilePlainModule` has put into JavaScriptCore's cache.
    SourceCodeKey cacheKey;
    UnlinkedModuleProgramCodeBlock* cachedCode { nullptr };
};

// The record of a module that JavaScriptCore can read without the transpiler, and that takes
// nothing from other modules. Its code is in JavaScriptCore's cache afterwards, where linking
// the record finds it.
//
// Nothing if it is not such a module, or has an error, which Bun then finds as well.
static std::optional<CompiledPlainModule> compilePlainModule(Host& host, const Identifier& key, const SourceCode& source)
{
    auto& vm = host.vm;
    ParserError error;
    // Apart from the use of the tree, this is what JavaScriptCore does in
    // `generateUnlinkedCodeBlockImpl` and `CodeCache::getUnlinkedGlobalCodeBlock`.
    constexpr auto features = StrictModeLexicallyScopedFeature;
    constexpr auto scriptMode = JSParserScriptMode::Module;
    constexpr auto parseMode = SourceParseMode::ModuleEvaluateMode;
    auto node = parse<ModuleProgramNode>(vm, source, Identifier(), ImplementationVisibility::Public, JSParserBuiltinMode::NotBuiltin, features, scriptMode, parseMode, FunctionMode::None, SuperBinding::NotNeeded, error);
    if (!node || error.isValid())
        return std::nullopt;

    // Without an export it may be CommonJS or a script.
    auto& exports = node->moduleScopeData().exportedBindings();
    if (exports.isEmpty())
        return std::nullopt;
    // `ModuleAnalyzer::analyze` takes a tree that lacks all but the module declarations. So
    // this goes through the statements itself, to find those that name another module.
    ModuleAnalyzer analyzer(host.globalObject, host.globalObject->moduleLoader(), key, source, node->features());
    auto* record = analyzer.moduleRecord();
    for (auto* statement = node->statements()->firstStatement(); statement; statement = statement->next()) {
        if (statement->isModuleDeclarationNode() && !static_cast<ModuleDeclarationNode*>(statement)->analyzeModule(analyzer))
            return std::nullopt;
    }
    if (!record->requestedModules().isEmpty() || !record->starExportEntries().isEmpty())
        return std::nullopt;
    record->setHasTLA(node->usesAwait());
    // None of the variables is imported, so what is exported is the module's own.
    for (auto& [localName, exportNames] : exports) {
        for (auto& exportName : exportNames)
            record->addExportEntry(AbstractModuleRecord::ExportEntry::createLocal(Identifier::fromUid(vm, exportName.get()), Identifier::fromUid(vm, localName.get())));
    }

    auto codeGenerationMode = host.globalObject->defaultCodeGenerationMode();
    auto& cache = rbunCodeCacheMap(*vm.codeCache());
    SourceCodeKey cacheKey { source, String(), SourceCodeType::ModuleType, features, scriptMode, DerivedContextType::None, EvalContextType::None, false, codeGenerationMode, std::nullopt };
    if (cache.findCacheAndUpdateAge<UnlinkedModuleProgramCodeBlock>(vm, cacheKey, CodeCacheMap::FetchFromDisk::No))
        return CompiledPlainModule { record, {} };
    ExecutableInfo info { false, PrivateBrandRequirement::None, false, ConstructorKind::None, scriptMode, SuperBinding::NotNeeded, parseMode, DerivedContextType::None, NeedsClassFieldInitializer::No, false, false, EvalContextType::None };
    auto* code = UnlinkedModuleProgramCodeBlock::create(vm, info, codeGenerationMode);
    code->recordParse(node->features(), node->lexicallyScopedFeatures(), node->hasCapturedVariables());
    auto* provider = source.provider();
    if (!provider->sourceURLDirective().isNull())
        code->setSourceURLDirective(provider->sourceURLDirective());
    if (!provider->sourceMappingURLDirective().isNull())
        code->setSourceMappingURLDirective(provider->sourceMappingURLDirective());
    code->setLineStarts(provider->lineStartsIfBuilt());
    error = BytecodeGenerator::generate(vm, node.get(), source, code, codeGenerationMode, nullptr, nullptr, nullptr, OptimizeBytecode::No, nullptr);
    if (error.isValid())
        return std::nullopt;
    cache.addCache(cacheKey, SourceCodeValue(vm, code, cache.age()));
    return CompiledPlainModule { record, WTF::move(cacheKey), code };
}

// Import a module whose text is `contents` right away, without the promises that the module
// loader takes for each step because a module may wait for others.
//
// Null if that is not possible, or if the module has to wait. It is then up to the loader,
// which goes on from where this got to.
static JSPromise* importPlainModule(Host& host, ModuleRegistryEntry* entry, const Identifier& key, std::span<const uint8_t> contents, JSObject*& moduleNamespace)
{
    auto& vm = host.vm;
    auto* globalObject = host.globalObject;
    // In a call from script, `import()` evaluates nothing before that script is done. The
    // others want to know the module from Bun.
    if (vm.entryScope || Bun__hasJobsForCheckpoint(globalObject) || globalObject->hasDebugger() || vm.controlFlowProfiler() || vm.runsOnlyStaticCode())
        return nullptr;

    if (key.string().endsWith(".cjs"_s))
        return nullptr;
    auto* plain = host.plainModules.find(contents);
    if (!plain && mayNeedTranspiler(contents))
        return nullptr;
    String text = plain ? plain->text : String { byteCast<Latin1Character>(contents) };
    auto source = makeSource(text, SourceOrigin { URL::fileURLWithFileSystemPath(key.string()) }, SourceTaintedOrigin::Untainted, String { key.string() }, TextPosition(), SourceProviderSourceType::Module);

    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    auto* loader = globalObject->moduleLoader();
    JSModuleRecord* record;
    std::optional<CompiledPlainModule> compiled;
    if (plain) {
        record = JSModuleRecord::create(globalObject, vm, globalObject->moduleRecordStructure(), loader, key, source, plain->features);
        record->reserveCapacity(0, 0, plain->exports.size());
        record->setHasTLA(plain->hasTopLevelAwait);
        for (auto& [exportName, localName] : plain->exports)
            record->addExportEntry(AbstractModuleRecord::ExportEntry::createLocal(exportName, localName));
    } else {
        compiled = compilePlainModule(host, key, source);
        if (!compiled)
            return nullptr;
        record = compiled->record;
        host.plainModules.add(text, *record);
    }
    vm.heap.reportExtraMemoryAllocated(record, record->sourceCode().memoryCost());
    entry->provideModule(vm, record);
    entry->markLoaded();

    // As the loader does once it has fetched what the module imports, which is nothing.
    record->setStatus(CyclicModuleRecord::Status::Unlinked);
    record->link(globalObject, nullptr);
    // The module has its code now. Most are never evaluated again, and what the cache holds
    // is marked in each garbage collection. If this one is, `plainModules` knows it, and its
    // code stays.
    if (compiled && compiled->cachedCode)
        rbunCodeCacheMap(*vm.codeCache()).removeIfHolds(compiled->cacheKey, compiled->cachedCode);
    if (!scope.exception()) [[likely]] {
        auto* promise = JSPromise::create(vm, globalObject->promiseStructure());
        auto* evaluated = static_cast<AbstractModuleRecord*>(record)->evaluate(globalObject, -1, promise);
        if (!scope.exception()) [[likely]] {
            switch (evaluated->status()) {
            case JSPromise::Status::Fulfilled:
                moduleNamespace = record->moduleNamespaceObject(globalObject);
                if (!scope.exception()) [[likely]] {
                    promise->resolve(globalObject, vm, moduleNamespace);
                    if (!scope.exception()) [[likely]]
                        return promise;
                }
                break;
            case JSPromise::Status::Rejected:
                // If nobody waits for it, this is the promise that is reported.
                return evaluated;
            case JSPromise::Status::Pending:
                // And here it is that of the loader.
                evaluated->markAsHandled();
                break;
            }
        }
    }
    moduleNamespace = nullptr;
    scope.clearException();
    return nullptr;
}

// `import()` of a module whose source the host has. Returns the promise for the
// namespace.
//
// `key` is what the module loader knows the module by. Unless it has that module
// already, it gets `contents`, which Bun reads as `loader` says (`BunLoaderType`).
// Nothing is asked to resolve `key` or to load it, neither a plugin nor the file
// system.
//
// `moduleNamespace` gets the namespace if the module is done already.
RBUN_EXPORT EncodedJSValue bun_embed_module_import(Host* host, const uint8_t* key, size_t keyLength, const uint8_t* contents, size_t length, uint8_t loader, EncodedJSValue* moduleNamespace, EncodedJSValue* exception)
{
    auto& vm = host->vm;
    auto* globalObject = host->globalObject;
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    if (isStopping(vm)) [[unlikely]] {
        host->needsCheckpoint = true;
        return JSValue::encode(jsUndefined());
    }

    auto identifier = moduleKey(vm, key, keyLength);
    auto* entry = globalObject->moduleLoader()->ensureRegistered(globalObject, identifier, ModuleType::JavaScript);
    if (entry->status() == ModuleRegistryEntry::Status::New && loader == BunLoaderTypeJS) {
        JSObject* result = nullptr;
        if (auto* promise = importPlainModule(*host, entry, identifier, { contents, length }, result)) {
            *moduleNamespace = JSValue::encode(result);
            didRunScript(*host);
            return JSValue::encode(promise);
        }
    }
    if (entry->status() == ModuleRegistryEntry::Status::New) {
        BunString specifier = Bun::toString(identifier.string());
        JSValue fetched = Bun::fetchESMSourceCodeOfHost(globalObject, jsString(vm, identifier.string()), &specifier, contents, length, loader);
        if (takeException(scope, exception)) [[unlikely]]
            return {};
        // Bun has a CommonJS module wait for others only when a module imports it.
        auto* promise = uncheckedDowncast<JSPromise>(fetched);
        if (promise->status() == JSPromise::Status::Rejected) {
            host->needsCheckpoint = true;
            return JSValue::encode(promise);
        }
        if (promise->status() == JSPromise::Status::Fulfilled) {
            globalObject->moduleLoader()->provideFetch(globalObject, identifier, ModuleType::JavaScript, promise->result());
            if (takeException(scope, exception)) [[unlikely]]
                return {};
        } else {
            // Held back until other imports are done. The loader below fetches the module
            // itself, and reports what goes wrong.
            promise->markAsHandled();
        }
    }

    auto* loaded = globalObject->moduleLoader()->requestImportModuleForKey(globalObject, identifier, Identifier::fromString(vm, "."_s), nullptr, nullptr);
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    // The loader's own promise counts as handled whatever happens. As `import()` in
    // script does, return another, whose rejection is reported if nothing handles it.
    auto* promise = JSPromise::create(vm, globalObject->promiseStructure());
    promise->resolve(globalObject, vm, loaded);
    host->needsCheckpoint = true;
    return JSValue::encode(promise);
}

// The namespace of a module, or zero unless it has been evaluated without an error.
RBUN_EXPORT EncodedJSValue bun_embed_module_namespace(Host* host, const uint8_t* key, size_t keyLength)
{
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host->vm);
    auto* entry = host->globalObject->moduleLoader()->registryEntry(moduleKey(host->vm, key, keyLength));
    auto* record = entry ? dynamicDowncast<CyclicModuleRecord>(entry->record()) : nullptr;
    if (!record || record->status() != CyclicModuleRecord::Status::Evaluated || record->evaluationError())
        return {};
    auto* moduleNamespace = record->getModuleNamespace(host->globalObject);
    if (scope.exception()) [[unlikely]] {
        // The host then imports the module, and gets the error from that.
        scope.clearException();
        return {};
    }
    return JSValue::encode(moduleNamespace);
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

// `Symbol[name]`, or empty if `name` is not a well-known symbol.
RBUN_EXPORT EncodedJSValue bun_embed_symbol_well_known(JSGlobalObject* globalObject, const uint8_t* name, size_t length)
{
    auto& vm = getVM(globalObject);
    std::span characters { byteCast<Latin1Character>(name), length };
#define RBUN_WELL_KNOWN_SYMBOL(symbol) \
    if (equal(characters, #symbol##_span8)) \
        return JSValue::encode(Symbol::create(vm, static_cast<SymbolImpl&>(*vm.propertyNames->symbol##Symbol.impl())));
    JSC_COMMON_PRIVATE_IDENTIFIERS_EACH_WELL_KNOWN_SYMBOL(RBUN_WELL_KNOWN_SYMBOL)
#undef RBUN_WELL_KNOWN_SYMBOL
    return {};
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

// The characters of a key that is an atom, as nearly all are, or otherwise of something
// that no entry of a `PropertyCache` has.
static ALWAYS_INLINE const StringImpl* cachedUidOf(JSValue key)
{
    return key.isCell() && key.asCell()->isString() ? asString(key)->tryGetValueImpl() : nullptr;
}

static NEVER_INLINE EncodedJSValue getUncached(Host& host, JSObject* object, JSValue key, EncodedJSValue* exception)
{
    auto* globalObject = host.globalObject;
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host.vm);
    JSValue result;
    if (auto index = indexOf(key))
        result = object->getIndex(globalObject, *index);
    else {
        auto identifier = key.toPropertyKey(globalObject);
        if (takeException(scope, exception)) [[unlikely]]
            return {};
        PropertySlot slot(object, PropertySlot::InternalMethodType::Get);
        bool found = object->getPropertySlot(globalObject, identifier, slot);
        if (takeException(scope, exception)) [[unlikely]]
            return {};
        if (!found)
            return JSValue::encode(jsUndefined());
        if (slot.isCacheableValue() && slot.slotBase() == object && !identifier.isSymbol())
            // Not for writing: some objects do more when a plain property of theirs is
            // written, as a function does for its `prototype`.
            host.properties.add(object, identifier.impl(), slot.cachedOffset(), false);
        result = slot.getValue(globalObject, identifier);
    }
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(result);
}

RBUN_EXPORT EncodedJSValue bun_embed_get(Host* host, EncodedJSValue encodedObject, EncodedJSValue encodedKey, EncodedJSValue* exception)
{
    JSObject* object = asObject(JSValue::decode(encodedObject));
    JSValue key = JSValue::decode(encodedKey);
    if (auto* uid = cachedUidOf(key)) [[likely]] {
        if (auto* entry = host->properties.find(object->structureID(), uid)) [[likely]]
            return JSValue::encode(object->getDirect(entry->offset));
    }
    return getUncached(*host, object, key, exception);
}

static NEVER_INLINE void setUncached(Host& host, JSObject* object, JSValue key, JSValue value, EncodedJSValue* exception)
{
    auto* globalObject = host.globalObject;
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(host.vm);
    if (auto index = indexOf(key))
        object->putByIndexInline(globalObject, *index, value, true);
    else {
        auto identifier = key.toPropertyKey(globalObject);
        if (takeException(scope, exception)) [[unlikely]]
            return;
        PutPropertySlot slot(object, true);
        object->methodTable()->put(object, globalObject, identifier, value, slot);
        if (!scope.exception() && slot.isCacheablePut() && slot.type() == PutPropertySlot::ExistingProperty && slot.base() == object && !identifier.isSymbol())
            host.properties.add(object, identifier.impl(), slot.cachedOffset(), true);
    }
    takeException(scope, exception);
}

// `object[key] = value` as strict-mode code does it: a write that cannot
// happen throws.
RBUN_EXPORT void bun_embed_set(Host* host, EncodedJSValue encodedObject, EncodedJSValue encodedKey, EncodedJSValue encodedValue, EncodedJSValue* exception)
{
    JSObject* object = asObject(JSValue::decode(encodedObject));
    JSValue key = JSValue::decode(encodedKey);
    JSValue value = JSValue::decode(encodedValue);
    if (auto* uid = cachedUidOf(key)) [[likely]] {
        if (auto* entry = host->properties.find(object->structureID(), uid); entry && entry->isWritable) [[likely]] {
            // Compiled code may count on the value until now.
            object->structure()->didReplaceProperty(entry->offset);
            object->putDirectOffset(host->vm, entry->offset, value);
            return;
        }
    }
    setUncached(*host, object, key, value, exception);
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

// `JSON.stringify`, whatever script has put in its place.
RBUN_EXPORT EncodedJSValue bun_embed_json_stringify_function(JSGlobalObject* globalObject, EncodedJSValue* exception)
{
    auto& vm = getVM(globalObject);
    auto scope = DECLARE_TOP_EXCEPTION_SCOPE(vm);
    auto* json = JSONObject::create(vm, globalObject, JSONObject::createStructure(vm, globalObject, globalObject->objectPrototype()));
    JSValue result = json->get(globalObject, Identifier::fromString(vm, "stringify"_s));
    if (takeException(scope, exception)) [[unlikely]]
        return {};
    return JSValue::encode(result);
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

// For `jsFunctionBunPluginClear`, from the codemod: `Bun.plugin.clearAll()` is for the
// plugins of script, and takes the host's along.
void rbunRestoreModuleHooks(Zig::GlobalObject* globalObject)
{
    RbunEmbed::restoreModuleHooks(globalObject);
}
