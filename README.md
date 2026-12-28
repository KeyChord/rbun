# rbun

> [!NOTE]
> This document is largely AI-written, so parts of it may not be fully accurate. It will be replaced with a hand-written version when I get the time.

Embed [Bun](https://bun.com)'s JavaScript runtime in Rust with an API modelled
on [rquickjs](https://docs.rs/rquickjs): `Runtime` / `Context` / `Ctx`,
`Value` / `Object` / `Function` / `Promise` / `Array` / `String`,
`Func` / `Async` / `MutFn` / `This` / `Rest`, `Class` + `#[rbun::class]` /
`#[rbun::methods]`, `Module` + `ModuleDef` + `Resolver` / `Loader`,
`Persistent`, `async_with!`, `Promise::into_future`, `serde`, …

The engine is JavaScriptCore with Bun's event loop, module loader (TypeScript,
JSX, `node:*`, `bun:*`, `node_modules`), and Bun / Node runtime APIs. It is
Bun's own code, linked as `libbun_embed.dylib` with a small C ABI on top: a part
of JavaScriptCore's public C API, and rbun's own functions where that is slow or
cannot do what is needed.

rbun is the JavaScript runtime embedded in
[Chord](https://github.com/KeyChord/Chord).

## Status

- **macOS, and iOS from source.** Bun is linked as the shared library
  `libbun_embed.dylib`. The one for iOS has no JIT, and is not published:
  `bun run _build-bun --ios` builds it, for devices and not for the simulator.
- **Bun 1.5.0** is the pinned upstream revision (`oven-sh/bun` commit
  `9749a871ac9f`).
- **Rust crates:** [`rbun`](https://crates.io/crates/rbun) and
  [`rbun-macros`](https://crates.io/crates/rbun-macros). The native Bun library
  is distributed separately.
- **Prebuilt dylibs:** CI publishes `libbun_embed.dylib` as GitHub release
  assets for Apple Silicon (`aarch64`) and Intel (`x86_64`), targeting macOS 13
  or newer. Each has a `.sha256` checksum file, and an `.inputs` file by which CI
  tells whether the patches have changed since. The Intel job uses prebuilt
  LLVM tools from conda-forge because Homebrew no longer supplies an Intel
  LLVM bottle.

## Using rbun

### Add the dependency

```toml
[dependencies]
rbun = "0.6.0"
```

Three features are on by default. `download` lets the build script
[download the prebuilt library](#where-libbun_embeddylib-comes-from). `macro` provides `#[rbun::class]`,
`#[rbun::methods]` and the derive macros. `tokio` shares the thread fairly between
Bun's event loop and tokio's.

For local development, clone this repository and use
`rbun = { path = "../rbun/crates/rbun" }` instead, as Chord does. The Bun
submodule is only needed to build Bun itself.

### Where `libbun_embed.dylib` comes from

rbun's build script links the first of these that there is:

1. The one in `RBUN_BUN_LIB_DIR`. If that is set and the library is not there, the build
   fails.
2. In a checkout of rbun, the one in `packages/com/github/oven-sh/bun/dist/build/release/`,
   where a [local build](#building-libbun_embeddylib) puts it.
3. With the `download` feature, which is on by default, the prebuilt one of the release
   `bun-embed-9749a871ac9f-abi4`. The build script downloads
   it (125 MB) into Cargo's target directory with `curl`, and refuses it unless it has the
   SHA-256 that is written in the crate.

So there is nothing to set up. The download happens once for each profile and target
directory, and again after `cargo clean`. To build without a network, download the library
from the [release](https://github.com/KeyChord/rbun/releases/tag/bun-embed-9749a871ac9f-abi4),
name it `libbun_embed.dylib` and set `RBUN_BUN_LIB_DIR` to its directory. To make sure that
a build never downloads it, turn the feature off:

```toml
rbun = { version = "0.6.0", default-features = false, features = ["macro", "tokio"] }
```

The crate and
the library have to match: `Runtime::new` returns an error that says so if the library was
made for another version of rbun.

You can also install the prebuilt library through the
[`@keychord/rbun`](https://www.npmjs.com/package/@keychord/rbun) npm package:

```sh
npm install @keychord/rbun@0.6.0
export RBUN_BUN_LIB_DIR="$(node -p 'require("@keychord/rbun").libDir')"
```

The package bundles the same dylib and its checksum. It supports
Apple Silicon on macOS 13 or newer and requires no installation scripts.

### Link it

rbun passes the dylib's directory to the build script of every crate that
depends on it directly, as `DEP_BUN_EMBED_LIB_DIR`. The dylib's install name is
`@rpath/libbun_embed.dylib`, so an executable needs an rpath to that directory.
rbun adds one for its own tests and examples only; add it for yours in
`build.rs`:

```rust
fn main() {
    if let Ok(dir) = std::env::var("DEP_BUN_EMBED_LIB_DIR") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{dir}");
    }
}
```

An app you distribute has to ship the dylib and set an rpath to its bundled
copy. Chord, for example, bundles it in `Contents/Frameworks` and links with
`-Wl,-rpath,@executable_path/../Frameworks`.

### Example

This needs `tokio` with the `rt` and `macros` features:

```rust
use rbun::prelude::*;
use rbun::{AsyncContext, AsyncRuntime, Module, async_with};

#[tokio::main(flavor = "current_thread")]
async fn main() -> rbun::Result<()> {
    rbun::run_internal_process_mode();
    let rt = AsyncRuntime::new()?;
    let ctx = AsyncContext::full(&rt).await?;
    async_with!(ctx => |ctx| {
        ctx.globals().set("add", Func::from(|a: f64, b: f64| a + b))?;
        let os = Module::import(&ctx, "node:os")?.into_future::<Object>().await?;
        let platform: String = os.get::<_, Function>("platform")?.call(())?;
        let sum: f64 = ctx.eval("add(1, 2)")?;
        println!("{platform} {sum}");
        Ok::<_, rbun::Error>(())
    })
    .await
}
```

Call `rbun::run_internal_process_mode()` first in `main` (see
[Compared with the Bun executable](#compared-with-the-bun-executable)). Each
thread gets one Bun VM that is never torn down (see
[Compared with rquickjs](#compared-with-rquickjs)).
`cargo run --example smoke` exercises more of the API, including classes,
native modules, and a custom resolver and loader.

## Building `libbun_embed.dylib`

rbun links `packages/com/github/oven-sh/bun/dist/build/release/libbun_embed.dylib`.
Pristine upstream Bun is pinned as the `packages/com/github/oven-sh/bun/src` Git
submodule; [`_vendor.ts`](packages/com/github/oven-sh/bun/_vendor.ts) copies it into the
ignored `dist/` tree and applies the JSSG patch configuration from
[`packages/dev/improve/rbun/configs/patching/`](packages/dev/improve/rbun/configs/patching/README.md).
The generated `bun.gen.patch` there is the reviewable source-to-dist diff.

```sh
# macOS prerequisites
brew install llvm@23 automake ccache cmake coreutils gnu-sed go icu4c libiconv libtool pkg-config ruby xz
brew install nasm                                    # Intel Macs only
curl -fsSL https://bun.com/install | bash          # a release bun drives bun's build
# plus rustup (https://rustup.rs); the build installs Bun's pinned nightly with it
git submodule update --init --recursive

bun install

bun run _build-bun                                           # half an hour or more the first time

cargo test                                           # Rust API + Bun differential compatibility suites
```

`bun install` links the workspace bins `_vendor`, `_build-bun`, and
`_run-upstream-bun-tests` into `node_modules/.bin`; `bun run <bin>` runs them.
`_build-bun` runs `_vendor generate` before building, so a normal
build always consumes the pinned submodule plus the declared patches. It
writes `libbun_embed.dylib` to
`packages/com/github/oven-sh/bun/dist/build/release/`. A build that was stopped
goes on where it was. The last step, link-time optimization, takes minutes on
its own and needs several GB of memory. Local symbols are left out; to profile or
debug Bun itself, build with `--symbols`.

### Running the tests

`cargo test` runs the Rust API tests in `crates/rbun/tests/`, the doc tests,
and the [differential suite](#bun-differential-compatibility-suite). Two of
those tests compare with the Bun executable that the submodule is pinned to. They
use the `bun` on `PATH` if that is the same release, or else the one that
`RBUN_REFERENCE_BUN` names:

```sh
RBUN_REFERENCE_BUN=/path/to/bun-1.5.0/bun cargo test
```

### Running tests on GitHub

When the Mac is too busy to test, [`test-ci.yaml`](.github/workflows/test-ci.yaml) runs tests on GitHub's standard
runners. They are free, because this repository is public. The command needs only Bun and a signed-in `gh`, and
works from any checkout or worktree, without installed dependencies:

```sh
bun packages/dev/improve/rbun/configs/bun/testing/_test-ci.ts --dry-run                         # all suites
bun packages/dev/improve/rbun/configs/bun/testing/_test-ci.ts --dry-run crates/rbun/tests/promise.rs crates/rbun/tests/value.rs
bun packages/dev/improve/rbun/configs/bun/testing/_test-ci.ts --dry-run --suite rust from_javascript   # tests by name
bun packages/dev/improve/rbun/configs/bun/testing/_test-ci.ts --dry-run --suite patches
```

- `rust`: `cargo test --workspace` on macOS (`macos-15`), with the published `libbun_embed.dylib`.
- `patches`: `_vendor test`, the fixtures of the codemod, on Linux.

It sends the tracked files as they are on disk, unpushed commits and uncommitted changes included, as one commit on a
temporary branch `test-ci/<id>`, and deletes the branch after the run. It leaves the working copy, index, stash and
branch alone. Ignored files are never sent. Untracked files are listed and left out; `--add <path>` sends one. It
sends nothing if a changed file looks like it has a secret in it. It then waits, prints the failed tests with their
messages and the link, and exits with an error unless every chosen suite ran and passed. After `--timeout` minutes
(60 by default) or Ctrl-C it cancels the run. If it is killed outright, delete the branch by hand.

**Everything it sends is public.** Anyone can see the code and the logs, and may keep them after the branch is gone.

Leon approves every run. `--dry-run` sends nothing, and prints what would be sent and an approval ID. The command only
starts with `--leon-approved <id>`, and refuses an ID that is for other code or tests, or that was used before. This is
a reminder, not a lock: an agent that has Leon's GitHub login can pass the flag, or start the workflow, without asking.

It never builds Bun. If the patches, the submodule or `build-bun.ts` differ from what the published library was built
from, the `rust` suite fails and says so; that takes a run of `build-bun-embed`, which can last hours. It does not run
the upstream suites (`_run-upstream-bun-tests`) or the benchmarks, and changes inside the Bun submodule are not sent.

The workflow always runs as it is on `trunk`, so changes to it count only once they are there. A failed run therefore
shows up as a failed check on the latest commit of `trunk`, though it tested other code.

### Upgrading Bun

```sh
bun run _vendor update <sha|tag|branch>
bun run _build-bun && cargo test
```

`cargo test` also checks that this README, the npm package and `build.rs` name the
new version. When a function of the C ABI changes, increase `ABI_VERSION` in
`embed.rs` and in `crates/rbun/src/ffi.rs`, so that an older library is refused, and
in `releaseTag` in `npm/rbun/package.json`. Do the same for any other change to the library
once a version of rbun is published with it: that version only accepts the library it was
published with, so `build-bun-embed` refuses to replace it.

If an upstream change moved one of the patch anchors the codemod fails loudly
(`JSSG patch anchor drifted`); fix
`packages/dev/improve/rbun/configs/patching/codemods/bun/codemod.ts` and its fixtures,
then regenerate. Commit the changed submodule gitlink along with the patch
updates. See the [patching README](packages/dev/improve/rbun/configs/patching/README.md).

### Publishing a version

If the library has changed, build it first: run the
[`build-bun-embed`](.github/workflows/build-bun-embed.yaml) workflow by hand, and put the
checksums from the `.sha256` files of its release in `crates/rbun/build.rs`. `publish` stops
at once if they differ.

Set the new version in `crates/rbun/Cargo.toml` (twice: `rbun-macros` has the same
one), `crates/rbun-macros/Cargo.toml`, `npm/rbun/package.json` and the READMEs, run
`cargo check` to update `Cargo.lock`, and push that to `trunk` with a tag:

```sh
git tag v0.7.0 && git push origin trunk v0.7.0
```

The [`publish`](.github/workflows/publish.yaml) workflow then runs all tests, publishes
both crates and the npm package, and attaches them to the library's release. It
needs no tokens: crates.io and npm trust that workflow in the `release` environment, which
only `v*` tags may use. If a run fails halfway, run its failed jobs again.

An owner of the npm package sets up npm's side with this command, which asks for a second
factor:

```sh
npm trust github @keychord/rbun --repo KeyChord/rbun --file publish.yaml --env release --allow-publish
```

npm drops a new setting that has published nothing after two days, so run it when there is
a version to publish. From the first one on, it stays.

## Compatibility with rquickjs

The test suite in `crates/rbun/tests/` ports the applicable public-API tests from
`rquickjs-core` 0.11.0. Tests behind rquickjs-only optional features, such as
its custom allocator and `parallel` modes, are outside the port's scope.

### Five rquickjs tests not ported

Exactly five tests in the covered source modules are intentionally absent:

| rquickjs source test | Why it is not ported |
| --- | --- |
| `value/proxy.rs::test::from_javascript` | It requires rquickjs's `Proxy` wrapper and QuickJS's non-standard `JS_GetProxyTarget` / `JS_GetProxyHandler` introspection. JavaScriptCore's public API has no equivalent. JavaScript-created proxies still work as ordinary rbun `Object`s. |
| `value/proxy.rs::test::from_rust` | It constructs a proxy from a Rust `ProxyHandler` whose traps are Rust closures. rbun does not provide that QuickJS-specific Rust proxy facade; create a native JavaScript `Proxy` instead. |
| `value/proxy.rs::test::class_proxy` | This is the same unsupported `ProxyHandler` bridge with a Rust-backed `Class` as its target. Rust-backed classes themselves are supported. |
| `value/string.rs::test::from_javascript_c` | It converts JS directly into rquickjs's engine-owned `CString`, which wraps `JS_ToCStringLen` / `JS_FreeCString`. JavaScriptCore exposes strings differently; use `rbun::String::to_string()` for JS-to-Rust conversion. |
| `value/string.rs::test::to_javascript_c` | It converts through that same rquickjs `CString` handle. rbun instead supports Rust `&CStr` / `std::ffi::CString` as `IntoJs` inputs. |

These are omitted tests, not hidden failures. One other upstream-derived test
remains in the suite with `#[ignore]`: restoring a `Persistent` into an unrelated
runtime, which cannot exist here.

## Differences and intentionally unsupported features

rbun models the rquickjs API where the two engines have compatible concepts;
it is not a drop-in replacement for every rquickjs or Bun executable feature.

### Compared with rquickjs

- **One VM per thread, one realm.** Bun boots once per thread and never tears
  the VM down. Every `Runtime::new()` on a thread returns a handle to that VM
  and every `Context` refers to the same global object, so state (globals,
  declared modules, user data) is shared. Run JS on a dedicated thread with a
  large stack (16 MB works well) and send work to it, as `crates/rbun/tests/common` does.
  JavaScriptCore sizes its stack by that of the thread, and has no limits on
  memory to set.
- **`Persistent::restore` never fails with `UnrelatedRuntime`** (there is no
  unrelated runtime).
- **GC:** values that Rust holds stay alive, and can live anywhere (boxed futures,
  thread-locals). A Rust value that JavaScript owns, such as the instance of a
  class, is dropped once the collector finds that nothing refers to it. If such a
  value holds JavaScript values, `#[derive(Trace)]` tells the collector, so that
  cycles through it are collected too. `Trace` is an `unsafe` trait to implement by
  hand. A class whose instances own large buffers calls `Ctx::report_memory`, so that
  the collector runs in time.
- **Modules:** `Module::declare` registers source with Bun's loader (Bun
  transpiles TS/JSX and declared modules may import anything Bun can). Plain
  JavaScript that imports nothing goes to JavaScriptCore as it is, without the
  transpiler, so `toString()` of its functions returns the original text;
  `declare_def` is evaluated lazily on first import, like rquickjs; when a
  `Resolver` or `Loader` returns `Error::Resolving` or `Error::Loading`, Bun
  resolves the specifier itself, and any other error fails the import. Bun's own
  modules (`node:*`, `bun:*`) cannot be replaced. The module namespace is only
  available after evaluation.
- **`import.meta`:** `Module::meta` returns the `import.meta` of a module that was
  declared from Rust. What is set on it before the module is evaluated is there
  for the module to see. For every other module,
  `Runtime::set_import_meta_hook` gets the `import.meta` as it is created.
- **Buffers:** `to_vec` copies what is in an `ArrayBuffer` or `TypedArray`. The
  methods that lend the memory itself, `as_bytes` and `as_slice`, are `unsafe`:
  script can resize or detach a buffer, and other threads can write to a shared one.
- **Waiting:** `Promise::finish`, `Runtime::idle` and so on run Bun's event loop,
  which cannot be done from inside a function that script called.
  `Promise::finish` returns `Error::WouldBlock` there, and also when nothing is
  left that could settle the promise.
- **Async:** `AsyncContext::async_with` drives Bun's loop and the futures from
  `ctx.spawn`, `Async` host functions and `Promised` while the block is pending.
  In between, `AsyncRuntime::drive()` does. Both share the thread with tokio; the
  [`async_rt`](crates/rbun/src/async_rt.rs) documentation tells how.
- **Errors:** exception messages are JavaScriptCore's / Bun's, not QuickJS'.
  `Error::Exception` + `Ctx::catch` work like rquickjs. A panic in a host function
  goes through the script that called it, which cannot catch it, to the Rust code
  that called the script.
- **Unhandled errors:** Bun prints an error that nothing handles, or gives it to
  `process.on("uncaughtException")` and `process.on("unhandledRejection")`.
  `Runtime::set_error_hook` gives it to Rust instead of printing it. Unlike
  `bun run`, the event loop goes on afterwards.
- **Eval:** `ctx.eval` is strict by default (like rquickjs); `EvalOptions {
  promise: true }` evaluates the source as an async module.
- **Intentionally unsupported rquickjs APIs:** `Proxy` / `ProxyHandler` and
  rquickjs's engine-owned `CString`; these account for the five omitted tests
  above. JavaScript's native `Proxy` and Rust standard-library C-string inputs
  remain available. What has no meaning for Bun is not there either: a choice of
  intrinsics, limits on memory and stack, and the GC threshold.

### Compared with the Bun executable

- **Runtime embedding, not the CLI.** rbun boots Bun's VM, APIs, transpiler,
  module loader, and event loop inside the host process. It does not expose
  package-manager/bundler workflows (`bun install`, CLI `bun build`, etc.),
  general CLI argument parsing, watch mode, or bunfig-driven startup
  configuration. The native test runner and one-shot `bun run` lifecycle are
  available as embedding APIs, but rbun is not a general replacement `bun`
  CLI.
- **Host-driven lifetime and event loop.** A VM is process-lifetime and bound
  to its creating thread. Unlike the Bun executable's automatic
  run-to-completion loop, the Rust host drives work with `async_with!`,
  `AsyncRuntime::idle`, `Runtime::idle`, or explicit ticks. A one-shot host can
  instead name an `entrypoint` and `arguments` in `RuntimeOptions`, and end with
  `Runtime::finish_process`, which gives it Bun's own entrypoint, argv,
  `beforeExit`/`exit`, teardown, and exit-code behavior. Rust futures and deferred
  calls count as part of the program there, and run during
  `Runtime::run_test_file` too.
- **Internal child modes.** Call `rbun::run_internal_process_mode()` at the
  start of an embedding executable. On macOS, `Bun.WebView` re-executes that
  executable with a private environment marker; this hook transfers the child
  to Bun's native WebKit host loop before argument parsing or JSC startup.
- **Platform support.** The shared library is built for macOS and iOS only,
  although Bun itself supports more platforms. On iOS there is no JIT, no
  `bun:ffi`, and no starting of processes.

## Bun differential compatibility suite

`crates/rbun/tests/bun_compat.rs` runs 32 hermetic JS/TS fixtures in fresh
processes under both the Bun release of the same commit and rbun's
production embedding path. It compares exit status, stdout/stderr, and
filesystem side effects. Unlisted differences fail; intentional embedding
differences are locked to exact snapshots in `compat/expected-deviations.json`.
See [Running the tests](#running-the-tests) for which executable is the reference.

```sh
cargo test --test bun_compat -- --nocapture
RBUN_COMPAT_FILTER=modules/ cargo test --test bun_compat -- --nocapture
```

That suite intentionally exercises the continuing, host-driven API rather
than Bun's CLI commands. See [`compat/README.md`](compat/README.md) for the
test contract, extension format, overrides, and expected-deviation policy.

### Native `bun:test` and pinned upstream suites

`Runtime::new_test_with` creates a process-exclusive VM with Bun's real Jest
runner, command-line reporter, hooks, matchers, snapshots, fake timers, test
environment, and exit lifecycle. `Runtime::run_test_file` executes one test
file and returns Bun's native pass/fail/skip/todo/assertion counters. The
`rbun-test-host` binary is the one-shot adapter used by the upstream harness;
when an upstream test calls `bunExe()`, runtime-only script and `-e` children
are routed back through that same embedded rbun host.

The upstream harness reads unchanged tests directly from the pinned `src/`
submodule, runs each file once with the matching Bun release and once
with embedded rbun, and requires both success plus identical summary counters.
A few tests start `bun test`, `bun --watch` and the like, or need a `bunfig.toml`,
which only Bun's CLI reads. `needsBunCli` in the suite configuration names them; exactly those have to
fail, and the rest of their file has to pass:

```sh
bun run _run-upstream-bun-tests sync
bun run _run-upstream-bun-tests classify

bun run _run-upstream-bun-tests run image
bun run _run-upstream-bun-tests run webview-webkit       # macOS/WebKit
bun run _run-upstream-bun-tests run runtime-smoke
bun run _run-upstream-bun-tests run runtime-subprocess-smoke

# Broad, environment-dependent sweeps; optional substring narrows either set.
bun run _run-upstream-bun-tests run portable-runtime [substring]
bun run _run-upstream-bun-tests run runtime-subprocess [substring]
```

At pinned Bun 1.5.0 revision `9749a871a`, classification finds 1,324 Bun/Node/Web test
files: 526 in-process, 649 runtime-subprocess, 86 mixed runtime/CLI, and 63
CLI-only. Thus 798 files call `bunExe()`/`bunRun()`; the 649 runtime-only files
are the broad subprocess target, while mixed and CLI files are excluded
because they invoke Bun's package-manager, bundler, or test CLI subcommands.

Passing suites are strong evidence for the covered surfaces, not proof that
every Bun program behaves identically. The broad sets contain platform-, service-,
privilege-, fixture-, and dependency-sensitive tests; the harness reports a
reference failure rather than treating two unavailable/broken executions as
compatible. Named suites and classification policy live in
[`compat/upstream-suites.json`](compat/upstream-suites.json).

## Benchmarks

`cargo bench` runs `crates/rbun/benches/compare.rs`, a criterion suite that drives
rquickjs 0.11 and rbun through the same workloads, each engine on its own
thread. Booting rbun's VM happens once per thread; that time is printed once
and is not part of the other results. The `benchmark` workflow runs it on GitHub,
and can compare with an earlier version of rbun:
`gh workflow run benchmark.yaml -f baseline=<commit>`.

Median / 95th percentile of four rounds, in which the versions took turns
([run](https://github.com/KeyChord/rbun/actions/runs/50979214437), December 2026, a
GitHub `macos-15` runner: virtual Apple M1 with 3 cores, one-minute load 1.9 before
and 1.7 after):

| Benchmark | rquickjs 0.11 | rbun 0.2.0 (Bun 1.4.5) | rbun 0.3.0 (Bun 1.5.0) |
| --- | ---: | ---: | ---: |
| 1000 calls of a Rust function from JS | 95.2 µs / 109 µs | 104 µs / 156 µs | 37.3 µs / 47.3 µs |
| 1000 calls of a class's method from JS | 133 µs / 151 µs | 483 µs / 628 µs | 56.0 µs / 68.6 µs |
| 1000 calls of a JS function from Rust | 42.3 µs / 44.6 µs | 130 µs / 157 µs | 88.8 µs / 102 µs |
| 2000 properties set and 2000 read from Rust | 144 µs / 166 µs | 845 µs / 921 µs | 170 µs / 196 µs |
| 200 calls of an async function, each waited for | 152 µs / 158 µs | 65.8 µs / 85.4 µs | 22.4 µs / 25.5 µs |
| Parse and stringify 0.3 KB of JSON | 14.5 µs / 16.1 µs | 4.16 µs / 4.84 µs | 700 ns / 751 ns |
| 4 KB of ASCII text to JS and back | 546 ns / 582 ns | 9.22 µs / 9.97 µs | 347 ns / 403 ns |
| 11 KB of Japanese text to JS and back | 39.3 µs / 49.4 µs | 14.2 µs / 15.3 µs | 13.5 µs / 15.8 µs |
| Evaluate an expression | 1.65 µs / 1.85 µs | 954 ns / 1.19 µs | 657 ns / 838 ns |
| Evaluate a module | 6.27 µs / 16.1 µs | 29.7 µs / 51.3 µs | 22.2 µs / 47.0 µs |
| Script: `fib(22)` | 1.92 ms / 2.15 ms | 457 µs / 568 µs | 412 µs / 670 µs |
| Script: 5000 objects | 4.01 ms / 4.56 ms | 862 µs / 1.10 ms | 650 µs / 789 µs |
| Script: sort 20,000 numbers | 10.8 ms / 12.3 ms | 5.05 ms / 5.88 ms | 3.97 ms / 4.20 ms |
| Script: strings | 793 µs / 917 µs | 397 µs / 464 µs | 339 µs / 387 µs |

rquickjs is ahead where little JavaScript runs per step: calling a small JS function
from Rust, setting single properties, and evaluating small modules. It also starts far
sooner: a runtime took it 0.13 ms, while booting Bun's VM took 10 to 145 ms, depending
on how much of the library was in memory already.

## Layout

- `crates/rbun/` — library, integration tests, examples, and host binaries
  (`rbun-test-host`, `rbun-compat-host`).
- `crates/rbun-macros/` — `#[rbun::class]`, `#[rbun::methods]`, and the derive
  macros for `Trace` and `JsLifetime`.
- `compat/` — hermetic fixtures, the exact expected-deviation manifest, and
  pinned upstream-suite selection/classification policy.
- `packages/com/github/oven-sh/bun/src/` — pristine Bun pinned as a Git submodule;
  upstream tests and the source revision come directly from this tree.
- `packages/com/github/oven-sh/bun/dist/` — ignored generated build input and local Bun
  artifacts. `_vendor` recreates it from `src/`, then adds the embedding C
  ABI/linker files and applies the codemod's source patches (five files).
- `packages/dev/improve/rbun/configs/patching/` — canonical JSSG codemod, added files,
  fixtures, dependencies, and generated `bun.gen.patch` review diff.
- `packages/dev/improve/rbun/configs/bun/` — `_build-bun` and upstream test harness bins.
- `npm/rbun/` — npm distribution of the verified prebuilt dylib, including
  library-path exports, Bun version metadata, checksums, and license notices.
- `.github/workflows/benchmark.yaml` — runs the benchmarks, on request.
- `.github/workflows/build-bun-embed.yaml` — builds `libbun_embed.dylib` on
  macOS runners when Bun or the patches change, publishes it to the
  `bun-embed-<sha>-abi<version>` release, and runs all tests. It runs by hand and
  before a version is published, never on a push to `trunk`.
- `.github/workflows/publish.yaml` — publishes the crates and the npm package
  when a version tag is pushed.
