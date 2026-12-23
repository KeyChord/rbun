# bun embed patch

> [!NOTE]
> This document is largely AI-written, so parts of it may not be fully accurate. It will be replaced with a hand-written version when I get the time.

JSSG codemod that makes Bun's Rust runtime (`bun_runtime`, Bun >= 1.4)
embeddable by rbun. Applied to the generated Bun `dist/` by
`packages/com/github/oven-sh/bun/_vendor.ts`; see the parent README for the commands.

## What it touches

| File | Edit | Why |
| --- | --- | --- |
| `src/runtime/lib.rs` | Insert `pub(crate) mod embed;` after `pub(crate) mod dispatch;` (`mod_item`). | Mounts the C ABI module below in the runtime crate. |
| `src/runtime/cli/test_command.rs` | Mount `test_command_embed.rs` as a child module, and re-export what `embed.rs` needs from it. | The `bun:test` runner's reporter and its way to run a file are private to that module. |
| `src/jsc/bindings/ZigGlobalObject.cpp` | In `GlobalObject::moduleLoaderCreateImportMetaProperties` (`function_definition`), hand the freshly created `import.meta` to an `extern "C"` callback after upstream's module-graph setup and before returning it. | JSC caches whatever that hook returns as the module's `import.meta` and exposes no public getter for it afterwards, so this is the only point at which an embedder can attach its own properties to a module's real `import.meta`. All three Bun method tables (and Bake, via `INHERIT_HOOK_METHOD`) route to this one body. |
| `src/jsc/bindings/ModuleLoader.cpp` | After `fetchESMSourceCodeAsync` (`function_definition`), add `fetchESMSourceCodeOfHost`, which has the source that a host gives transpiled, as if a plugin's `onLoad` had returned it. | `fetchESMSourceCode` is private to that file. Going through a plugin takes two calls into script for each module, and the resolver. |
| `src/jsc/bindings/BunPlugin.cpp` | After `Bun.plugin.clearAll()` has removed the plugins, call `rbunRestoreModuleHooks` to add the host's again. | The modules that Rust declares, and its resolvers and loaders, are reached through two such plugins. Script that clears its own plugins must not take those along. |
| `src/jsc/bindings/MimallocOverrideDarwin.cpp` | Make `BUN_CALLED_FROM_EXECUTABLE` false. | The executable replaces `malloc` and `free` for the whole process. A library must leave the allocator of its host alone. |
| `files/src/runtime/embed.rs` (new) | The half of the `bun_embed_*` functions that is about the VM: process init, per-thread VM creation (holding the JSC API lock), the event loop (tick, wait, wake up from another thread), error reporting, module sources and resolution, the `import.meta` callback, eval, the native `bun:test` VM, one-shot programs, and the internal `Bun.WebView` child mode. | The surface `rbun::ffi` links against. |
| `files/src/runtime/cli/test_command_embed.rs` (new) | Creates the reporter, runs one file, returns its counters. | See `test_command.rs` above. |
| `files/src/jsc/bindings/RbunEmbed.cpp` (new) | The half that is about values: host functions and class instances that own Rust data, calls, properties, modules, strings, JSON, promises, buffers, and marking the values that Rust holds. | JSC's public C API takes a lock for every call, converts every string to UTF-16, cannot attach data to a function, drops failed writes, and protects values one by one. |
| `files/scripts/embed-dylib.ts` (new) | Asks Bun's build for the link step of the executable, builds its inputs, and links them as `libbun_embed.dylib` instead, exporting `bun_embed_*`, the JavaScriptCore C API and Bun's `symbols.txt`. Aliases `_mh_execute_header`, by which Bun finds its own image, to the header of the library. | The artifact rbun loads (`packages/com/github/oven-sh/bun/dist/build/release/libbun_embed.dylib`). |

Three parts of `RbunEmbed.cpp` rely on more of JavaScriptCore than its headers offer,
so look at them first when a new Bun does not compile or link:

- `compilePlainModule` declares `BytecodeGenerator::generate` itself, because the
  prebuilt WebKit comes without `BytecodeGenerator.h`, and puts the code it makes in
  the private map of the `CodeCache`. It does in one parse what JavaScriptCore does in
  two. It is only for modules that import nothing and that Bun would not transpile;
  `mayNeedTranspiler` decides that, and errs on the side of the transpiler.
- `HostEntryScope` does what `VMEntryScope::setUpSlow` does, without looking up the
  thread.
- `linkedCallFor` uses the links by which JavaScriptCore calls the reactions of promises.

`embed.rs` has an `ABI_VERSION`, which `rbun::ffi` repeats. Increase both when a
function changes, and `releaseTag` in `npm/rbun/package.json` with them.

Each transform is routed by a content signature (`pub(crate) mod dispatch;` +
`pub(crate) mod hw_exports;` for the crate root,
`GlobalObject::moduleLoaderCreateImportMetaProperties` for the `import.meta` hook,
and so on) so the same codemod serves the real files and the fixtures.
Re-running over an already patched file is a no-op (`[rbun patch]` markers).

## Tests

```sh
bun run _vendor test      # from the rbun repository root; runs both languages
```

`codemod jssg test` parses every fixture with the one language it is given, so
fixtures are split per language and the runner invokes it once each:

```sh
bunx codemod jssg test -l rust ./codemod.ts ./@fixtures
bunx codemod jssg test -l cpp  ./codemod.ts ./@fixtures-cpp
```

Rust fixtures: `runtime-lib` (crate root), `test-command` (the mount of
`test_command_embed.rs`), and `idempotent` (an already patched input must come out
unchanged). C++ fixtures: `import-meta` (the hook), `module-loader`, `plugin-clear`, `darwin-allocator`, and
`idempotent`.
