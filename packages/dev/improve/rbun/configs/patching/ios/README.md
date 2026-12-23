# Bun for iOS

What Bun needs to build for the iPhone and iPad.

- `bun.patch` is for the generated `dist/`. `_vendor generate` applies it after the
  codemod, and after it has turned every `target_os = "macos"` in Bun's Rust code into
  `target_vendor = "apple"`, which means the same on a Mac.
- `webkit.patch` is for JavaScriptCore, which is built from source, because no WebKit is
  published for iOS or without its JIT. `_build-bun --ios` fetches the commit that Bun is
  pinned to into `dist/vendor/WebKit`, and applies it.

Both are applied strictly, so a new Bun that has changed around an edit fails to generate
or to build. WebKit's build runs a few Python scripts of its own.

## What is different on iOS

iOS gives an app no memory that it can write code to and run. So the library has no JIT:
JavaScript, regular expressions and WebAssembly are interpreted. `bun:ffi` throws, and
TinyCC is left out. `Bun.spawn` fails, because an app can't start processes.
`Bun.secrets` ignores `allowUnrestrictedAccess`.
