/**
 * JSSG codemod that makes Bun's Rust runtime embeddable by rbun.
 *
 * Each source file is routed by a content signature, so the same codemod can be
 * pointed at any of them (and at the fixtures under `@fixtures/`, whose names
 * don't match the real paths):
 *
 *   src/runtime/lib.rs          Mount `pub(crate) mod embed;` next to the other
 *                               runtime modules. The module body itself is
 *                               `files/src/runtime/embed.rs`, copied verbatim
 *                               by `packages/com/github/oven-sh/bun/_vendor.ts`.
 *   src/runtime/cli/test_command.rs
 *                               Mount `embed` as a child module, so that
 *                               `files/src/runtime/cli/test_command_embed.rs`
 *                               can build the reporter, which has private
 *                               fields.
 *   src/jsc/bindings/ZigGlobalObject.cpp
 *                               `GlobalObject::moduleLoaderCreateImportMetaProperties`
 *                               is JSC's per-module `import.meta` factory. Its
 *                               return value is what JSC caches for the module,
 *                               and all three Bun method tables (plus Bake, via
 *                               `INHERIT_HOOK_METHOD`) route to this one body.
 *                               Give embedders a callback there so they can
 *                               decorate a module's real `import.meta` before it
 *                               is cached. JavaScriptCore has no public
 *                               `JS_GetImportMeta` equivalent (the materialized
 *                               object lives in the bytecode layer, not on
 *                               `AbstractModuleRecord`), so this push-shaped hook
 *                               is how rbun offers rquickjs's `Module::meta`
 *                               capability without patching JSC internals.
 *   src/jsc/bindings/ModuleLoader.cpp
 *                               Let `RbunEmbed.cpp` have the source that a host
 *                               gives transpiled, through a function that is
 *                               private to this file. A plugin's `onLoad` is the
 *                               only other way to it, with two calls into script.
 *   src/jsc/bindings/BunPlugin.cpp
 *                               `Bun.plugin.clearAll()` keeps the plugins that
 *                               rbun's modules are loaded through.
 *   src/jsc/bindings/MimallocOverrideDarwin.cpp
 *                               Bun's `operator new` and `operator delete`,
 *                               which the executable exports to the whole
 *                               process. A library keeps them to itself.
 *
 * Idempotent: every replacement carries a `[rbun patch]` marker and is skipped
 * when the marker is already present, so re-running over an already patched
 * file returns `null`. An anchor or a whole file that no longer matches
 * upstream throws: a loud signal to revisit the patch after a Bun upgrade,
 * rather than shipping a silently unpatched runtime.
 */

import type { SgRoot } from "@codemod.com/jssg-types/main";
import type Cpp from "@codemod.com/jssg-types/langs/cpp";
import type Rust from "@codemod.com/jssg-types/langs/rust";

import { applyJssgNodePatches } from "../../jssg-node-patch.ts";

const MARKER = "[rbun patch]";

async function codemod(root: SgRoot<Cpp | Rust>): Promise<string | null> {
  const source = root.root().text();

  // src/runtime/lib.rs: the runtime crate root, identified by its module list.
  if (source.includes("pub(crate) mod dispatch;") && source.includes("pub(crate) mod hw_exports;")) {
    return patchRuntimeLib(root);
  }
  // src/runtime/cli/test_command.rs: `bun test`.
  if (source.includes("pub(crate) struct TestCommand;") && source.includes("struct CommandLineReporter")) {
    return patchTestCommand(root);
  }
  // src/jsc/bindings/ZigGlobalObject.cpp: the per-module `import.meta` factory.
  if (source.includes("GlobalObject::moduleLoaderCreateImportMetaProperties")) {
    return patchImportMeta(root);
  }
  // src/jsc/bindings/ModuleLoader.cpp: where the source of a module comes from.
  if (source.includes("JSValue fetchESMSourceCodeAsync(") && source.includes("static JSValue fetchESMSourceCode(")) {
    return patchModuleLoader(root);
  }
  // src/jsc/bindings/BunPlugin.cpp: `Bun.plugin`.
  if (source.includes("BUN_DEFINE_HOST_FUNCTION(jsFunctionBunPluginClear,")) {
    return patchPluginClear(root);
  }
  // src/jsc/bindings/MimallocOverrideDarwin.cpp: the allocator on macOS.
  if (source.includes("#define BUN_CALLED_FROM_EXECUTABLE")) {
    return patchDarwinAllocator(root);
  }
  throw new Error(
    `${root.filename()} matches no patch signature: upstream moved or renamed the code this ` +
      `codemod edits. Port the patch, or drop the file from patch.json if it is obsolete.`,
  );
}

