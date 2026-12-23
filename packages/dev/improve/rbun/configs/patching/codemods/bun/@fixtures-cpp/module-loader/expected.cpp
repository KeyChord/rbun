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

// [rbun patch] for `bun_embed_module_import` in RbunEmbed.cpp: the promise for the source
// code of a module, as if an `onLoad` callback had returned these UTF-8 contents.
JSValue fetchESMSourceCodeOfHost(Zig::GlobalObject* globalObject, JSC::JSString* specifierJS, BunString* specifier, const uint8_t* contents, size_t length, BunLoaderType loader)
{
    ErrorableResolvedSource res;
    BunString referrer = Bun::toString(JSC::getVM(globalObject).propertyNames->undefinedKeyword.string());
    CodeString source { contentsFromBytes(contents, length), JSValue(), loader };
    return fetchESMSourceCode<true>(globalObject, nullptr, specifierJS, &res, specifier, &referrer, nullptr, false, &source);
}

} // namespace Bun
