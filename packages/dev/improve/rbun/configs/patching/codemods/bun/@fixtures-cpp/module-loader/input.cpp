#include "root.h"

namespace Bun {

template<bool allowPromise>
static JSValue fetchESMSourceCode(
    Zig::GlobalObject* globalObject,
    JSModuleGraph* graph,
    JSC::JSString* specifierJS,
    ErrorableResolvedSource* res,
    BunString* specifier,
    BunString* referrer,
    BunString* typeAttribute,
    bool onLoadDeclined = false,
    const CodeString* pluginContents = nullptr)
{
    return {};
}

JSValue fetchESMSourceCodeAsync(
    Zig::GlobalObject* globalObject,
    JSModuleGraph* graph,
    JSC::JSString* specifierJS,
    ErrorableResolvedSource* res,
    BunString* specifier,
    BunString* referrer,
    BunString* typeAttribute)
{
    return fetchESMSourceCode<true>(globalObject, graph, specifierJS, res, specifier, referrer, typeAttribute);
}

} // namespace Bun