function patchRuntimeLib(root: SgRoot<Rust>): string | null {
  return applyJssgNodePatches(root, [
    {
      contains: "pub(crate) mod dispatch;",
      kinds: ["mod_item"],
      replacements: [
        {
          from: "pub(crate) mod dispatch;",
          marker: MARKER,
          to: `pub(crate) mod dispatch;
// ${MARKER} the \`bun_embed_*\` C ABI rbun links against (process init, VM
// creation, event-loop ticking, promise helpers). Source lives in
// rbun/packages/dev/improve/rbun/configs/patching/codemods/bun/files/src/runtime/embed.rs.
pub(crate) mod embed;`,
        },
      ],
    },
  ]);
}

function patchTestCommand(root: SgRoot<Rust>): string | null {
  return applyJssgNodePatches(root, [
    {
      contains: "pub(crate) struct TestCommand;",
      kinds: ["struct_item"],
      replacements: [
        {
          from: "pub(crate) struct TestCommand;",
          marker: MARKER,
          to: `pub(crate) struct TestCommand;

// ${MARKER} \`bun:test\` for rbun, next to \`TestCommand::exec\` because it fills in
// private fields of the reporter.
#[path = "test_command_embed.rs"]
pub(crate) mod embed;`,
        },
      ],
    },
  ]);
}

/**
 * `src/jsc/bindings/ZigGlobalObject.cpp` — let the embedder decorate each
 * module's `import.meta`.
 *
 * The hook fires once per module, and whatever it returns is the object JSC
 * caches for that module, so a callback placed here can add properties that
 * behave exactly like the built-in ones. `key` is the module specifier, which
 * is what an embedder needs to decide what to attach.
 *
 * Declared `extern "C"` and weak-linked: a host that never sets a callback
 * pays one null check per module.
 */
function patchImportMeta(root: SgRoot<Cpp>): string | null {
  return applyJssgNodePatches(root, [
    {
      contains: "GlobalObject::moduleLoaderCreateImportMetaProperties",
      kinds: ["function_definition"],
      replacements: [
        {
          from: `    return importMeta;`,
          marker: MARKER,
          to: `    // ${MARKER} JSC caches whatever this hook returns as the module's
    // \`import.meta\`, and JavaScriptCore exposes no public getter for that
    // cached object afterwards (unlike QuickJS' \`JS_GetImportMeta\`, which
    // rquickjs' \`Module::meta\` wraps). Handing the fresh object to the
    // embedder here is therefore the only place a host can attach its own
    // properties to a module's real \`import.meta\`.
    if (bun_embed_import_meta_callback != nullptr) {
        bun_embed_import_meta_callback(
            reinterpret_cast<void*>(globalObject),
            JSC::JSValue::encode(key),
            JSC::JSValue::encode(JSC::JSValue(importMeta)));
    }
    return importMeta;`,
        },
      ],
    },
    {
      contains: "GlobalObject::moduleLoaderCreateImportMetaProperties",
      kinds: ["function_definition"],
      replacements: [
        {
          from: `JSC::JSObject* GlobalObject::moduleLoaderCreateImportMetaProperties(JSGlobalObject* globalObject,`,
          marker: `${MARKER} import.meta embedder callback`,
          to: `// ${MARKER} import.meta embedder callback. Set by the host through
// \`bun_embed_set_import_meta_callback\` (src/runtime/embed.rs); null when no
// host installed one, which is the case for the normal bun executable.
extern "C" void (*bun_embed_import_meta_callback)(void* globalObject, JSC::EncodedJSValue key, JSC::EncodedJSValue meta) = nullptr;

JSC::JSObject* GlobalObject::moduleLoaderCreateImportMetaProperties(JSGlobalObject* globalObject,`,
        },
      ],
    },
  ]);
}

