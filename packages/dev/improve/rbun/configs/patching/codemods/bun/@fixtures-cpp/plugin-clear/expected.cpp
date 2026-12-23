BUN_DEFINE_HOST_FUNCTION(jsFunctionBunPluginClear, (JSC::JSGlobalObject * globalObject, JSC::CallFrame* callframe))
{
    Zig::GlobalObject* global = static_cast<Zig::GlobalObject*>(globalObject);
    global->onLoadPlugins.clear();
    global->onResolvePlugins.clear();
    // [rbun patch] the host's plugins stay. Defined in RbunEmbed.cpp.
    void rbunRestoreModuleHooks(Zig::GlobalObject*);
    rbunRestoreModuleHooks(global);

    return JSC::JSValue::encode(JSC::jsUndefined());
}