/**
 * `src/jsc/bindings/ModuleLoader.cpp`: make a module from the source that a host
 * gives, exactly as if the `onLoad` callback of a plugin had returned it.
 */
function patchModuleLoader(root: SgRoot<Cpp>): string | null {
  return applyJssgNodePatches(root, [
    {
      contains: "JSValue fetchESMSourceCodeAsync(",
      kinds: ["function_definition"],
      replacements: [
        {
          from: `    return fetchESMSourceCode<true>(globalObject, graph, specifierJS, res, specifier, referrer, typeAttribute);
}`,
          marker: MARKER,
          to: `    return fetchESMSourceCode<true>(globalObject, graph, specifierJS, res, specifier, referrer, typeAttribute);
}

// ${MARKER} for \`bun_embed_module_import\` in RbunEmbed.cpp: the promise for the source
// code of a module, as if an \`onLoad\` callback had returned these UTF-8 contents.
JSValue fetchESMSourceCodeOfHost(Zig::GlobalObject* globalObject, JSC::JSString* specifierJS, BunString* specifier, const uint8_t* contents, size_t length, BunLoaderType loader)
{
    ErrorableResolvedSource res;
    BunString referrer = Bun::toString(JSC::getVM(globalObject).propertyNames->undefinedKeyword.string());
    CodeString source { contentsFromBytes(contents, length), JSValue(), loader };
    return fetchESMSourceCode<true>(globalObject, nullptr, specifierJS, &res, specifier, &referrer, nullptr, false, &source);
}`,
        },
      ],
    },
  ]);
}

/**
 * `src/jsc/bindings/BunPlugin.cpp`: `Bun.plugin.clearAll()` must not take away the
 * plugins through which Bun asks the host for its modules.
 */
function patchPluginClear(root: SgRoot<Cpp>): string | null {
  return applyJssgNodePatches(root, [
    {
      contains: "global->onResolvePlugins.clear();",
      replacements: [
        {
          from: `global->onResolvePlugins.clear();`,
          marker: MARKER,
          to: `global->onResolvePlugins.clear();
    // ${MARKER} the host's plugins stay. Defined in RbunEmbed.cpp.
    void rbunRestoreModuleHooks(Zig::GlobalObject*);
    rbunRestoreModuleHooks(global);`,
        },
      ],
    },
  ]);
}

/**
 * `src/jsc/bindings/MimallocOverrideDarwin.cpp`: leave the host's allocator
 * alone.
 *
 * `std::string` buffers are allocated and released both by code inlined in Bun
 * and by libc++.1.dylib, so the two have to agree on `operator new`. The `bun`
 * executable exports its own for dyld to bind every image to. A library that did
 * so would replace the operators of the host and of every system framework in
 * it, and would still crash when it is loaded with `dlopen`, which binds nothing
 * again. So take the blocks of `operator new` from the system allocator, whose
 * `free` is what libc++ calls. Bun's `operator delete` already releases blocks
 * of either allocator. `malloc`, Rust and JavaScriptCore still use Bun's.
 */
function patchDarwinAllocator(root: SgRoot<Cpp>): string | null {
  return applyJssgNodePatches(root, [
    {
      contains: "#define BUN_CALLED_FROM_EXECUTABLE",
      kinds: ["preproc_def"],
      replacements: [
        {
          from: "#define BUN_CALLED_FROM_EXECUTABLE isInExecutable(__builtin_return_address(0))",
          marker: MARKER,
          to: `// ${MARKER} always false in a library, which does not export these operators:
// libc++.1.dylib has to be able to release what they allocate.
#define BUN_CALLED_FROM_EXECUTABLE false`,
        },
      ],
    },
  ]);
}

export default codemod;
